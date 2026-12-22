//! The append-only event log (design §12): one row per transition in the
//! `events` table of aiq.db, never updated. `aiq status`, the dashboard and
//! policy replay are views over it.

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
        .saturating_add(test_clock_ms())
}

/// How far a scenario has moved aiq's clock ahead, in milliseconds:
/// `AIQ_TEST_CLOCK_MS`, so a scene that needs time to pass (a usage
/// limit's reset) jumps over it instead of racing a real window. Debug
/// builds only, like a test hook should be; a release build ignores it.
fn test_clock_ms() -> u128 {
    if !cfg!(debug_assertions) {
        return 0;
    }
    static OFFSET: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        std::env::var("AIQ_TEST_CLOCK_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    })
}

pub fn now_i64() -> i64 {
    i64::try_from(now_ms()).unwrap_or(i64::MAX)
}

/// Appends one event. `kind` names the transition (`gate`, `publish`,
/// `integrate`, ...), `to` the state it ended in, `data` anything else.
pub fn append(repo: &Repo, issue: Option<&str>, kind: &str, to: &str, data: Value) -> Result<()> {
    let c = db::open()?;
    append_on(&c, repo, issue, kind, to, data)
}

/// [`append`] where only the project's name is known.
pub fn append_for(
    project: &str,
    issue: Option<&str>,
    kind: &str,
    to: &str,
    data: Value,
) -> Result<()> {
    db::open()?
        .execute(
            "INSERT INTO events(at_ms, project, issue, kind, to_state, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now_i64(), project, issue, kind, to, data.to_string()],
        )
        .db()?;
    Ok(())
}

/// [`append`] on an open connection, so the event can share a write with
/// what it records.
pub fn append_on(
    c: &rusqlite::Connection,
    repo: &Repo,
    issue: Option<&str>,
    kind: &str,
    to: &str,
    data: Value,
) -> Result<()> {
    c.execute(
        "INSERT INTO events(at_ms, project, issue, kind, to_state, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![now_i64(), repo.project, issue, kind, to, data.to_string()],
    )
    .db()?;
    Ok(())
}
