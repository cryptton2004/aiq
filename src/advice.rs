//! A builder stopped twice is started once more, in a fresh session, with
//! the project's standing advice, before it waits on the owner.
//!
//! The incident (2026-12-05): six of eleven items on Waits on me were
//! builders aiq had stopped itself (no output for 20 minutes, the same call
//! three times, polling, the rework ceiling). The owner answered all six
//! with nearly the same words. `stop_advice` holds those words; with it set,
//! a second stop restarts the build `stop_retries` times with the stop's
//! reason and the advice, and only then asks the owner. An answer of the
//! owner's on the issue starts the count again.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;

/// The brief's reason for a fresh session after `why`, when the project
/// has advice and the issue has tries left; `None` sends it to the owner.
pub fn retry(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    times: &str,
    why: &str,
) -> Result<Option<String>> {
    let advice = cfg.get("stop_advice", "");
    let advice = advice.trim();
    if advice.is_empty() {
        return Ok(None);
    }
    let max = cfg.num("stop_retries")? as i64;
    let c = db::open()?;
    // Fresh starts since the owner last answered this issue.
    let since: i64 = c
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events WHERE project = ?1 AND issue = ?2 \
             AND kind = 'owner'",
            params![repo.project, id],
            |r| r.get(0),
        )
        .db()?;
    let used: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND issue = ?2 \
             AND kind = 'build' AND to_state = 'advised' AND seq > ?3",
            params![repo.project, id, since],
            |r| r.get(0),
        )
        .db()?;
    if used >= max {
        return Ok(None);
    }
    Ok(Some(format!(
        "it was stopped {times} ({why}); this is a fresh session with the project's advice \
         instead of a question to the owner. Advice: {advice}"
    )))
}
