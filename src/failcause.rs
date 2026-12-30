//! Why each job that did not end well failed, as one word from a fixed
//! list, kept on the job (`fail_cause`, with the reason in `fail_why`), so a
//! retro or a person can target the biggest cause. `aiq stats` tallies
//! builds and reviews by cause and refusals by cause and issue prefix.

use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Why a job did not end well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Timeout,
    Stalled,
    RepeatCall,
    Ceiling,
    /// It read on and changed no file.
    Stuck,
    NoCommit,
    Unproven,
    NoProgress,
    Precheck,
    Budget,
    Limit,
    Account,
    Machine,
    OwnerStop,
    /// Its issue was submitted again: what it read is not the current work.
    Superseded,
    /// A review left files unread that its brief did not show.
    Unread,
    /// A review wrote no verdict that could be read.
    NoVerdict,
    /// Its worker no longer held the issue or review.
    Released,
    /// A gate found a failure.
    Red,
    /// aiq did not take what the job produced.
    Refused,
    Other,
}

/// The causes, in the order reports list them.
pub const CAUSES: &[Cause] = &[
    Cause::Timeout,
    Cause::Stalled,
    Cause::RepeatCall,
    Cause::Ceiling,
    Cause::Stuck,
    Cause::NoCommit,
    Cause::Unproven,
    Cause::NoProgress,
    Cause::Precheck,
    Cause::Budget,
    Cause::Limit,
    Cause::Account,
    Cause::Machine,
    Cause::OwnerStop,
    Cause::Superseded,
    Cause::Unread,
    Cause::NoVerdict,
    Cause::Released,
    Cause::Red,
    Cause::Refused,
    Cause::Other,
];

impl Cause {
    /// The word stored and reported.
    pub fn word(self) -> &'static str {
        match self {
            Cause::Timeout => "timeout",
            Cause::Stalled => "stalled",
            Cause::RepeatCall => "repeat-call",
            Cause::Ceiling => "ceiling",
            Cause::Stuck => "stuck",
            Cause::NoCommit => "no-commit",
            Cause::Unproven => "unproven",
            Cause::NoProgress => "no-progress",
            Cause::Precheck => "precheck",
            Cause::Budget => "budget",
            Cause::Limit => "limit",
            Cause::Account => "account",
            Cause::Machine => "machine",
            Cause::OwnerStop => "owner-stop",
            Cause::Superseded => "superseded",
            Cause::Unread => "unread",
            Cause::NoVerdict => "no-verdict",
            Cause::Released => "released",
            Cause::Red => "red",
            Cause::Refused => "refused",
            Cause::Other => "other",
        }
    }
}

/// The cause of a build that ended with reason `why` (and job data `d`).
pub fn classify(why: &str, d: &Value) -> Cause {
    let w = why.to_lowercase();
    let has = |s: &str| w.contains(s);
    if matches!(
        d["refused_by"].as_str(),
        Some("signin" | "account" | "billing" | "held")
    ) {
        Cause::Account
    } else if d["aiq_error"].is_string()
        || has("worker process is gone")
        || has("out of memory")
        || has("outofmemory")
        || d["prepare_error"].is_string()
    {
        Cause::Machine
    } else if crate::holds::limit_hit(None, d) || has("usage limit") {
        Cause::Limit
    } else if w.starts_with("budget:") || has("token budget") {
        Cause::Budget
    } else if w.starts_with("no progress") {
        Cause::NoProgress
    } else if crate::meter::limits::at_ceiling(why) {
        Cause::Ceiling
    } else if crate::meter::limits::is_stuck(why) {
        Cause::Stuck
    } else if w.starts_with("the pre-queue check fails") {
        Cause::Precheck
    } else if has("call 3 times") {
        Cause::RepeatCall
    } else if has("no new output") {
        Cause::Stalled
    } else if has("time limit") {
        Cause::Timeout
    } else if has("without a commit") || has("left no branch") || has("no commit") {
        Cause::NoCommit
    } else if has("criteria were proven") || has("evidence check failed") || has("not proven") {
        Cause::Unproven
    } else if has("stopped by the owner") || w.starts_with("owner: ") {
        Cause::OwnerStop
    } else {
        Cause::Other
    }
}

/// [`classify`], or `default` where the reason names no known cause.
pub fn or(why: &str, d: &Value, default: Cause) -> Cause {
    match classify(why, d) {
        Cause::Other => default,
        c => c,
    }
}

/// Keeps the cause and reason on the job.
pub fn record(job: i64, why: &str, d: &Value) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.fail_cause', ?1, '$.fail_why', ?2) WHERE id = ?3",
        params![classify(why, d).word(), why, job],
    )
    .db()?;
    Ok(())
}

/// Builds and reviews by cause, and refusals by cause and by issue prefix,
/// since `from`: `{"builds": {cause: n}, "reviews": {cause: n},
/// "refusals": {cause: {prefix: n}}}`.
pub fn tally(project: &str, from: i64) -> Result<Value> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT kind, json_extract(data, '$.fail_cause') FROM jobs WHERE project = ?1
             AND kind IN ('build', 'verify') AND started >= ?2
             AND json_extract(data, '$.fail_cause') IS NOT NULL",
        )
        .db()?;
    let mut builds: BTreeMap<String, i64> = BTreeMap::new();
    let mut reviews: BTreeMap<String, i64> = BTreeMap::new();
    for r in st
        .query_map(params![project, from], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .db()?
    {
        let (kind, cause) = r.db()?;
        let by = if kind == "build" {
            &mut builds
        } else {
            &mut reviews
        };
        *by.entry(cause).or_default() += 1;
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
    Ok(json!({"builds": builds, "reviews": reviews, "refusals": refusals}))
}

/// `aiq stats`' failures field and its line of text.
pub fn add(project: &str, from: i64, n: &mut Value, text: &mut String) -> Result<()> {
    let f = tally(project, from)?;
    let by_cause = |of: &str| -> Vec<String> {
        CAUSES
            .iter()
            .map(|c| c.word())
            .filter_map(|c| f[of][c].as_i64().map(|k| format!("{c} {k}")))
            .collect()
    };
    let (builds, reviews) = (by_cause("builds"), by_cause("reviews"));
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
    if !builds.is_empty() || !reviews.is_empty() || !refusals.is_empty() {
        let said = |l: &[String]| match l {
            [] => "none".to_string(),
            l => l.join(", "),
        };
        text.push_str(&format!(
            "  failed builds by cause: {}; reviews that ended early: {}; refusals by cause: {}\n",
            said(&builds),
            said(&reviews),
            said(&refusals)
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
        let c = |w: &str| classify(w, &d).word();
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
        assert_eq!(
            c("stopped at the token ceiling: 5000000 tokens read"),
            "ceiling"
        );
        assert_eq!(c("the pre-queue check fails at build"), "precheck");
        assert_eq!(c("something else"), "other");
        assert_eq!(
            classify("x", &json!({"aiq_error": "spawn"})),
            super::Cause::Machine
        );
    }
}
