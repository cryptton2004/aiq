//! Rework keeps its place in line. A refused issue sent back to ready goes
//! before new work while its builder's claim is live (`crate::slots`), but
//! that claim's lease is the build time limit plus an hour: an issue that
//! waited longer for a slot fell back behind every newer ready issue. In
//! one week of a project's run (2026-12-15), 11 refused issues waited 4.6
//! to 66 hours while 91 first builds of newer issues started ahead of them.
//! So the ready list is ordered by aiq's own record instead: an issue
//! refused back to ready since its last build start goes first, the oldest
//! refusal first; the rest keep the policy's order.

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;
use serde_json::Value;
use std::collections::BTreeMap;

/// How far back a waiting refusal is looked for (one indexed scan a tick).
const LOOKBACK_MS: i64 = 14 * 24 * 3_600_000;

/// For each of `ids`, when it was refused back to ready, if that came
/// after its last build start (it waits for its rework to start).
pub fn waiting(repo: &Repo, ids: &[&str], now: i64) -> Result<BTreeMap<String, i64>> {
    let mut out = BTreeMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT COALESCE(issue, ''), at_ms, kind, data FROM events WHERE project = ?1
             AND at_ms >= ?2 AND ((kind = 'integrate' AND to_state = 'refused')
             OR (kind = 'build' AND to_state = 'started')) ORDER BY seq",
        )
        .db()?;
    let mut by: BTreeMap<String, Vec<(i64, String, String)>> = BTreeMap::new();
    let rows = st
        .query_map(params![repo.project, now - LOOKBACK_MS], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ),
            ))
        })
        .db()?;
    for row in rows {
        let (issue, e) = row.db()?;
        if ids.contains(&issue.as_str()) {
            by.entry(issue).or_default().push(e);
        }
    }
    for (id, rows) in by {
        if let Some(at) = pending(&rows) {
            out.insert(id, at);
        }
    }
    Ok(out)
}

/// The time of a refusal back to ready that no build start followed, from
/// `(at, kind, data)` rows in order.
fn pending(rows: &[(i64, String, String)]) -> Option<i64> {
    let mut at = None;
    for (t, kind, data) in rows {
        if kind == "build" {
            at = None;
        } else {
            let d: Value = serde_json::from_str(data).unwrap_or(Value::Null);
            at = (d["to"] == "ready").then_some(*t);
        }
    }
    at
}

/// `issues` (already in the policy's order) with those waiting for their
/// rework first, oldest refusal first; the order is otherwise kept.
pub fn first(repo: &Repo, issues: Vec<Value>, now: i64) -> Result<Vec<Value>> {
    let ids: Vec<&str> = issues.iter().filter_map(|i| i["id"].as_str()).collect();
    let wait = waiting(repo, &ids, now)?;
    Ok(order(issues, &wait))
}

fn order(issues: Vec<Value>, wait: &BTreeMap<String, i64>) -> Vec<Value> {
    let at = |i: &Value| i["id"].as_str().and_then(|id| wait.get(id)).copied();
    let (mut back, rest): (Vec<Value>, Vec<Value>) =
        issues.into_iter().partition(|i| at(i).is_some());
    back.sort_by_key(|i| at(i).unwrap_or(i64::MAX));
    back.extend(rest);
    back
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(t: i64, kind: &str, to: &str) -> (i64, String, String) {
        (t, kind.to_string(), json!({"to": to}).to_string())
    }

    #[test]
    fn only_a_refusal_back_to_ready_with_no_start_after_it_waits() {
        assert_eq!(pending(&[]), None);
        assert_eq!(
            pending(&[row(1, "build", ""), row(2, "integrate", "ready")]),
            Some(2)
        );
        // Started again since: not waiting.
        assert_eq!(
            pending(&[row(2, "integrate", "ready"), row(3, "build", "")]),
            None
        );
        // Blocked for the owner: not this queue's to start.
        assert_eq!(
            pending(&[row(1, "build", ""), row(2, "integrate", "blocked")]),
            None
        );
    }

    #[test]
    fn waiting_rework_goes_first_oldest_refusal_first() {
        let issues = vec![json!({"id": "A"}), json!({"id": "B"}), json!({"id": "C"})];
        let wait = BTreeMap::from([("C".to_string(), 5), ("B".to_string(), 9)]);
        let ids: Vec<String> = order(issues, &wait)
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["C", "B", "A"]);
    }
}
