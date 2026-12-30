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
//!   "Try again". Only the job's own work is parked: an issue that is done
//!   or dropped, or claimed by another session, is left as it is and only
//!   the job ends. The park counts once ait shows it; otherwise the job
//!   stays open and it is tried again on the next tick.
//!
//! Each collect step catches errors per job and ends a job only once its
//! outcome is written. [`collect_all`] and [`step`] catch what is left at
//! the level of a step (its setup), so one step never stops the others.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use rusqlite::params;
use serde_json::{Value, json};

/// Errors on one job before it is ended and its issue parked.
pub const REPEATS: i64 = 2;

/// Every collect step after the builds', each isolated: rows, and how many
/// of their jobs still run.
pub fn collect_all(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    type Step = fn(&Ait, &Repo, &Config) -> Result<(Vec<Value>, usize)>;
    let steps: [(&str, Step); 8] = [
        ("review-drop", |a, r, c| {
            Ok((crate::submission::sweep(a, r, c)?, 0))
        }),
        ("verify", crate::review::collect),
        ("ideas", |a, r, c| {
            Ok((crate::guard::cap_ideas(a, r, c)?, 0))
        }),
        ("evidence", crate::evidence_collect::collect),
        ("frame", crate::frame::collect),
        ("refine", crate::refine::collect),
        ("retro", crate::retro::collect),
        ("triage", crate::triage::collect),
    ];
    let mut rows = Vec::new();
    let mut running = 0;
    for (kind, run) in steps {
        match crate::steps::time(kind, || run(ait, repo, cfg)) {
            Ok((r, n)) => {
                rows.extend(r);
                running += n;
            }
            Err(e) => {
                rows.push(logged(repo, kind, &e)?);
                // What the step did not get to count still runs.
                running += still_running(repo, kind)?;
            }
        }
    }
    Ok((rows, running))
}

/// The scheduling sweeps (claims given up, worktrees removed) and the
/// recount of older jobs' tokens, a few per tick: each one a [`step`].
pub fn sweeps(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    type Sweep = fn(&Ait, &Repo, &Config) -> Result<Vec<Value>>;
    let all: [(&str, Sweep); 9] = [
        // First: an unfit job's claim is still its own here.
        ("unfit", |a, r, _| crate::context::sweep(a, r)),
        ("account", |a, r, _| crate::account::back::sweep(a, r)),
        ("claims", crate::claims::sweep),
        ("orphan-claims", crate::claims::sweep_orphans),
        ("stale-claims", crate::claims::sweep_stale),
        ("leftovers", crate::leftovers::sweep),
        ("bases", crate::own::sweep),
        ("gaps", crate::points::gaps::sweep),
        ("recount", |_, r, _| {
            crate::recount::pass(&r.project).map(|()| Vec::new())
        }),
    ];
    let mut rows = Vec::new();
    for (name, run) in all {
        rows.extend(step(repo, name, || run(ait, repo, cfg))?);
    }
    Ok(rows)
}

/// How often a project with no workers is swept: its claims and folders
/// change only when someone works on it by hand.
const IDLE_SWEEP_MS: i64 = 30 * 60 * 1000;

/// Whether this pass sweeps the project: always while it has workers
/// (`workers` above 0) or any job of aiq's is open, else once every
/// [`IDLE_SWEEP_MS`]. A project with no workers swept on every tick ran
/// all of aiq's ait timeouts at memory peaks and held the other project's
/// dispatch (2026-12-14).
pub fn sweep_due(repo: &Repo, cfg: &Config) -> Result<bool> {
    if cfg.num("workers")? > 0 {
        return Ok(true);
    }
    let c = db::open()?;
    let open: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1
             AND state IN ('starting', 'running', 'exited', 'paused', 'unfit', 'refused')",
            params![repo.project],
            |r| r.get(0),
        )
        .db()?;
    let now = events::now_i64();
    let last = db::kv_get(&c, &repo.project, "swept_at")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    Ok(open > 0 || now - last >= IDLE_SWEEP_MS)
}

/// After an idle project's sweep: the next one is due in
/// [`IDLE_SWEEP_MS`], or in [`RETRY_SWEEP_MS`] when a step failed (`rows`
/// holds an error row), so a failed tracker call is retried soon.
pub fn swept(repo: &Repo, rows: &[Value]) -> Result<()> {
    let failed = rows.iter().any(|r| r["state"] == "error");
    let now = events::now_i64();
    let at = if failed {
        now - IDLE_SWEEP_MS + RETRY_SWEEP_MS
    } else {
        now
    };
    let c = db::open()?;
    db::kv_set(&c, &repo.project, "swept_at", &at.to_string())
}

/// How soon an idle project's failed sweep is tried again.
const RETRY_SWEEP_MS: i64 = 5 * 60 * 1000;

/// Runs one step of a tick (a sweep, a start): its rows, or on an error
/// that error's row, logged, so the tick goes on.
pub fn step(
    repo: &Repo,
    name: &str,
    run: impl FnOnce() -> Result<Vec<Value>>,
) -> Result<Vec<Value>> {
    match crate::steps::time(name, run) {
        Ok(rows) => Ok(rows),
        Err(e) => Ok(vec![logged(repo, name, &e)?]),
    }
}

/// Runs one candidate of a multi-item step (one issue's start, one claim):
/// its row, or on an error that error's row on `issue`, logged, so the
/// step goes on with the next candidate.
pub fn one(
    repo: &Repo,
    name: &str,
    issue: &str,
    run: impl FnOnce() -> Result<Option<Value>>,
) -> Result<Option<Value>> {
    match run() {
        Ok(row) => Ok(row),
        Err(e) => on_issue(repo, name, issue, &e).map(Some),
    }
}

/// `e`, met in step `name` on `issue`, as an event and a row.
pub fn on_issue(repo: &Repo, name: &str, issue: &str, e: &AiqError) -> Result<Value> {
    events::append(repo, Some(issue), "error", "error", detail(name, None, e))?;
    Ok(json!({"issue": issue, "kind": name, "state": "error", "reason": e.message}))
}

/// Jobs of `kind` started at or after `since` (ms): what a step that
/// failed part-way had started.
pub fn started_since(repo: &Repo, kind: &str, since: i64) -> Result<usize> {
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = ?2 AND started >= ?3",
            params![repo.project, kind, since],
            |r| r.get(0),
        )
        .db()?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// A tick's integration half that failed, as its output with one error
/// row, so scheduling still runs. A handed-over host stops the tick.
pub fn integration_error(repo: &Repo, e: &AiqError) -> Result<Value> {
    if e.code == "NOTHING_TO_DO" {
        return Err(AiqError::new(e.code, e.message.clone()));
    }
    let row = logged(repo, "integration", e)?;
    Ok(json!({"main": Value::Null, "results": [], "issues": [row]}))
}

/// An error outside any one job, as an event and a row.
fn logged(repo: &Repo, name: &str, e: &AiqError) -> Result<Value> {
    events::append(repo, None, "error", "error", detail(name, None, e))?;
    Ok(json!({"kind": name, "state": "error", "reason": e.message}))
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
    // Once part of a job's outcome is written, reading it again would
    // replay that part against a changed issue: it is parked at once.
    let partial = wrote_part(job);
    if !partial && (e.retryable || bump(job)? < REPEATS) {
        return Ok(row);
    }
    let why = if partial {
        format!("it failed after writing part of its outcome: {}", e.message)
    } else {
        format!("collecting it failed {REPEATS} times: {}", e.message)
    };
    let reason = format!(
        "{}aiq could not finish its {kind} job {job} ({}); not charged to the work. \
         NEXT: fix what aiq reports, then Try again on Waits on me",
        crate::faults::PARKED,
        e.message
    );
    let (to, why) = match park(ait, job, on, &reason) {
        Park::Done => ("parked", why),
        Park::Left(other) => (
            "ended",
            format!("{why}; the issue was left as it is: {other}"),
        ),
        Park::Refused(r) => {
            // Not parked: the job stays open and is tried again next tick.
            events::append(
                repo,
                on,
                kind,
                "park-failed",
                json!({"job": job, "reason": r}),
            )?;
            return Ok(row);
        }
    };
    crate::faults::mark(job, "failed", &why)?;
    events::append(
        repo,
        on,
        kind,
        to,
        json!({"job": job, "reason": why, "blocked": to == "parked"}),
    )?;
    let said = if to == "parked" { reason } else { why };
    Ok(json!({"issue": issue, "kind": kind, "job": job, "state": to, "reason": said}))
}

/// Parks the issue of `job`, whose brief did not fit its engine (`why`):
/// not charged to the work, never tried again by itself. A park ait
/// refuses leaves the job as it is, for the next tick.
pub fn park_unfit(
    ait: &Ait,
    repo: &Repo,
    kind: &str,
    job: i64,
    issue: &str,
    why: &str,
) -> Result<Value> {
    let on = (!issue.is_empty()).then_some(issue);
    let reason = format!(
        "{}its {kind} job {job} was not run: {why}; not charged to the work. NEXT: raise \
         context_tokens for its model or make its brief smaller, then Try again on Waits on me",
        crate::faults::PARKED
    );
    let to = match park(ait, job, on, &reason) {
        Park::Done => "parked",
        Park::Left(_) => "ended",
        Park::Refused(r) => {
            events::append(
                repo,
                on,
                kind,
                "park-failed",
                json!({"job": job, "reason": r}),
            )?;
            return Ok(
                json!({"issue": issue, "kind": kind, "job": job, "state": "unfit",
                "reason": why}),
            );
        }
    };
    crate::faults::mark(job, "failed", why)?;
    events::append(
        repo,
        on,
        kind,
        to,
        json!({"job": job, "reason": why, "blocked": to == "parked", "unfit": true}),
    )?;
    let said = if to == "parked" {
        reason
    } else {
        why.to_string()
    };
    Ok(json!({"issue": issue, "kind": kind, "job": job, "state": to, "reason": said}))
}

/// What a park came to.
enum Park {
    /// ait shows the issue blocked with the reason.
    Done,
    /// The issue is not the job's to park (done, dropped, another session's).
    Left(String),
    /// ait refused, or does not show it.
    Refused(String),
}

/// Blocks `issue` with `reason` when it is still `job`'s work, and reads it
/// back.
fn park(ait: &Ait, job: i64, issue: Option<&str>, reason: &str) -> Park {
    let Some(id) = issue else {
        return Park::Left("the job has no issue".into());
    };
    let show = match ait.fresh(&["show", id]) {
        Ok(s) => s,
        Err(e) => return Park::Refused(e.message),
    };
    let state = show["issue"]["state"].as_str().unwrap_or("");
    if matches!(state, "done" | "dropped") {
        return Park::Left(format!("it is {state}"));
    }
    let claim = &show["claim"];
    let holder = claim["session"].as_str().unwrap_or("");
    if claim["status"] == "live" && !holder.is_empty() && Some(holder) != session(job).as_deref() {
        return Park::Left(format!("{holder} holds it"));
    }
    // A live claim (the job's own) guards the write by its generation: a
    // claim taken over between the read and the write refuses it. ait
    // takes a generation only while a claim is live.
    let generation = (claim["status"] == "live")
        .then(|| claim["generation"].as_i64().map(|g| g.to_string()))
        .flatten();
    let mut args = vec!["state", id, "blocked", "--reason", reason, "--force"];
    if let Some(g) = generation.as_deref() {
        args.extend(["--gen", g]);
    }
    if let Err(e) = ait.call(&args) {
        return Park::Refused(e.message);
    }
    match ait.fresh(&["show", id]) {
        Ok(s) if s["issue"]["state"] == "blocked" && s["issue"]["reason"] == reason => Park::Done,
        Ok(s) => Park::Refused(format!(
            "ait shows it {} after the block",
            s["issue"]["state"].as_str().unwrap_or("?")
        )),
        Err(e) => Park::Refused(e.message),
    }
}

/// The session `job` ran as.
fn session(job: i64) -> Option<String> {
    let c = db::open().ok()?;
    c.query_row(
        "SELECT session FROM jobs WHERE id = ?1",
        params![job],
        |r| r.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
}

/// Marks `job` as about to write its outcome: from here an error parks
/// its issue at once instead of reading the job again.
pub fn writing(job: i64) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.writing', 1) WHERE id = ?1",
        params![job],
    )
    .db()?;
    Ok(())
}

fn wrote_part(job: i64) -> bool {
    db::open()
        .and_then(|c| {
            c.query_row(
                "SELECT COALESCE(json_extract(data, '$.writing'), 0) FROM jobs WHERE id = ?1",
                params![job],
                |r| r.get::<_, i64>(0),
            )
            .db()
        })
        .is_ok_and(|w| w == 1)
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
