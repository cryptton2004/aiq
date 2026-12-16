//! A tracker that does not answer is backed off. One project's ait hung up
//! to 120 s on every call while its scheduling pass held the shared
//! dispatch lock, so the other projects' passes got BUSY errors and ticks
//! up to 7 minutes long (2026-12-16). After a routine ait call of a project
//! times out, every ait call of that project fails at once (`AIT_BACKOFF`)
//! and both halves of its pass are skipped: 10 minutes, doubling on each
//! further timeout, at most 2 hours. The first routine call that succeeds
//! after the wait clears it. Waits on me shows it from this record alone,
//! so the page never waits for the tracker.

use crate::db;
use crate::error::{AiqError, Result};
use crate::events::now_i64;
use serde_json::{Value, json};
use std::time::Duration;

/// kv key: `{"until", "n", "at"}`: no call before `until`, `n` timeouts
/// in a row, the last one recorded at `at` (all ms).
const KEY: &str = "ait_backoff";
const FIRST_MS: i64 = 10 * 60_000;
const MOST_MS: i64 = 2 * 60 * 60_000;

/// How long a routine ait call may take: 120 s, or
/// `AIQ_TEST_AIT_ROUTINE_MS` in tests.
pub fn routine() -> Duration {
    std::env::var("AIQ_TEST_AIT_ROUTINE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(120))
}

fn get(project: &str) -> Option<Value> {
    let c = db::open().ok()?;
    db::kv_get(&c, project, KEY)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
}

/// Why `project`'s tracker is not asked now, if it is backed off.
pub fn active(project: &str) -> Option<String> {
    let b = get(project)?;
    let until = b["until"].as_i64()?;
    let left = until - now_i64();
    (left > 0).then(|| {
        format!(
            "{project}'s tracker is not answering ({} ait timeout(s) in a row); \
             aiq asks it again in {} min",
            b["n"].as_i64().unwrap_or(1),
            (left + 59_999) / 60_000
        )
    })
}

/// The error a call gets while its tracker is backed off.
pub fn refused(why: String) -> AiqError {
    AiqError::new("AIT_BACKOFF", why)
        .retryable()
        .next("aiq project list (check the project's ait); it is asked again by itself")
}

/// A routine call that started at `started` timed out. Calls that time
/// out together (one outage) count once.
pub fn timed_out(project: &str, started: i64) -> Result<()> {
    let c = db::open()?;
    db::write(&c, |c| {
        let was: Value = db::kv_get(c, project, KEY)?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or(Value::Null);
        if was["at"].as_i64().is_some_and(|at| at >= started) {
            return Ok(());
        }
        let n = was["n"].as_i64().unwrap_or(0) + 1;
        let wait = FIRST_MS
            .saturating_mul(1i64 << (n - 1).clamp(0, 10))
            .min(MOST_MS);
        let now = now_i64();
        let v = json!({"until": now + wait, "n": n, "at": now});
        db::kv_set(c, project, KEY, &v.to_string())
    })
}

/// A routine call that started at `started` answered: a backoff set
/// before it started is over.
pub fn answered(project: &str, started: i64) {
    if get(project).is_some_and(|b| b["at"].as_i64().is_some_and(|at| at < started))
        && let Ok(c) = db::open()
    {
        let _ = db::kv_set(&c, project, KEY, "");
    }
}
