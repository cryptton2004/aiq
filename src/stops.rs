//! How many times an issue's builds were stopped for their own sake since
//! the issue last moved on, and when that is once too often. Charged stops
//! are `build` events with `charged: true` and their `cause`; budget pauses,
//! usage limits, aiq's own faults and a clarified "no progress" are not.

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::failcause::Cause;
use rusqlite::params;
use std::collections::BTreeMap;

/// Stops of one cause after which the issue waits for the owner.
const SAME: i64 = 2;
/// Stops of any causes together after which it does.
const ANY: i64 = 4;

/// The charged stops of an issue's builds since it last moved on.
#[derive(Debug, Default)]
pub struct Stops {
    by: BTreeMap<String, i64>,
    pub total: i64,
    /// Triage has given it a retry since then: the next charged stop is the
    /// owner's.
    pub triaged: bool,
}

impl Stops {
    /// How often it was stopped, as the block's reason says it, when one
    /// more stop over `cause` is the last.
    pub fn last(&self, cause: Cause) -> Option<&'static str> {
        if self.by.get(cause.word()).copied().unwrap_or(0) + 1 >= SAME {
            Some("twice")
        } else if self.total + 1 >= ANY {
            Some("4 times")
        } else {
            None
        }
    }
}

/// The charged stops of `id`'s builds since it last moved on. One written
/// before stops had a cause counts as `other`.
pub fn before(repo: &Repo, id: &str) -> Result<Stops> {
    let since = since(repo, id)?;
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT COALESCE(json_extract(data, '$.cause'), 'other'), COUNT(*) FROM events
             WHERE project = ?1 AND issue = ?2 AND seq > ?3
             AND kind = 'build' AND json_extract(data, '$.charged') = 1 GROUP BY 1",
        )
        .db()?;
    let mut s = Stops::default();
    for r in st
        .query_map(params![repo.project, id, since], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .db()?
    {
        let (cause, n) = r.db()?;
        s.total += n;
        s.by.insert(cause, n);
    }
    let triaged: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND issue = ?2 AND seq > ?3
             AND kind = 'triage' AND to_state = 'applied'
             AND json_extract(data, '$.action') = 'retry'",
            params![repo.project, id, since],
            |r| r.get(0),
        )
        .db()?;
    s.triaged = triaged > 0;
    Ok(s)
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
    use super::*;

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

    #[test]
    fn two_stops_of_one_cause_or_four_in_all_are_the_last() {
        let s = |causes: &[&str]| Stops {
            by: causes.iter().map(|c| (c.to_string(), 1)).collect(),
            total: causes.len() as i64,
            triaged: false,
        };
        assert_eq!(s(&[]).last(Cause::Stalled), None);
        assert_eq!(s(&["ceiling"]).last(Cause::Precheck), None);
        assert_eq!(s(&["ceiling"]).last(Cause::Ceiling), Some("twice"));
        let three = s(&["ceiling", "precheck", "stalled"]);
        assert_eq!(three.last(Cause::NoCommit), Some("4 times"));
    }
}
