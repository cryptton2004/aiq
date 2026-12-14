//! One job's error stays that job's: the tick carries on.
//!
//! Each tick collects the jobs that finished (builds, reviews, evidence,
//! frames, refines, retrospectives, triage) and then starts new ones. An
//! error while one job was collected used to end the whole tick before
//! anything new started, and the next tick met the same error again: one
//! issue stopped the factory (a frame loop on 2026-12-08, an evidence line
//! over ait's limit on 2026-12-14). Now:
//!
//! - **Isolated.** The error is written to the log as an `error` event on
//!   that issue, and the tick goes on: the other jobs are collected and new
//!   ones start.
//! - **Counted.** Each such error is counted on its job. One that ait or
//!   the machine says may pass (a timeout) is only logged.
//! - **Parked after two.** The second error that is not retryable on the
//!   same job ends it (an aiq fault, never charged to the work) and blocks
//!   its issue with an `aiq fault:` reason: it shows on Waits on me with
//!   "Try again".
//!
//! A step that collects several jobs says which one it is on with [`at`],
//! so an error it does not catch itself is still put on that job.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use rusqlite::params;
use serde_json::{Value, json};
use std::cell::RefCell;

/// Errors on one job before it is ended and its issue parked.
pub const REPEATS: i64 = 2;

thread_local! {
    static AT: RefCell<Option<(i64, String)>> = const { RefCell::new(None) };
}

/// The job (and its issue) the current step is collecting.
pub fn at(job: i64, issue: &str) {
    AT.with(|a| *a.borrow_mut() = Some((job, issue.to_string())));
}

fn take() -> Option<(i64, String)> {
    AT.with(|a| a.borrow_mut().take())
}

/// Every collect step after the builds', each isolated: rows, and how many
/// of their jobs still run.
pub fn collect_all(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    type Step = fn(&Ait, &Repo, &Config) -> Result<(Vec<Value>, usize)>;
    let steps: [(&str, Step); 7] = [
        ("verify", crate::review::collect),
        ("ideas", |a, r, c| {
            Ok((crate::guard::cap_ideas(a, r, c)?, 0))
        }),
        ("evidence", crate::evidence::collect),
        ("frame", crate::frame::collect),
        ("refine", crate::refine::collect),
        ("retro", crate::retro::collect),
        ("triage", crate::triage::collect),
    ];
    let mut rows = Vec::new();
    let mut running = 0;
    for (kind, step) in steps {
        take();
        match step(ait, repo, cfg) {
            Ok((r, n)) => {
                rows.extend(r);
                running += n;
            }
            Err(e) => {
                let row = match take() {
                    Some((job, issue)) => failed(ait, repo, kind, job, &issue, &e)?,
                    None => {
                        events::append(repo, None, "error", "error", detail(kind, None, &e))?;
                        json!({"kind": kind, "state": "error", "reason": e.message})
                    }
                };
                rows.push(row);
                // What the step did not get to count still runs.
                running += still_running(repo, kind)?;
            }
        }
    }
    Ok((rows, running))
}

fn detail(kind: &str, job: Option<i64>, e: &AiqError) -> Value {
    json!({"job": job, "step": kind, "reason": e.message, "code": e.code,
        "retryable": e.retryable})
}

/// Jobs of `kind` whose worker has not exited.
fn still_running(repo: &Repo, kind: &str) -> Result<usize> {
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = ?2
             AND state IN ('starting', 'running')",
            params![repo.project, kind],
            |r| r.get(0),
        )
        .db()?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// Records `e`, met while collecting `job` of `kind` on `issue`, and parks
/// the job's issue on the [`REPEATS`]th error that is not retryable.
/// Returns the job's row for the tick.
pub fn failed(
    ait: &Ait,
    repo: &Repo,
    kind: &str,
    job: i64,
    issue: &str,
    e: &AiqError,
) -> Result<Value> {
    let on = (!issue.is_empty()).then_some(issue);
    events::append(repo, on, "error", "error", detail(kind, Some(job), e))?;
    let row = json!({"issue": issue, "kind": kind, "job": job, "state": "error",
        "reason": e.message});
    if e.retryable || bump(job)? < REPEATS {
        return Ok(row);
    }
    let why = format!("collecting it failed {REPEATS} times: {}", e.message);
    crate::faults::mark(job, "failed", &why)?;
    let reason = format!(
        "{}aiq could not finish its {kind} job {job} ({}); not charged to the work. \
         NEXT: fix what aiq reports, then Try again on Waits on me",
        crate::faults::PARKED,
        e.message
    );
    // A park that fails leaves the job ended all the same: it never comes
    // back on the next tick.
    let parked = on.is_some_and(|id| {
        ait.call(&["state", id, "blocked", "--reason", &reason, "--force"])
            .is_ok()
    });
    events::append(
        repo,
        on,
        kind,
        "parked",
        json!({"job": job, "reason": why, "blocked": parked}),
    )?;
    Ok(
        json!({"issue": issue, "kind": kind, "job": job, "state": "parked",
        "reason": reason}),
    )
}

/// Counts one more error on `job`; returns the count.
fn bump(job: i64) -> Result<i64> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.collect_errors',
         COALESCE(json_extract(data, '$.collect_errors'), 0) + 1) WHERE id = ?1",
        params![job],
    )
    .db()?;
    c.query_row(
        "SELECT COALESCE(json_extract(data, '$.collect_errors'), 0) FROM jobs WHERE id = ?1",
        params![job],
        |r| r.get(0),
    )
    .db()
}
