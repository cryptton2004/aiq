//! Faults that are aiq's or the machine's, not the work's: a worker
//! process that vanished (a crash, a reboot, an aiq update), or an engine
//! aiq could not start ([`crate::aiq_errors`]).
//!
//! - **Positive evidence.** One look that does not find a job's process is
//!   not proof (on Windows `tasklist` can fail, and a pid can be reused): the
//!   job is looked at again on a later tick, at least half a minute after
//!   the first miss, and only a second miss makes it gone.
//! - **Never charged.** A job lost this way is marked `data.aiq_error`, so
//!   it charges the issue no stop, never counts toward the breaker and shows
//!   as an aiq error. Before a new worker starts, aiq checks the job is still
//!   the issue's (its claim is live and of the job's session).
//! - **Capped and visible.** After `fault_retries` such faults on one
//!   issue's jobs of one kind (since that kind last ended well there, or
//!   since the owner last said to try again), aiq stops retrying and
//!   parks the issue: `blocked` with a reason that starts `aiq fault:`,
//!   listed on Waits on me as an aiq fault with one button, "Try again".
//!   It is never a question about the work.
//!
//! A session is resumed only once aiq has seen its first turn in the
//! engine's log, on the engine and model that ran it ([`resumable`]).

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::failcause::Cause;
use crate::jobs::end::{End, end};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

/// What a look at a job's process found.
#[derive(Debug, PartialEq)]
pub enum Seen {
    Alive,
    /// Not found once: looked at again later before it counts as gone.
    Checking,
    Gone,
}

/// The start of a parked issue's reason.
pub const PARKED: &str = "aiq fault: ";

/// How long after a first miss a second one proves a process gone.
fn recheck_ms() -> i64 {
    i64::try_from(crate::worker::minute_ms() / 2).unwrap_or(30_000)
}

/// Looks at a job's process (not one that already exited; `alive` is what
/// one look found): alive, or missed once (`gone_seen` written to the job),
/// or gone on a second miss at least [`recheck_ms`] later.
pub fn look(job: i64, alive: bool, data: &Value) -> Result<Seen> {
    if alive {
        return Ok(Seen::Alive);
    }
    let now = now_i64();
    Ok(match data["gone_seen"].as_i64() {
        Some(at) => verdict(at, now),
        None => {
            let c = db::open()?;
            c.execute(
                "UPDATE jobs SET data = json_set(data, '$.gone_seen', ?1) WHERE id = ?2",
                params![now, job],
            )
            .db()?;
            Seen::Checking
        }
    })
}

fn verdict(first_miss: i64, now: i64) -> Seen {
    if now - first_miss >= recheck_ms() {
        Seen::Gone
    } else {
        Seen::Checking
    }
}

/// Marks a job as lost to a fault (`why`), not to the work.
pub fn mark(job: i64, state: &str, why: &str) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET state = ?1, ended = COALESCE(ended, ?2),
         data = json_set(data, '$.aiq_error', ?3) WHERE id = ?4",
        params![state, now_i64(), why, job],
    )
    .db()?;
    match state {
        "failed" => end(job, End::Failed(Cause::Machine, why)),
        "interrupted" => end(job, End::Interrupted(Cause::Machine, why)),
        _ => Ok(()),
    }
}

/// Why job `job` was lost: its worker's own words when it could not prepare
/// the job's checkout, else `default`.
pub fn gone_why(job: i64, default: &str) -> String {
    let said: Option<String> = db::open().ok().and_then(|c| {
        c.query_row(
            "SELECT json_extract(data, '$.prepare_error') FROM jobs WHERE id = ?1",
            params![job],
            |r| r.get(0),
        )
        .ok()
        .flatten()
    });
    said.unwrap_or_else(|| default.to_string())
}

/// How many of `issue`'s `kind` jobs were lost to a fault since one of them
/// last ended well, or since the owner last said to try again.
pub fn count(repo: &Repo, kind: &str, issue: &str) -> Result<i64> {
    let c = db::open()?;
    let good: i64 = c
        .query_row(
            "SELECT COALESCE(MAX(started), 0) FROM jobs WHERE project = ?1 AND kind = ?2
             AND issue = ?3 AND state = 'ok'",
            params![repo.project, kind, issue],
            |r| r.get(0),
        )
        .db()?;
    let retried: Option<i64> = c
        .query_row(
            "SELECT MAX(at_ms) FROM events WHERE project = ?1 AND issue = ?2 AND kind = 'owner'
             AND to_state = 'retried'",
            params![repo.project, issue],
            |r| r.get(0),
        )
        .optional()
        .db()?
        .flatten();
    let from = good.max(retried.unwrap_or(0));
    c.query_row(
        "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = ?2 AND issue = ?3
         AND started >= ?4 AND json_extract(data, '$.aiq_error') IS NOT NULL",
        params![repo.project, kind, issue, from],
        |r| r.get(0),
    )
    .db()
}

/// The reason a parked issue is blocked with.
pub fn parked_reason(kind: &str, n: i64, why: &str) -> String {
    format!(
        "{PARKED}aiq lost its {kind} worker {n} times ({why}); not charged to the work. \
         NEXT: fix what stops aiq's workers, then Try again on Waits on me"
    )
}

/// Whether the build job `from` left a session that `engine` and `model`
/// can resume: it ran on that engine and model, and its log shows the
/// session's first turn (a session aiq only asked for may not exist: the
/// engine answers "No conversation found", 2026-12-04).
pub fn resumable(from: i64, engine: &str, model: &str) -> Result<bool> {
    let c = db::open()?;
    let data: Option<String> = c
        .query_row("SELECT data FROM jobs WHERE id = ?1", params![from], |r| {
            r.get(0)
        })
        .optional()
        .db()?;
    let d: Value = serde_json::from_str(&data.unwrap_or_default()).unwrap_or(Value::Null);
    if d["engine"] != engine || d["model"] != model {
        return Ok(false);
    }
    let log = std::fs::read_to_string(d["log"].as_str().unwrap_or("")).unwrap_or_default();
    Ok(first_turn(&log))
}

/// Whether a stream-json log holds a model turn: an assistant message with
/// its usage, not one the engine wrote itself (`<synthetic>`, an API error).
pub fn first_turn(log: &str) -> bool {
    log.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .any(|v| {
            v["type"] == "assistant"
                && v["message"]["usage"].is_object()
                && v["message"]["model"] != "<synthetic>"
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_miss_is_not_proof_a_second_one_later_is() {
        let at = 1_000_000;
        assert_eq!(verdict(at, at + 1), Seen::Checking);
        assert_eq!(verdict(at, at + recheck_ms()), Seen::Gone);
    }

    #[test]
    fn a_session_is_known_only_after_its_first_turn() {
        let none = r#"{"type":"result","subtype":"error_during_execution","num_turns":0}"#;
        assert!(!first_turn(none));
        assert!(!first_turn("No conversation found with session ID: x"));
        let turn = r#"{"type":"assistant","message":{"usage":{"input_tokens":5}}}"#;
        assert!(first_turn(&format!("{none}\n{turn}\n")));
        // The engine's own words for an API error are no turn.
        let own =
            r#"{"type":"assistant","message":{"model":"<synthetic>","usage":{"input_tokens":0}}}"#;
        assert!(!first_turn(own));
    }

    #[test]
    fn a_parked_reason_says_it_is_aiqs_not_the_works() {
        let r = parked_reason("build", 2, "the worker process is gone");
        assert!(r.starts_with(PARKED) && r.contains("not charged") && !r.contains("wake: owner"));
    }
}
