//! Usage and rate limits. An engine that stops because the account hit a
//! usage or rate limit (`429`, `usage_limit_reached`, a rejected
//! `rate_limit_event`) did not fail its build: aiq pauses the job until the
//! limit resets (or `limit_wait_minutes` when the engine names no reset),
//! starts no new worker on the machine meanwhile, then resumes the job in
//! its own session. A limit never counts toward "build stopped twice".

use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::events::{self, now_i64};
use serde_json::{Value, json};

/// The prefix of a job's `why` when it ended at a limit.
pub const WHY: &str = "limit: ";

/// Whether the engine's log shows it stopped at a usage or rate limit:
/// `Some(reset)` when it did, `reset` in ms when the engine named it. Only
/// the engine's own messages count (its errors, its result, its
/// rate-limit events, lines it printed outside the stream), never a tool's
/// output, so code that mentions a 429 does not trip it.
pub fn hit(log: &std::path::Path) -> Option<Option<i64>> {
    hit_in(&std::fs::read_to_string(log).unwrap_or_default())
}

fn hit_in(text: &str) -> Option<Option<i64>> {
    let mut hit = false;
    let mut reset = None;
    for l in text.lines() {
        let l = l.trim();
        let Ok(v) = serde_json::from_str::<Value>(l) else {
            if says_limit(l) {
                hit = true;
                reset = reset.or_else(|| reset_in(l));
            }
            continue;
        };
        let t = v["type"].as_str().unwrap_or("");
        if t.contains("rate_limit") {
            let info = v.get("rate_limit_info").unwrap_or(&v);
            if let Some(at) = ms(&info["resetsAt"]).or_else(|| ms(&info["resets_at"])) {
                reset = Some(at);
            }
            if info["status"] == "rejected" {
                hit = true;
            }
            continue;
        }
        let own = match t {
            "result" => v["is_error"] == true || v["subtype"] != "success",
            "assistant" => v["isApiErrorMessage"] == true || v["error"].is_string(),
            "system" | "error" => true,
            _ => false,
        };
        if own {
            let s = v.to_string();
            if says_limit(&s) {
                hit = true;
                reset = reset.or_else(|| reset_in(&s));
            }
        }
    }
    hit.then_some(reset)
}

fn says_limit(s: &str) -> bool {
    let l = s.to_lowercase();
    l.contains("usage_limit_reached")
        || l.contains("rate_limit_error")
        || l.contains("usage limit reached")
        || l.contains("rate limit")
        || l.contains("api error: 429")
        || l.contains("status 429")
        || l.contains("\"429\"")
}

/// A reset time written as `...limit reached|<epoch seconds>`.
fn reset_in(s: &str) -> Option<i64> {
    let (_, rest) = s.split_once('|')?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    ms(&json!(digits.parse::<i64>().ok()?))
}

/// Seconds or milliseconds since the epoch, as ms.
fn ms(v: &Value) -> Option<i64> {
    let n = v
        .as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))?;
    (n > 0).then_some(if n < 100_000_000_000 { n * 1000 } else { n })
}

/// `14:05 UTC` (aiq does not know the owner's time zone).
fn clock(at: i64) -> String {
    let m = at.div_euclid(60_000).rem_euclid(1440);
    format!("{:02}:{:02} UTC", m / 60, m % 60)
}

/// The job's `why` for a limit.
pub fn why(reset: Option<i64>) -> String {
    match reset {
        Some(at) => format!(
            "{WHY}the engine hit a usage or rate limit that resets at {}",
            clock(at)
        ),
        None => format!("{WHY}the engine hit a usage or rate limit"),
    }
}

/// When a job stopped at a limit may resume: the reset (a minute after it),
/// else `limit_wait_minutes` from now. Also holds new workers on the whole
/// machine until then (kv `limit_until`).
pub fn pause_until(
    repo: &Repo,
    cfg: &Config,
    issue: &str,
    job: i64,
    reset: Option<i64>,
) -> Result<i64> {
    let now = now_i64();
    let wait = i64::try_from(cfg.number("limit_wait_minutes", 30)?).unwrap_or(30)
        * i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000);
    let until = reset
        .filter(|r| *r > now)
        .map_or(now + wait, |r| r + 60_000);
    let c = db::open()?;
    let was = db::kv_get(&c, "*", "limit_until")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    if until > was {
        db::kv_set(&c, "*", "limit_until", &until.to_string())?;
    }
    events::append(
        repo,
        Some(issue),
        "build",
        "limited",
        json!({"job": job, "until": until,
            "reason": format!("a usage or rate limit; it resumes at {}", clock(until))}),
    )?;
    Ok(until)
}

/// Why no new worker may start: a limit that has not reset yet.
pub fn hold() -> Result<Option<String>> {
    let c = db::open()?;
    let until = db::kv_get(&c, "*", "limit_until")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    Ok((until > now_i64()).then(|| {
        format!(
            "a usage or rate limit holds new workers until {}",
            clock(until)
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(lines: &[&str]) -> Option<Option<i64>> {
        hit_in(&lines.join("\n"))
    }

    #[test]
    fn spots_the_engines_own_limits_not_a_tools_output() {
        assert_eq!(
            log(&[
                r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1764633600}}"#,
                r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: 429 {\"error\":{\"type\":\"usage_limit_reached\"}}"}"#,
            ]),
            Some(Some(1_764_633_600_000))
        );
        assert_eq!(
            log(&["Claude AI usage limit reached|1764633600"]),
            Some(Some(1_764_633_600_000))
        );
        assert_eq!(
            log(&[
                r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"rate_limit_error"}"#
            ]),
            Some(None)
        );
        // A tool result that mentions a 429 is the worker's work, not a limit.
        assert_eq!(
            log(&[
                r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"retry on 429 usage_limit_reached"}]}}"#,
                r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1764633600}}"#,
            ]),
            None
        );
    }
}
