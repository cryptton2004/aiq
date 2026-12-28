//! Why no new job may start, in one place, so `aiq status` and dispatch
//! always agree (the 2026-12-02 overnight stall: dispatch stopped on the
//! breaker while status said "nothing ready to build").
//!
//! - [`launch_hold`]: no engine job of any kind starts: `aiq pause`, peak
//!   hours, the engine refusing the account ([`crate::account`]), or its
//!   plan usage limit until it resets;
//! - [`build_hold`]: no new build starts: the breaker, memory nearly full
//!   ([`memory`]), or the owner's queue at `needs_you_max`.
//!
//! Plan usage: each worker records the engine's last rate-limit report
//! (`plan_usage`, `resetsAt` in seconds). While a window of it is
//! `rejected` and its reset is still ahead, every job launched would die at
//! once, so none is launched; a job that died on the limit is paused until
//! the reset instead of being counted as a stop.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::events::now_i64;
use serde_json::Value;

/// SQL: the job (in `jobs`, columns `code` and `data`) died on a plan usage
/// or rate limit. The same rule as [`limit_hit`]: it failed, and the
/// engine's own result is a limit error. Words in a successful result never
/// count, nor a failure that only talks about rate limiting: a review of a
/// rate-limiting change says "rate limit" (2026-12-04, the breaker opened
/// twice that way). `instr` rather than `LIKE`, where `_` is a wildcard.
pub const LIMITED_SQL: &str = "((COALESCE(code, 0) != 0
      OR COALESCE(json_extract(data, '$.digest.result.is_error'), 0) = 1)
    AND (((instr(ltrim(lower(COALESCE(json_extract(data, '$.engine_result.result'), ''))), 'you''ve hit your') = 1
      OR instr(ltrim(lower(COALESCE(json_extract(data, '$.engine_result.result'), ''))), 'you\u{2019}ve hit your') = 1)
        AND instr(substr(ltrim(lower(json_extract(data, '$.engine_result.result'))), 1, 80), 'limit') > 0)
      OR instr(ltrim(lower(COALESCE(json_extract(data, '$.engine_result.result'), ''))), 'claude ai usage limit reached') = 1
      OR (instr(ltrim(lower(COALESCE(json_extract(data, '$.engine_result.result'), ''))), 'api error') = 1
        AND (instr(lower(json_extract(data, '$.engine_result.result')), '429') > 0
          OR instr(lower(json_extract(data, '$.engine_result.result')), 'rate_limit_error') > 0
          OR instr(lower(json_extract(data, '$.engine_result.result')), 'usage_limit_reached') > 0))))";

/// Did this job die on a plan usage or rate limit? Only when it failed
/// (exit code not 0, or the engine called its result an error) and the
/// engine's own result is a limit error: "You've hit your … limit",
/// "Claude AI usage limit reached", or an API error that is a 429 or a
/// rate-limit or usage-limit error. The engine's usage report says how the
/// account stands, not how this job ended: it holds new launches through
/// [`usage_hold`], and never marks a job.
pub fn limit_hit(code: Option<i64>, data: &Value) -> bool {
    let failed = code.is_some_and(|c| c != 0) || data["digest"]["result"]["is_error"] == true;
    if !failed {
        return false;
    }
    let text = data["engine_result"]["result"]
        .as_str()
        .unwrap_or("")
        .trim_start()
        .to_lowercase();
    ((text.starts_with("you've hit your") || text.starts_with("you\u{2019}ve hit your"))
        && text.chars().take(80).collect::<String>().contains("limit"))
        || text.starts_with("claude ai usage limit reached")
        || (text.starts_with("api error")
            && (text.contains("429")
                || text.contains("rate_limit_error")
                || text.contains("usage_limit_reached")))
}

/// The latest reset (ms) of a rejected window in a plan usage report, and
/// that window's name.
pub fn rejected_until(info: &Value) -> Option<(i64, String)> {
    let mut best: Option<(i64, String)> = None;
    let mut consider = |w: &Value, name: &str| {
        if w["status"] == "rejected"
            && let Some(s) = w["resetsAt"].as_i64()
            && best.as_ref().is_none_or(|(b, _)| s * 1000 > *b)
        {
            best = Some((s * 1000, name.to_string()));
        }
    };
    consider(info, info["rateLimitType"].as_str().unwrap_or("plan"));
    for (name, w) in info["unifiedWindows"].as_object().into_iter().flatten() {
        consider(w, name);
    }
    best
}

/// `HH:MM UTC`.
pub fn clock(ms: i64) -> String {
    let m = ms.div_euclid(60_000).rem_euclid(1440);
    format!("{:02}:{:02} UTC", m / 60, m % 60)
}

/// Why no engine job may start because of the plan usage limit: the last
/// report says a window is used up and its reset is still ahead.
pub fn usage_hold() -> Result<Option<String>> {
    Ok(usage_text(&reported()?["info"], now_i64()))
}

/// The same, when it is `engine` that reported the limit.
pub fn usage_hold_of(engine: &str) -> Result<Option<String>> {
    let r = reported()?;
    Ok(usage_text(&r["info"], now_i64()).filter(|_| r["engine"] == engine))
}

/// The last plan usage report: `{at_ms, info, engine}`.
fn reported() -> Result<Value> {
    let c = db::open()?;
    Ok(db::kv_get(&c, "*", "plan_usage")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null))
}

pub fn usage_text(info: &Value, now: i64) -> Option<String> {
    let (until, name) = rejected_until(info)?;
    (until > now).then(|| {
        format!(
            "the engine's {} usage limit is reached; it resets at {} (in {} min)",
            name.replace('_', "-"),
            clock(until),
            (until - now + 59_999) / 60_000
        )
    })
}

/// Why no engine job of `minutes` time limit may start now: paused, peak
/// hours, or what [`engine_hold`] says.
pub fn launch_hold(repo: &Repo, cfg: &Config, minutes: u64) -> Result<Option<String>> {
    if let Some(m) = crate::migrate::holding()? {
        return Ok(Some(m));
    }
    if let Some(p) = crate::peak::hold(repo, cfg, minutes)? {
        return Ok(Some(p));
    }
    engine_hold()
}

/// Why the engine would refuse any job now: the account, or the plan usage
/// limit.
pub fn engine_hold() -> Result<Option<String>> {
    match crate::account::hold()? {
        Some(h) => Ok(Some(h)),
        None => usage_hold(),
    }
}

/// Why no new build may start, after [`launch_hold`]: the breaker, or the
/// owner's queue. `record` is dispatch's call (it records the breaker
/// opening and closing); status reads only.
pub fn build_hold(ait: &Ait, repo: &Repo, cfg: &Config, record: bool) -> Result<Option<String>> {
    let breaker = if record {
        crate::breaker::check(repo, cfg)?
    } else {
        crate::breaker::open(repo, cfg)?
    };
    if let Some(why) = breaker {
        return Ok(Some(format!("breaker open: {why}")));
    }
    if let Some(why) = memory(cfg)? {
        return Ok(Some(why));
    }
    let max = cfg.num("needs_you_max")? as usize;
    let n = needs_you(ait, repo)?;
    if n >= max {
        let s = if n == 1 { "item needs" } else { "items need" };
        return Ok(Some(format!("{n} {s} you (needs_you_max = {max})")));
    }
    Ok(None)
}

/// Memory nearly full: no new build starts while this PC's last two
/// samples, both under 3 minutes old, say memory in use is at or above
/// `memory_hold` percent (0 turns it off). Builds that ran out of memory
/// failed their gates at whatever step was running, and those reds were
/// charged to the work (2026-12-05). Missing, unreadable or old samples
/// hold nothing, so a sampler that stopped never stops the factory.
pub fn memory(cfg: &Config) -> Result<Option<String>> {
    // While a gate runs here or waits for headroom, builds leave it the
    // room it needs.
    if let Some(why) = crate::gatemem::gate_busy(cfg)? {
        return Ok(Some(why));
    }
    let hold = cfg.num("memory_hold")?;
    if hold == 0 {
        return Ok(None);
    }
    let last = crate::gatemem::last_two()?;
    let floor = crate::gatemem::floor_mb(cfg)?;
    Ok(memory_text(&last, hold, floor, now_i64()))
}

/// [`memory`] over the last samples, newest first. Less than the floor of
/// commit free is full too.
fn memory_text(last: &[crate::gatemem::Sample], hold: u64, floor: f64, now: i64) -> Option<String> {
    crate::gatemem::full(last, hold, floor, now).then(|| {
        format!(
            "{} (memory_hold = {hold}); no new build starts until it drops",
            crate::gatemem::reads(&last[0], floor)
        )
    })
}

/// Owner-facing items that stop new builds at `needs_you_max` (§14.5).
/// Shown but not counted, since only a new job can clear them: the start-up
/// cost alarm, and the account's, which holds every start itself.
pub fn needs_you(ait: &Ait, repo: &Repo) -> Result<usize> {
    let blocked = ait
        .list("blocked")?
        .iter()
        .filter(|i| {
            i["reason"]
                .as_str()
                .is_some_and(|r| r.trim_end().ends_with("wake: owner"))
        })
        .count();
    let alarms = crate::canary::standing(repo)?
        .iter()
        .filter(|(kind, _)| !matches!(*kind, "boot" | "account"))
        .count();
    Ok(blocked + alarms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn memory_holds_builds_only_on_two_fresh_full_samples() {
        let now = 10_000_000;
        let held = memory_text(
            &[
                (now - 1_000, Some(96.0), None),
                (now - 61_000, Some(91.0), None),
            ],
            85,
            2048.0,
            now,
        );
        assert!(held.is_some_and(|t| t.starts_with("memory in use is 96% (memory_hold = 85)")));
        // One full reading is a spike, not a hold.
        assert_eq!(
            memory_text(
                &[
                    (now - 1_000, Some(96.0), None),
                    (now - 61_000, Some(70.0), None)
                ],
                85,
                2048.0,
                now
            ),
            None
        );
        // A sampler that stopped, or could not read memory, holds nothing.
        assert_eq!(
            memory_text(
                &[
                    (now - 200_000, Some(96.0), None),
                    (now - 260_000, Some(96.0), None)
                ],
                85,
                2048.0,
                now
            ),
            None
        );
        assert_eq!(
            memory_text(
                &[(now - 1_000, None, None), (now - 61_000, Some(96.0), None)],
                85,
                2048.0,
                now
            ),
            None
        );
        assert_eq!(
            memory_text(&[(now - 1_000, Some(96.0), None)], 85, 2048.0, now),
            None
        );
    }

    #[test]
    fn the_overnight_limit_report_holds_until_its_reset() {
        // Job 55's report (2026-12-01): five_hour rejected until 20:30 UTC.
        let info = json!({"rateLimitType": "five_hour", "resetsAt": 1_796_157_000, "status": "rejected",
            "unifiedWindows": {"five_hour": {"resetsAt": 1_796_157_000, "status": "rejected"},
                               "seven_day": {"resetsAt": 1_796_504_400, "status": "allowed"}}});
        let at = 1_796_157_000_000;
        let t = usage_text(&info, at - 30 * 60_000).unwrap();
        assert!(t.contains("five-hour usage limit"), "{t}");
        assert!(t.contains("20:30 UTC"), "{t}");
        assert!(t.contains("in 30 min"), "{t}");
        assert_eq!(usage_text(&info, at + 1), None);
        let allowed =
            json!({"rateLimitType": "five_hour", "resetsAt": 1_796_175_000, "status": "allowed"});
        assert_eq!(usage_text(&allowed, at), None);
    }

    /// The cases the SQL and the code must agree on: (exit code, data,
    /// died on the limit).
    fn cases() -> Vec<(Option<i64>, Value, bool)> {
        let r = |text: &str, is_error: Option<bool>, plan: &str| {
            let mut d = json!({"engine_result": {"result": text},
                "digest": {"plan_usage": {"status": plan}}});
            if let Some(e) = is_error {
                d["digest"]["result"] = json!({"is_error": e});
            }
            d
        };
        vec![
            // A real limit death: exit 1, the engine's own message.
            (
                Some(1),
                r(
                    "You've hit your 5-hour limit · resets 10:30pm",
                    Some(true),
                    "rejected",
                ),
                true,
            ),
            // A typographic apostrophe, and no usage report.
            (
                Some(1),
                r("You\u{2019}ve hit your weekly limit", None, ""),
                true,
            ),
            (
                Some(1),
                r(
                    "API Error: 429 {\"error\":{\"type\":\"rate_limit_error\"}}",
                    None,
                    "",
                ),
                true,
            ),
            (
                None,
                r("Claude AI usage limit reached|1796384400", Some(true), ""),
                true,
            ),
            // A passing review of a rate-limiting change.
            (
                Some(0),
                r(
                    "Verdict: pass. The call past the rate limit gets 429.",
                    Some(false),
                    "allowed",
                ),
                false,
            ),
            // A success with no is_error recorded.
            (
                Some(0),
                r(
                    "You've hit your limit is what the new page says.",
                    None,
                    "allowed",
                ),
                false,
            ),
            // A success whose last usage report was rejected: the account
            // is out, but this job finished its work.
            (
                Some(0),
                r("All criteria are checked.", Some(false), "rejected"),
                false,
            ),
            // A failure that only talks about rate limits.
            (
                Some(1),
                r(
                    "The rate limit test failed: expected 429, got 200.",
                    Some(true),
                    "allowed",
                ),
                false,
            ),
            // `_` is no wildcard.
            (
                Some(1),
                r("API Error: rateXlimitYerror", Some(true), ""),
                false,
            ),
            // The message must lead the result.
            (
                Some(1),
                r("Usage limit: you've hit your cap", Some(true), ""),
                false,
            ),
        ]
    }

    #[test]
    fn a_limit_death_is_told_apart_from_a_failure() {
        for (n, (code, data, want)) in cases().into_iter().enumerate() {
            assert_eq!(limit_hit(code, &data), want, "case {n}: {data}");
        }
    }

    #[test]
    fn the_sql_rule_matches_the_code_rule() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE jobs (id INTEGER PRIMARY KEY, code INTEGER, data TEXT)")
            .unwrap();
        let cases = cases();
        for (code, data, _) in &cases {
            c.execute(
                "INSERT INTO jobs (code, data) VALUES (?1, ?2)",
                rusqlite::params![code, data.to_string()],
            )
            .unwrap();
        }
        let hit: Vec<i64> = c
            .prepare(&format!(
                "SELECT id FROM jobs WHERE {LIMITED_SQL} ORDER BY id"
            ))
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let want: Vec<i64> = cases
            .iter()
            .enumerate()
            .filter(|(_, c)| c.2)
            .map(|(i, _)| i as i64 + 1)
            .collect();
        assert_eq!(hit, want);
    }
}
