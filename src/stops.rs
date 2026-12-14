//! How many times an issue's builds were stopped for their own sake since
//! the issue last moved on: "stopped twice, then the owner". A count kept
//! in the run that carries on was lost whenever the work came back by
//! another way (a refusal's rework, triage's retry): one issue was stopped
//! four times, counted 0, 1, 0, 1, before it reached the owner
//! (2026-12-14). Charged stops are the `build` events written with
//! `charged: true`; the count starts again at the issue's last submit, its
//! last block (whoever brings it back gives it a new allowance) or the
//! owner's last action on it. After triage's retry, though, the next
//! charged stop goes to the owner. Budget pauses, usage limits, aiq's own
//! faults and a clarified "no progress" are never charged.

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;

/// Charged stops of `id`'s builds since it last moved on, and whether
/// triage has given it a retry since then.
pub fn before(repo: &Repo, id: &str) -> Result<(i64, bool)> {
    let since = since(repo, id)?;
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND issue = ?2 AND seq > ?3
             AND kind = 'build' AND json_extract(data, '$.charged') = 1",
            params![repo.project, id, since],
            |r| r.get(0),
        )
        .db()?;
    let triaged: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND issue = ?2 AND seq > ?3
             AND kind = 'triage' AND to_state = 'applied'
             AND json_extract(data, '$.action') = 'retry'",
            params![repo.project, id, since],
            |r| r.get(0),
        )
        .db()?;
    Ok((n, triaged > 0))
}

/// The event the count starts after: the issue's last submit, block or
/// owner action.
pub fn since(repo: &Repo, id: &str) -> Result<i64> {
    let c = db::open()?;
    c.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM events WHERE project = ?1 AND issue = ?2
         AND (kind = 'owner' OR (kind = 'build' AND to_state IN ('submitted', 'blocked')))",
        params![repo.project, id],
        |r| r.get(0),
    )
    .db()
}

/// The reason an issue is blocked with when a build stops again after
/// triage's retry: the owner's, never triage's again.
pub fn after_triage(why: &str) -> String {
    format!("build stopped again after triage's retry: {why} wake: owner")
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_stop_after_triages_retry_is_never_triages_again() {
        let r = super::after_triage("stopped at the time limit (150 min)");
        assert!(r.ends_with("wake: owner"), "{r}");
        assert_eq!(crate::triage::cause(&r), None);
        assert_eq!(
            crate::triage::cause("build stopped twice: x wake: owner"),
            Some("build")
        );
    }
}
