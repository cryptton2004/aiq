//! Why each failed build failed, as one word from a short fixed list, kept
//! on the job where the failure is decided (`fail_cause`, with the reason
//! in `fail_why`), so a retro or a person can target the biggest cause
//! instead of counting outcomes. `aiq stats` tallies builds by cause and
//! refusals by cause and issue prefix.

use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The causes, in the order reports list them.
pub const CAUSES: &[&str] = &[
    "timeout",
    "stalled",
    "repeat-call",
    "no-commit",
    "unproven",
    "no-progress",
    "budget",
    "limit",
    "account",
    "machine",
    "owner-stop",
    "other",
];

/// The cause of a build that ended with reason `why` (and job data `d`).
pub fn classify(why: &str, d: &Value) -> &'static str {
    let w = why.to_lowercase();
    let has = |s: &str| w.contains(s);
    if matches!(
        d["refused_by"].as_str(),
        Some("signin" | "account" | "billing" | "held")
    ) {
        "account"
    } else if d["aiq_error"].is_string()
        || has("worker process is gone")
        || has("out of memory")
        || has("outofmemory")
        || d["prepare_error"].is_string()
    {
        "machine"
    } else if crate::holds::limit_hit(None, d) || has("usage limit") {
        "limit"
    } else if w.starts_with("budget:") || has("token budget") {
        "budget"
    } else if w.starts_with("no progress") {
        "no-progress"
    } else if has("call 3 times") {
        "repeat-call"
    } else if has("no new output") {
        "stalled"
    } else if has("time limit") {
        "timeout"
    } else if has("without a commit") || has("left no branch") || has("no commit") {
        "no-commit"
    } else if has("criteria were proven") || has("evidence check failed") || has("not proven") {
        "unproven"
    } else if has("stopped by the owner") || w.starts_with("owner: ") {
        "owner-stop"
    } else {
        "other"
    }
}

/// Keeps the cause and reason on the job.
pub fn record(job: i64, why: &str, d: &Value) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.fail_cause', ?1, '$.fail_why', ?2) WHERE id = ?3",
        params![classify(why, d), why, job],
    )
    .db()?;
    Ok(())
}

/// Builds by cause, and refusals by cause and by issue prefix, since
/// `from`: `{"builds": {cause: n}, "refusals": {cause: {prefix: n}}}`.
pub fn tally(project: &str, from: i64) -> Result<Value> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT json_extract(data, '$.fail_cause') FROM jobs WHERE project = ?1
             AND kind = 'build' AND started >= ?2
             AND json_extract(data, '$.fail_cause') IS NOT NULL",
        )
        .db()?;
    let mut builds: BTreeMap<String, i64> = BTreeMap::new();
    for cause in st
        .query_map(params![project, from], |r| r.get::<_, String>(0))
        .db()?
    {
        *builds.entry(cause.db()?).or_default() += 1;
    }
    let mut st = c
        .prepare(
            "SELECT COALESCE(issue, ''), COALESCE(json_extract(data, '$.cause'), '?') FROM events
             WHERE project = ?1 AND kind = 'integrate' AND to_state = 'refused' AND at_ms >= ?2",
        )
        .db()?;
    let mut refusals: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    for r in st
        .query_map(params![project, from], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .db()?
    {
        let (issue, cause) = r.db()?;
        let prefix = issue.split('-').next().unwrap_or("").to_string();
        *refusals
            .entry(cause)
            .or_default()
            .entry(prefix)
            .or_default() += 1;
    }
    Ok(json!({"builds": builds, "refusals": refusals}))
}

/// `aiq stats`' failures field and its line of text.
pub fn add(project: &str, from: i64, n: &mut Value, text: &mut String) -> Result<()> {
    let f = tally(project, from)?;
    let builds: Vec<String> = CAUSES
        .iter()
        .filter_map(|c| f["builds"][c].as_i64().map(|k| format!("{c} {k}")))
        .collect();
    let refusals: Vec<String> = f["refusals"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(c, by)| {
            let total: i64 = by
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(_, v)| v.as_i64())
                .sum();
            format!("{c} {total}")
        })
        .collect();
    if !builds.is_empty() || !refusals.is_empty() {
        text.push_str(&format!(
            "  failed builds by cause: {}; refusals by cause: {}\n",
            if builds.is_empty() {
                "none".to_string()
            } else {
                builds.join(", ")
            },
            if refusals.is_empty() {
                "none".to_string()
            } else {
                refusals.join(", ")
            }
        ));
    }
    n["failures"] = f;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::classify;
    use serde_json::json;

    #[test]
    fn each_stop_reason_has_one_cause() {
        let d = json!({});
        let c = |w: &str| classify(w, &d);
        assert_eq!(c("stopped at the time limit (60 min)"), "timeout");
        assert_eq!(
            c("stopped: no new output for 20 min (no progress)"),
            "stalled"
        );
        assert_eq!(
            c(
                "stopped: the same Bash call 3 times with the same answer and no commit (no progress)"
            ),
            "repeat-call"
        );
        assert_eq!(c("it exited without a commit on task/A-1"), "no-commit");
        assert_eq!(
            c("it stopped before its criteria were proven: x"),
            "unproven"
        );
        assert_eq!(
            c("no progress: the rework after the [review] refusal ..."),
            "no-progress"
        );
        assert_eq!(c("budget: stopped at 85% of its token budget"), "budget");
        assert_eq!(c("the worker process is gone (a crash)"), "machine");
        assert_eq!(c("something else"), "other");
        assert_eq!(classify("x", &json!({"aiq_error": "spawn"})), "machine");
    }
}
