//! Why no new job may start, in one place, so `aiq status` and dispatch
//! always agree (the 2026-12-02 overnight stall: dispatch stopped on the
//! breaker while status said "nothing ready to build").
//!
//! - [`launch_hold`]: no engine job of any kind starts: `aiq pause`, peak
//!   hours, or the engine's plan usage limit until it resets;
//! - [`build_hold`]: no new build starts: the breaker, or the owner's queue
//!   at `needs_you_max`.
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

/// SQL: the job (in `jobs`, column `data`) ended on a plan usage or rate
/// limit, by the engine's own words or its usage report.
pub const LIMITED_SQL: &str =
    "(lower(COALESCE(json_extract(data, '$.engine_result.result'), '')) LIKE '%usage limit%'
    OR lower(COALESCE(json_extract(data, '$.engine_result.result'), '')) LIKE '%usage_limit_reached%'
    OR lower(COALESCE(json_extract(data, '$.engine_result.result'), '')) LIKE '%rate_limit_error%'
    OR lower(COALESCE(json_extract(data, '$.engine_result.result'), '')) LIKE '%api error: 429%'
    OR lower(COALESCE(json_extract(data, '$.engine_result.result'), '')) LIKE '%rate limit%'
    OR lower(COALESCE(json_extract(data, '$.engine_result.result'), '')) LIKE '%hit your%limit%'
    OR COALESCE(json_extract(data, '$.digest.plan_usage.status'), '') = 'rejected')";

/// Did this job (its `data`) end on a plan usage or rate limit?
pub fn limit_hit(data: &Value) -> bool {
    let text = data["engine_result"]["result"]
        .as_str()
        .unwrap_or("")
        .to_lowercase();
    text.contains("usage limit")
        || text.contains("rate limit")
        || text.contains("usage_limit_reached")
        || text.contains("rate_limit_error")
        || text.contains("api error: 429")
        || (text.contains("hit your") && text.contains("limit"))
        || data["digest"]["plan_usage"]["status"] == "rejected"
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
    let c = db::open()?;
    let Some(v) = db::kv_get(&c, "*", "plan_usage")? else {
        return Ok(None);
    };
    let info = serde_json::from_str::<Value>(&v)
        .map(|v| v["info"].clone())
        .unwrap_or(Value::Null);
    Ok(usage_text(&info, now_i64()))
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
/// hours, or the plan usage limit.
pub fn launch_hold(repo: &Repo, cfg: &Config, minutes: u64) -> Result<Option<String>> {
    if let Some(m) = crate::migrate::holding()? {
        return Ok(Some(m));
    }
    if let Some(p) = crate::peak::hold(repo, cfg, minutes)? {
        return Ok(Some(p));
    }
    usage_hold()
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
    let max = cfg.number("needs_you_max", 5)? as usize;
    let n = crate::dispatch::needs_you(ait, repo)?;
    if n >= max {
        let s = if n == 1 { "item needs" } else { "items need" };
        return Ok(Some(format!("{n} {s} you (needs_you_max = {max})")));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    #[test]
    fn a_limit_death_is_told_apart_from_a_failure() {
        let d = |r: &str| json!({"engine_result": {"result": r}});
        assert!(limit_hit(&d(
            "You've hit your 5-hour limit · resets 10:30pm (Europe/Bucharest)"
        )));
        assert!(limit_hit(&d("API Error: rate limit exceeded")));
        assert!(limit_hit(&d(
            "API Error: 429 {\"error\":{\"type\":\"usage_limit_reached\"}}"
        )));
        assert!(!limit_hit(&d("Both findings are fixed.")));
        assert!(limit_hit(
            &json!({"digest": {"plan_usage": {"status": "rejected"}}})
        ));
    }
}
