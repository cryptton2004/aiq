//! Putting back what the engine refused over the account: a build pauses
//! in place, any other job ends as interrupted and its work starts afresh
//! with what it carried. Every step can be run again after a crash.

use crate::ait::Ait;
use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::failcause::Cause;
use crate::jobs::end::{End, end_on};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::Path;

/// Lifts the holds that are over, then puts back every job but a build
/// that the engine refused (state `refused`), whatever its kind: its claim
/// is given up, its scratch folder or half-made merge removed, and it ends
/// as interrupted, so the next tick that may starts it afresh. Run before
/// the claim sweeps and the collectors.
pub fn sweep(ait: &Ait, repo: &Repo) -> Result<Vec<Value>> {
    super::settle(repo)?;
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, kind, COALESCE(issue, ''), COALESCE(session, ''), data FROM jobs
             WHERE project = ?1 AND state = 'refused' ORDER BY id",
        )
        .db()?;
    type Row = (i64, String, String, String, String);
    let jobs: Vec<Row> = st
        .query_map(params![repo.project], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut rows = Vec::new();
    for (job, kind, issue, session, data) in jobs {
        let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        match put_back(ait, repo, &c, (job, &kind, &issue, &session), &d) {
            Ok(row) => rows.push(row),
            // Tried again next tick, never parked: the issue did nothing.
            Err(e) => {
                let e = AiqError {
                    retryable: true,
                    ..e
                };
                rows.push(crate::isolate::failed(ait, repo, &kind, job, &issue, &e)?);
            }
        }
    }
    Ok(rows)
}

fn put_back(
    ait: &Ait,
    repo: &Repo,
    c: &Connection,
    (job, kind, issue, session): (i64, &str, &str, &str),
    d: &Value,
) -> Result<Value> {
    let dir = Path::new(d["dir"].as_str().unwrap_or(""));
    if d["prepare"]["scratch"] == true {
        crate::review::remove_worktree(repo, dir);
    } else if kind == "refine" {
        let merging = ["rev-parse", "-q", "--verify", "MERGE_HEAD"];
        if dir.is_dir() && crate::git::run(dir, &merging)?.ok {
            crate::git::ok(dir, &["merge", "--abort"])?;
        }
    }
    if !issue.is_empty() && !session.is_empty() {
        let claim = ait.show(issue)?["claim"].clone();
        let g = claim["generation"].to_string();
        // Only the claim this job was given, never a newer one.
        let own = d["env"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| e[0] == "AIQ_GEN")
            .is_none_or(|e| e[1] == g.as_str());
        if claim["status"] == "live" && claim["session"] == session && own {
            ait.as_session(session)
                .call(&["release", issue, "--gen", &g])?;
        }
    }
    // A retrospective's clock started with the job: wound back to before it.
    if kind == "retro"
        && let Some(since) = d["since"].as_i64()
    {
        // Unless another one has moved it on since.
        c.execute(
            "UPDATE kv SET value = ?1 WHERE project = ?2 AND key = ?3
             AND CAST(value AS INTEGER) <= (SELECT started FROM jobs WHERE id = ?4)",
            params![since.to_string(), repo.project, crate::retro::LAST, job],
        )
        .db()?;
    }
    let why = "the engine refused the account, not this work";
    let cause = match d["refused_by"].as_str() {
        Some("limit") => Cause::Limit,
        _ => Cause::Account,
    };
    end_on(c, job, End::Interrupted(cause, why))?;
    let on = (!issue.is_empty()).then_some(issue);
    let by = &d["refused_by"];
    events::append(repo, on, kind, "refused", json!({"job": job, "by": by}))?;
    Ok(
        json!({"issue": on, "kind": kind, "job": job, "state": "put_back",
        "reason": format!("the engine refused the account ({}), not this work; it starts again \
            once the engine answers", by.as_str().unwrap_or(""))}),
    )
}

/// The review job of `rid` that was put back and not started again since:
/// its data, with its attempt number.
pub fn review(repo: &Repo, rid: &str) -> Result<Option<(i64, Value)>> {
    let c = db::open()?;
    let last: Option<(String, i64, String)> = c
        .query_row(
            "SELECT state, attempt, data FROM jobs WHERE project = ?1 AND kind = 'verify'
             AND issue = ?2 ORDER BY id DESC LIMIT 1",
            params![repo.project, rid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .db()?;
    Ok(last.and_then(|(state, attempt, data)| {
        let d: Value = serde_json::from_str(&data).ok()?;
        (state == "interrupted" && d["refused_by"].is_string()).then_some((attempt, d))
    }))
}

/// A build the engine refused over the account (`by`) did no wrong: paused,
/// not charged a stop, and resumed in its session once the hold lets it, or
/// after a usage limit whose reset the engine named, a minute after that.
pub fn pause(repo: &Repo, job: i64, issue: &str, by: &str, data: &Value) -> Result<Value> {
    let limit = by == "limit";
    let minute = i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000);
    let reset = crate::holds::rejected_until(&data["digest"]["plan_usage"])
        .map(|(t, _)| t + minute)
        .filter(|t| limit && *t > now_i64());
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET state = 'paused', data = json_set(data, '$.resume_after', ?1, '$.paused_for', ?2) WHERE id = ?3",
        params![
            reset.unwrap_or_else(now_i64),
            if limit { "limit" } else { "account" },
            job
        ],
    )
    .db()?;
    let reason = match (reset, limit) {
        (Some(t), _) => format!(
            "the engine's usage limit stopped it; it resumes after {}",
            crate::holds::clock(t)
        ),
        (None, true) => {
            "the engine's usage limit stopped it; it resumes once the engine answers".to_string()
        }
        _ => format!("the engine refused the account ({by}); it resumes once the engine answers"),
    };
    events::append(
        repo,
        Some(issue),
        "build",
        "paused",
        json!({"job": job, "reason": reason}),
    )?;
    Ok(json!({"issue": issue, "job": job, "state": "paused", "reason": reason}))
}

/// A paused build `job` whose resume failed is paused again, so its session
/// is not lost, unless the resume got as far as a job of its own.
pub fn paused_again(job: i64) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET state = 'paused' WHERE id = ?1 AND NOT EXISTS (
             SELECT 1 FROM jobs n WHERE n.project = jobs.project AND n.issue = jobs.issue
             AND n.kind = 'build' AND n.id > jobs.id
             AND n.state IN ('starting', 'running', 'exited', 'paused'))",
        params![job],
    )
    .db()?;
    Ok(())
}
