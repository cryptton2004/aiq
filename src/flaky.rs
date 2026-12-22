//! Confirmed flakes (issue #51). A suspect or known-flake red
//! ([`crate::redgate`]) leaves a pending retry; the issue is then gated
//! alone. Only when that retry is a real run of the same issue, tip and
//! tree, is green, and passed each test that failed, is the pair recorded:
//! a flake, with its red and green gate runs. A branch whose red repeats
//! (a test that reads the whole tree and refuses what the branch added,
//! 2026-12-06) is charged and never recorded. Confirmed flakes show on the
//! Gate page; they never wait on the owner.

pub mod bug;

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::redgate::env_key;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Where confirmed pairs are kept: `{test: [{issue, sig, red_job,
/// green_job, at}]}`. Older aiq counted first reds under other keys; they
/// are not read.
const PAIRS: &str = "flake_pairs";

/// Tests a gate's own retry passed (its optional `flaky-tests.txt`), per
/// test over real runs since `from`, most first: reporting only, they
/// change no charging.
pub fn gate_retried(project: &str, from: i64) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT j.value, COUNT(*), MAX(e.at_ms) FROM events e, json_each(e.data, '$.gate_flaky') j
             WHERE e.project = ?1 AND e.kind = 'gate' AND e.to_state IN ('green', 'red')
             AND e.at_ms >= ?2 GROUP BY j.value ORDER BY COUNT(*) DESC, j.value LIMIT 30",
        )
        .db()?;
    st.query_map(params![project, from], |r| {
        Ok(
            json!({"test": r.get::<_, String>(0)?, "runs": r.get::<_, i64>(1)?,
            "last_ms": r.get::<_, i64>(2)?}),
        )
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// The newest gate job of `project` (the run that just ended).
pub fn last_gate_job(c: &Connection, project: &str) -> Result<Option<i64>> {
    c.query_row(
        "SELECT MAX(id) FROM jobs WHERE project = ?1 AND kind = 'gate'",
        params![project],
        |r| r.get(0),
    )
    .db()
}

fn pending_of(c: &Connection, project: &str, id: &str) -> Result<Value> {
    Ok(db::kv_get(c, project, &env_key(id))?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .map(|v| v["suspect"].clone())
        .unwrap_or(Value::Null))
}

/// `id` waits for the retry of a suspect red: it is gated alone.
pub fn pending(repo: &Repo, id: &str) -> Result<bool> {
    let c = db::open()?;
    Ok(!pending_of(&c, &repo.project, id)?.is_null())
}

/// A green gate of `members` (issue, tip) on `tree` that passed `passed`:
/// a member whose pending suspect was on this tip and tree, and whose
/// failed tests this run passed, failed and then passed the same commit.
/// The pair is recorded per test.
pub fn confirm(
    repo: &Repo,
    members: &[(String, String)],
    tree: &str,
    passed: &[String],
) -> Result<()> {
    let c = db::open()?;
    for (id, tip) in members {
        let raw = db::kv_get(&c, &repo.project, &env_key(id))?
            .and_then(|v| serde_json::from_str::<Value>(&v).ok())
            .unwrap_or(Value::Null);
        let s = &raw["suspect"];
        if s.is_null() {
            continue;
        }
        let tests: Vec<String> = s["tests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str().map(str::to_string))
            .collect();
        let ran = raw["tip"] == tip.as_str()
            && s["tree"] == tree
            && !tests.is_empty()
            && tests.iter().all(|t| passed.contains(t));
        if ran {
            let green = last_gate_job(&c, &repo.project)?;
            record(&c, &repo.project, id, &tests, s, green)?;
            events::append(
                repo,
                Some(id),
                "flake",
                "confirmed",
                json!({"tests": tests, "red_job": s["red_job"], "green_job": green, "tree": tree}),
            )?;
        }
        // Green either way: not charged, and nothing more to wait for.
        db::kv_set(&c, &repo.project, &env_key(id), "")?;
    }
    Ok(())
}

/// `tests` failed in the gate `job` of `id` and passed when that gate ran
/// them again: each is a confirmed pair of its own.
pub fn rerun(repo: &Repo, id: &str, tests: &[String], sig: &str, job: i64) -> Result<()> {
    if tests.is_empty() {
        return Ok(());
    }
    let c = db::open()?;
    let s = json!({"sig": sig, "red_job": job});
    record(&c, &repo.project, id, tests, &s, Some(job))
}

fn record(
    c: &Connection,
    project: &str,
    id: &str,
    tests: &[String],
    s: &Value,
    green: Option<i64>,
) -> Result<()> {
    let mut all: serde_json::Map<String, Value> = db::kv_get(c, project, PAIRS)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    for t in tests {
        let list = all.entry(t.clone()).or_insert_with(|| json!([]));
        if let Some(a) = list.as_array_mut() {
            // One red is one pair, even when its rerun and its retry passed.
            if a.iter()
                .any(|p| !p["red_job"].is_null() && p["red_job"] == s["red_job"])
            {
                continue;
            }
            a.push(
                json!({"issue": id, "sig": s["sig"], "red_job": s["red_job"],
                "green_job": green, "at": now_i64()}),
            );
            // The newest 20 pairs of a test are enough to show it.
            let over = a.len().saturating_sub(20);
            a.drain(..over);
        }
    }
    db::kv_set(c, project, PAIRS, &Value::Object(all).to_string())
}

/// Confirmed flaky tests since `from`, most pairs first: `{test, pairs,
/// issues, last: {issue, red_job, green_job, at}}`.
pub fn confirmed(project: &str, from: i64) -> Result<Vec<Value>> {
    let c = db::open()?;
    let all: serde_json::Map<String, Value> = db::kv_get(&c, project, PAIRS)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    let mut out: Vec<Value> = all
        .into_iter()
        .filter_map(|(t, v)| {
            let pairs: Vec<Value> = v
                .as_array()?
                .iter()
                .filter(|p| p["at"].as_i64().unwrap_or(0) >= from)
                .cloned()
                .collect();
            let last = pairs.last()?.clone();
            let mut issues: Vec<&str> = Vec::new();
            for p in &pairs {
                if let Some(i) = p["issue"].as_str().filter(|i| !issues.contains(i)) {
                    issues.push(i);
                }
            }
            Some(json!({"test": t, "pairs": pairs.len(), "issues": issues, "last": last}))
        })
        .collect();
    out.sort_by_key(|v| std::cmp::Reverse(v["pairs"].as_u64().unwrap_or(0)));
    Ok(out)
}
