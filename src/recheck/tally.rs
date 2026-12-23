//! How the pre-queue checks went, for `aiq stats`.

use super::prequeue::{LATE, NO_SLOT, NOT_RUN};
use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;
use serde_json::{Value, json};

/// How the checks that ended since `from` went: `runs`, `passed`, `failed`,
/// `undecided` (with `undecided_by` cause), `skipped` while the command was
/// paused, and `median_min`, waiting for a slot included.
pub fn numbers(project: &str, from: i64) -> Result<Value> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT json_extract(data, '$.precheck') FROM jobs WHERE project = ?1
             AND kind = 'build' AND json_extract(data, '$.precheck.state') = 'done'
             AND json_extract(data, '$.precheck.ended') >= ?2",
        )
        .db()?;
    let rows: Vec<String> = st
        .query_map(params![project, from], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let (mut passed, mut failed, mut skipped) = (0, 0, 0);
    let mut by: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    let mut took: Vec<i64> = Vec::new();
    for v in rows {
        let p: Value = serde_json::from_str(&v).unwrap_or(Value::Null);
        let why = p["why"].as_str().unwrap_or("");
        if why.starts_with(NOT_RUN) {
            skipped += 1;
            continue;
        }
        took.push(p["ended"].as_i64().unwrap_or(0) - p["asked"].as_i64().unwrap_or(0));
        match p["result"].as_str() {
            Some("passed") => passed += 1,
            Some("change fails") => failed += 1,
            _ => *by.entry(cause(why)).or_default() += 1,
        }
    }
    took.sort_unstable();
    let median = took
        .get(took.len() / 2)
        .map(|ms| (*ms as f64 / 6_000.0).round() / 10.0);
    Ok(
        json!({"runs": took.len(), "passed": passed, "failed": failed,
        "undecided": by.values().sum::<i64>(), "undecided_by": by,
        "skipped": skipped, "median_min": median}),
    )
}

/// One word for why a check decided nothing.
fn cause(why: &str) -> &'static str {
    if why.starts_with(LATE) {
        "time"
    } else if why == NO_SLOT {
        "no slot"
    } else if why.contains("conflicts with main") {
        "conflict"
    } else if why.starts_with("main") {
        "main"
    } else {
        "machine"
    }
}
