//! How often the owner had to step in, by cause: the measure that shows
//! whether aiq still sends the owner what a machine could settle (on one
//! day the owner made about 40 touches, 31 of them mechanical,
//! 2026-12-04). Each human action counts once, whether it came from the
//! command line or the dashboard (a dashboard Allow writes an `allow` and
//! an `owner` event). Machine actions are never counted. Answers and
//! unblocks made in ait itself leave no aiq event: they are named as not
//! measured, never guessed.

use crate::db::{self, Db};
use crate::error::Result;
use crate::measures::events_between;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The cause an `owner` event's state stands for, if it is a touch.
fn cause(to: &str) -> Option<&'static str> {
    Some(match to {
        "allowed" => "allow",
        "answered" => "answer",
        "refused" => "send back",
        "regate" => "gate again",
        "dropped" => "drop",
        "promoted" => "promote",
        "retried" => "try again",
        "point-filed" | "point-later" | "point-dropped" | "point-noted" => "review point",
        "approved" => "approve",
        _ => return None,
    })
}

/// The owner's touches in `from..until`, by cause.
pub fn by_cause(project: &str, from: i64, until: i64) -> Result<BTreeMap<&'static str, i64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT at_ms, COALESCE(issue, ''), to_state FROM events WHERE project = ?1
             AND kind = 'owner' AND at_ms >= ?2 AND at_ms < ?3 ORDER BY seq",
        )
        .db()?;
    let owner = st
        .query_map(params![project, from, until], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<(i64, String, String)>>>()
        .db()?;
    let allow = events_between(project, "allow", "", from, until)?;
    Ok(count(&owner, &allow))
}

/// Counts the touches: each `owner` event whose state is a touch, and
/// each command-line `allow` that has no dashboard twin (an `owner`
/// `allowed` event of the same issue within a minute).
fn count(
    owner: &[(i64, String, String)],
    allow: &[(i64, String, Value)],
) -> BTreeMap<&'static str, i64> {
    let mut out = BTreeMap::new();
    for (_, _, to) in owner {
        if let Some(c) = cause(to) {
            *out.entry(c).or_insert(0) += 1;
        }
    }
    for (a, i, _) in allow {
        let twin = owner
            .iter()
            .any(|(o, oi, to)| oi == i && to == "allowed" && (o - a).abs() <= 60_000);
        if !twin {
            *out.entry("allow").or_insert(0) += 1;
        }
    }
    out
}

/// The Bridge's line: the owner's touches over `days`, per publish (none
/// when nothing was published), by cause, and what is not measured.
pub fn bridge(project: &str, from: i64, until: i64, published: i64) -> Result<Value> {
    let by = by_cause(project, from, until)?;
    let total: i64 = by.values().sum();
    let asked = crate::points::asked(project, from, until)?;
    Ok(json!({
        "remarks": asked,
        "remarks_per_100": (published > 0).then(|| (asked as f64 * 100.0 / published as f64).round()),
        "total": total,
        "published": published,
        "per_publish": (published > 0).then(|| (total as f64 / published as f64 * 10.0).round() / 10.0),
        "by_cause": by.iter().map(|(c, n)| json!({"cause": c, "n": n})).collect::<Vec<_>>(),
        "unmeasured": "answers and unblocks made in ait itself",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_human_action_counts_once_and_machine_events_not_at_all() {
        let ev = |at: i64, id: &str| (at, id.to_string(), Value::Null);
        let o = |at: i64, id: &str, to: &str| (at, id.to_string(), to.to_string());
        let owner = [
            o(0, "A", "allowed"),
            o(10, "B", "answered"),
            o(20, "B", "regate"),
            o(30, "", "read"),
        ];
        // A's allow from the dashboard wrote both events; C's came from the
        // command line alone.
        let allow = [ev(5, "A"), ev(40, "C")];
        let by = count(&owner, &allow);
        assert_eq!(by.get("allow"), Some(&2));
        assert_eq!(by.get("answer"), Some(&1));
        assert_eq!(by.get("gate again"), Some(&1));
        assert_eq!(by.values().sum::<i64>(), 4, "{by:?}");
    }
}
