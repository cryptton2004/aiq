//! Build dispatch (design §3, §6, §14.5, slice S5): a ready issue is being
//! built within a tick.
//!
//! Each tick, after integration:
//!
//! 1. **Collect.** A build job whose worker has exited is read: commits on
//!    the task branch and every criterion proven mean aiq submits it (the
//!    `submitted <sha>` note, `in_review`, a review child). The worker never
//!    submits. A worker that gave the issue back (a question) is left alone.
//!    Anything else (no commits, unproven criteria, a time limit, no
//!    progress, a worker that died) resumes the same session once with the
//!    reason in the brief; a second stop blocks the issue and wakes the owner.
//! 2. **Start.** While fewer than `workers` jobs run (one build per lane
//!    when `lanes` is set): reviews first, then the owner's delegations (in
//!    the order given), then, while fewer than `needs_you_max` items wait on
//!    the owner, the next ready issue (`ait next`, per lane prefix, in
//!    order) is claimed under its own session `<prefix>build-<ID>`, given a
//!    task worktree on `task/<ID>`, and handed to `aiq worker <job>`
//!    detached. Slots still free then plan from `ait next --frame`.
//!
//! `workers` is the one number for parallelism: aiq claims an issue only
//! when it starts a job on it. ait's WIP limit is a ceiling aiq reports: a
//! claim it refuses (`WIP_LIMIT`) leaves the issue waiting for the next
//! free claim, and the dashboard warns while `workers` is above it.
//!
//! Dispatch is off until an `engine.<name>` is configured.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::launch::{Resume, launch};
use crate::points::gaps;
use crate::worker;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;

/// A build job not yet collected.
struct Open {
    id: i64,
    issue: String,
    state: String,
    pid: Option<u32>,
    token: String,
    program: String,
    session: String,
    attempt: i64,
    code: Option<i32>,
    started: i64,
    data: Value,
}

pub fn enabled(cfg: &Config) -> bool {
    cfg.values.keys().any(|k| k.starts_with("engine."))
}

pub fn pass(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    if !enabled(cfg) {
        return Ok(Vec::new());
    }
    let ait = Ait::new(repo, cfg)?;
    crate::canary::recheck_boot(repo, cfg)?;
    let mut rows = Vec::new();
    let mut running: Vec<(String, i64)> = Vec::new();
    let mut paused: Vec<String> = Vec::new();
    for j in open(repo)? {
        let id = j.issue.clone();
        match collect(&ait, repo, cfg, &j) {
            Ok(r) => {
                if r["state"] == "building" || r["state"] == "resumed" {
                    running.push((id, j.data["lane"].as_i64().unwrap_or(0)));
                } else if r["state"] == "paused" || r["state"] == "held" {
                    // Still its builder's; it takes no worker while it waits.
                    paused.push(id);
                }
                rows.push(r);
            }
            Err(e) => {
                // Logged and counted; a second time parks the issue.
                rows.push(crate::isolate::failed(&ait, repo, "build", j.id, &id, &e)?);
                // Its job is not collected yet: no second build starts on it.
                paused.push(id);
            }
        }
    }
    // Reviews, evidence, frames, refines, retros and triage: one job's
    // error never stops the tick (crate::isolate).
    let (collected, verifying) = crate::isolate::collect_all(&ait, repo, cfg)?;
    rows.extend(collected);
    // Starting new work is a step of its own: an error it does not catch
    // per issue is logged and the tick still ends well (crate::isolate).
    rows.extend(crate::isolate::step(repo, "start", || {
        crate::slots::start(&ait, repo, cfg, &running, &paused, verifying)
    })?);
    Ok(rows)
}

fn open(repo: &Repo) -> Result<Vec<Open>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, session, attempt, code, started, data
             FROM jobs WHERE project = ?1 AND kind = 'build'
             AND state IN ('starting', 'running', 'exited', 'paused') ORDER BY id",
        )
        .db()?;
    let rows = st
        .query_map(params![repo.project], |r| {
            let data: String = r.get(10)?;
            Ok(Open {
                id: r.get(0)?,
                issue: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                state: r.get(2)?,
                pid: r.get(3)?,
                token: r.get(4)?,
                program: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                session: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                attempt: r.get(7)?,
                code: r.get(8)?,
                started: r.get(9)?,
                data: serde_json::from_str(&data).unwrap_or(Value::Null),
            })
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows)
}

pub(crate) fn set_state(job: i64, state: &str) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET state = ?1, ended = COALESCE(ended, ?2) WHERE id = ?3",
        params![state, now_i64(), job],
    )
    .db()?;
    Ok(())
}

fn collect(ait: &Ait, repo: &Repo, cfg: &Config, j: &Open) -> Result<Value> {
    let id = j.issue.as_str();
    let lane = j.data["lane"].as_i64().unwrap_or(0);
    let stops = j.data["stops"].as_i64().unwrap_or(0);
    let resume = |why: &str, stops: i64| Resume {
        engine_session: j.data["engine_session"].as_str().unwrap_or("").to_string(),
        attempt: j.attempt + 1,
        stops,
        from: Some(j.id),
        why: why.to_string(),
        minutes: None,
    };
    if j.state == "paused" {
        let due = j.data["resume_after"].as_i64().unwrap_or(0);
        let limit = j.data["paused_for"] == "limit";
        let hold = if limit {
            crate::holds::launch_hold(repo, cfg, 0)?
        } else {
            None
        };
        if now_i64() < due || hold.is_some() {
            let reason = match hold {
                Some(h) => h,
                None if limit => {
                    "it stopped on the engine's usage limit; it resumes after the reset".to_string()
                }
                None if j.data["paused_for"] == "aiq_error" => format!(
                    "aiq could not start the engine; it tries a fresh session at {}",
                    crate::holds::clock(due)
                ),
                None => "over its token budget; it resumes later".to_string(),
            };
            return Ok(json!({"issue": id, "job": j.id, "state": "paused", "reason": reason}));
        }
        if j.data["paused_for"] == "aiq_error" {
            return crate::aiq_errors::fresh(ait, repo, cfg, &failed(j, stops));
        }
        set_state(j.id, "interrupted")?;
        let why = if limit {
            "the engine's usage limit stopped it, not this work; it has reset, so carry on where you were"
        } else {
            "it was paused at its token budget; continue within the budget"
        };
        let mut r = launch(ait, repo, cfg, id, lane, Some(&resume(why, stops)))?;
        r["state"] = json!("resumed");
        r["reason"] = json!(why);
        return Ok(r);
    }
    let why = if j.state == "exited" {
        None
    } else {
        let seen = crate::alive::look(j.id, j.pid, &j.token, &j.program, j.started, &j.data)?;
        if seen != crate::faults::Seen::Gone {
            let minutes = (now_i64() - j.started) / 60_000;
            return Ok(json!({"issue": id, "job": j.id, "state": "building",
                "attempt": j.attempt, "minutes": minutes, "engine": j.data["engine"], "model": j.data["model"]}));
        }
        Some(GONE.to_string())
    };
    if j.state == "exited" {
        crate::canary::boot_cost(repo, cfg, j.id, &j.issue, &j.data)?;
    }
    let me = ait.as_session(&j.session);
    if let Some(w) = j.data["why"]
        .as_str()
        .and_then(|w| w.strip_prefix(worker::OWNER_STOP))
    {
        // The owner pressed Stop: not resumed, it waits for them.
        set_state(j.id, "interrupted")?;
        crate::failcause::record(j.id, "stopped by the owner", &j.data)?;
        let reason = format!("stopped by the owner ({w}) wake: owner");
        let show = ait.show(id)?;
        if show["claim"]["session"] == j.session.as_str() && show["claim"]["status"] == "live" {
            me.state(id, "blocked", &reason)?;
        }
        events::append(
            repo,
            Some(id),
            "build",
            "stopped",
            json!({"job": j.id, "reason": w}),
        )?;
        return Ok(json!({"issue": id, "job": j.id, "state": "blocked", "reason": reason}));
    }
    let show = ait.show(id)?;
    // The worker stopped to wait on another issue (`wait: <ID>`): settled
    // by aiq when that issue is done, never by the owner.
    if let Some((on, _)) = crate::waits::open_wait(&show)
        && let Some(r) = crate::waits::park(ait, &me, repo, cfg, id, j.id, &on)?
    {
        set_state(j.id, "ok")?;
        return Ok(r);
    }
    let held = show["claim"]["session"] == j.session.as_str() && show["claim"]["status"] == "live";
    if why.is_none() && !held {
        // The worker gave the issue back (a question), or someone else took it.
        set_state(j.id, "ok")?;
        events::append(repo, Some(id), "build", "released", json!({"job": j.id}))?;
        let branch = format!("refs/heads/{}", crate::reconcile::task_branch(cfg, id));
        let tip = crate::git::commit(&repo.root, &branch)?;
        let from = j.data["start_tip"].as_str().unwrap_or("");
        let clean = j.code == Some(0);
        let back = crate::deps::gave_back(
            ait,
            repo,
            id,
            j.id,
            j.started,
            from,
            tip.as_deref(),
            clean,
            &show,
        );
        if let Some(r) = back? {
            return Ok(r);
        }
        return Ok(json!({"issue": id, "job": j.id, "state": "released",
            "reason": "the worker gave the issue back"}));
    }
    let why = match why {
        Some(w) => w,
        None => match submittable(repo, cfg, j, &show)? {
            Ok(sha) => return submit(ait, &me, repo, cfg, j, &show, &sha),
            // A check issue main already keeps needs no commit.
            Err(w) if held && j.code == Some(0) && gaps::unbuilt(repo, cfg, &show, &j.data)? => {
                match gaps::finish(&me, repo, cfg, j.id, &show)? {
                    Ok(row) => {
                        set_state(j.id, "ok")?;
                        return Ok(row);
                    }
                    Err(proof) => format!("{w}; {proof}"),
                }
            }
            Err(w) => w,
        },
    };
    // Why it failed, kept on the job (crate::failcause).
    crate::failcause::record(j.id, &why, &j.data)?;
    if !held {
        set_state(j.id, "interrupted")?;
        return Ok(json!({"issue": id, "job": j.id, "state": "released", "reason": why}));
    }
    if j.state != "exited" {
        // The worker vanished (a crash, a reboot, an update): not the work.
        return lost(ait, &me, repo, cfg, j, &resume(&why, stops));
    }
    if let Some(b) = why.strip_prefix("budget: ") {
        // Over its token budget: paused, not charged; resumed later (§11).
        // aiq leaves the handoff, bound to the commits it was written at.
        crate::launch::budget_handoff(
            &me,
            repo,
            cfg,
            id,
            j.data["dir"].as_str().unwrap_or("."),
            b,
        )?;
        let wait = cfg.num("budget_pause_minutes")? * worker::minute_ms();
        let c = db::open()?;
        c.execute(
            "UPDATE jobs SET state = 'paused', data = json_set(data, '$.resume_after', ?1) WHERE id = ?2",
            params![now_i64() + i64::try_from(wait).unwrap_or(i64::MAX / 2), j.id],
        )
        .db()?;
        events::append(
            repo,
            Some(id),
            "build",
            "paused",
            json!({"job": j.id, "reason": b}),
        )?;
        return Ok(json!({"issue": id, "job": j.id, "state": "paused", "reason": b}));
    }
    if j.state == "exited" && crate::holds::limit_hit(j.code.map(i64::from), &j.data) {
        return limit_pause(repo, j);
    }
    if j.state == "exited"
        && let Some(e) = j.data["aiq_error"].as_str()
    {
        // aiq's own error, not the work's: no stop charged, never blocked.
        return crate::aiq_errors::after(ait, repo, cfg, &failed(j, stops), e);
    }
    if why.starts_with("no progress:")
        && let Some(said) = crate::repairs::clarify(repo, id, &show, &why)?
    {
        // Once per refusal, uncharged: the builder changes what the refusal
        // named or says why the fix is elsewhere.
        set_state(j.id, "failed")?;
        events::append(
            repo,
            Some(id),
            "build",
            "resumed",
            json!({"job": j.id, "reason": why}),
        )?;
        let mut r = launch(ait, repo, cfg, id, lane, Some(&resume(&said, stops)))?;
        r["state"] = json!("resumed");
        r["reason"] = json!(said);
        return Ok(r);
    }
    // Counted, not carried: a rework or triage's retry does not start it
    // again (see crate::stops).
    let (charged, triaged) = crate::stops::before(repo, id)?;
    let prior = stops.max(charged);
    if triaged {
        set_state(j.id, "failed")?;
        let reason = crate::stops::after_triage(&why);
        me.state(id, "blocked", &reason)?;
        events::append(
            repo,
            Some(id),
            "build",
            "blocked",
            json!({"job": j.id, "reason": why, "charged": true}),
        )?;
        return Ok(json!({"issue": id, "job": j.id, "state": "blocked", "reason": why}));
    }
    // A time-limit stop: one short continuation if it committed.
    let next = resume(&why, prior + 1);
    if let Some(r) = crate::overtime::after(ait, &me, repo, cfg, id, j.id, &j.data, &why, next)? {
        return Ok(r);
    }
    if prior >= 1
        && let Some(said) = crate::advice::retry(repo, cfg, id, &why)?
    {
        set_state(j.id, "failed")?;
        events::append(
            repo,
            Some(id),
            "build",
            "advised",
            json!({"job": j.id, "reason": why, "charged": true}),
        )?;
        let fresh = Resume {
            engine_session: String::new(),
            ..resume(&said, stops)
        };
        let mut r = launch(ait, repo, cfg, id, lane, Some(&fresh))?;
        r["state"] = json!("resumed");
        r["reason"] = json!(said);
        return Ok(r);
    }
    if prior >= 1 {
        set_state(j.id, "failed")?;
        let reason = format!("build stopped twice: {why} wake: owner");
        me.state(id, "blocked", &reason)?;
        events::append(
            repo,
            Some(id),
            "build",
            "blocked",
            json!({"job": j.id, "reason": why, "charged": true}),
        )?;
        return Ok(json!({"issue": id, "job": j.id, "state": "blocked", "reason": why}));
    }
    set_state(
        j.id,
        if j.state == "exited" {
            "failed"
        } else {
            "interrupted"
        },
    )?;
    events::append(
        repo,
        Some(id),
        "build",
        "resumed",
        json!({"job": j.id, "reason": why, "charged": true}),
    )?;
    let mut r = launch(ait, repo, cfg, id, lane, Some(&resume(&why, prior + 1)))?;
    r["state"] = json!("resumed");
    r["reason"] = json!(why);
    Ok(r)
}

/// Why a build whose worker vanished stopped.
const GONE: &str = "the worker process is gone (a crash, a reboot or an aiq update)";

/// A build whose worker vanished: marked as aiq's fault, uncharged, and
/// restarted with the same stops, until `fault_retries` such faults park
/// the issue ([`crate::faults`]).
fn lost(ait: &Ait, me: &Ait, repo: &Repo, cfg: &Config, j: &Open, r: &Resume) -> Result<Value> {
    let id = j.issue.as_str();
    crate::faults::mark(j.id, "interrupted", GONE)?;
    let gone = crate::faults::gone_why(j.id, GONE);
    events::append(
        repo,
        Some(id),
        "build",
        "aiq-error",
        json!({"job": j.id, "reason": gone}),
    )?;
    let n = crate::faults::count(repo, "build", id)?;
    if n > cfg.num("fault_retries")? as i64 {
        let reason = crate::faults::parked_reason("build", n, &gone);
        me.state(id, "blocked", &reason)?;
        return Ok(json!({"issue": id, "job": j.id, "state": "parked", "reason": reason}));
    }
    let lane = j.data["lane"].as_i64().unwrap_or(0);
    let mut row = launch(ait, repo, cfg, id, lane, Some(r))?;
    row["state"] = json!("resumed");
    row["reason"] = json!(format!("{GONE}; not charged to the work"));
    Ok(row)
}

fn failed(j: &Open, stops: i64) -> crate::aiq_errors::Failed<'_> {
    crate::aiq_errors::Failed {
        job: j.id,
        issue: &j.issue,
        attempt: j.attempt,
        stops,
        lane: j.data["lane"].as_i64().unwrap_or(0),
        data: &j.data,
    }
}

/// A job that died on the engine's usage limit did no work: it is paused,
/// not charged a stop, and resumed in its session once the limit resets
/// (or in 30 minutes when the engine named no reset).
fn limit_pause(repo: &Repo, j: &Open) -> Result<Value> {
    let minute = i64::try_from(worker::minute_ms()).unwrap_or(60_000);
    let until = crate::holds::rejected_until(&j.data["digest"]["plan_usage"])
        .map(|(t, _)| t + minute)
        .filter(|t| *t > now_i64())
        .unwrap_or_else(|| now_i64() + 30 * minute);
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET state = 'paused', data = json_set(data, '$.resume_after', ?1, '$.paused_for', 'limit') WHERE id = ?2",
        params![until, j.id],
    )
    .db()?;
    let reason = format!(
        "the engine's usage limit stopped it; it resumes after {}",
        crate::holds::clock(until)
    );
    events::append(
        repo,
        Some(&j.issue),
        "build",
        "paused",
        json!({"job": j.id, "reason": reason}),
    )?;
    Ok(json!({"issue": j.issue, "job": j.id, "state": "paused", "reason": reason}))
}

/// The submitted commit, or why the work cannot be submitted.
fn submittable(
    repo: &Repo,
    cfg: &Config,
    j: &Open,
    show: &Value,
) -> Result<std::result::Result<String, String>> {
    let id = j.issue.as_str();
    let code = j.data["why"].as_str().unwrap_or("").to_string();
    if j.code != Some(0) || code.starts_with(worker::SUBAGENT_CUT) {
        return Ok(Err(code));
    }
    if let Some(why) = crate::recheck::reproduced(&j.data) {
        return Ok(Err(why));
    }
    let dir = PathBuf::from(j.data["dir"].as_str().unwrap_or("."));
    let green = crate::recheck::green(&j.data);
    crate::launch::submit_checks(repo, cfg, id, show, &dir, green)
}

/// The service submits (design §3): the note, `in_review`, a review child.
/// Each step is done once: a tick that failed half-way (ait refused the
/// review child) does not write the note again (WEB-105-25 got the same
/// `submitted <sha>` note once a minute for 10 minutes). While ait's review
/// lane is full the build is held (`crate::backpressure`).
fn submit(
    ait: &Ait,
    me: &Ait,
    repo: &Repo,
    cfg: &Config,
    j: &Open,
    show: &Value,
    sha: &str,
) -> Result<Value> {
    let id = j.issue.as_str();
    let moved = show["issue"]["state"] == "in_review";
    if !moved && let Some(why) = crate::backpressure::review_lane_full(ait, cfg)? {
        return crate::backpressure::hold(repo, j.id, id, sha, &j.data, &why);
    }
    // Once per sha under this claim: integration reads the note of the
    // current claim, so a rework that submits the same sha again (nothing
    // changed after the owner's answer) still needs its own.
    let note = format!("submitted {sha}");
    let generation = show["claim"]["generation"].as_i64();
    let noted = show["notes"].as_array().into_iter().flatten().any(|n| {
        n["body"].as_str() == Some(note.as_str())
            && generation.is_some()
            && n["generation"].as_i64() == generation
    });
    if !noted {
        me.note(id, &note)?;
    }
    if !moved {
        match me.state(id, "in_review", "submitted by aiq after a build") {
            Err(e) if crate::ait::is_wip_limit(&e) => {
                return crate::backpressure::hold(repo, j.id, id, sha, &j.data, &e.message);
            }
            r => r?,
        };
    }
    let open = if moved {
        ait.reviews(id)?
            .into_iter()
            .find(|r| !matches!(r["state"].as_str(), Some("done" | "dropped")))
    } else {
        None
    };
    let (rev, low) = match open {
        Some(r) => (json!({"issue": r}), risk_low(show)),
        None => crate::launch::add_review(ait, cfg, id, show)?,
    };
    set_state(j.id, "ok")?;
    events::append(
        repo,
        Some(id),
        "build",
        "submitted",
        json!({"job": j.id, "sha": sha, "review": rev["issue"]["id"],
            "recheck": j.data["recheck_result"]["outcome"]}),
    )?;
    Ok(
        json!({"issue": id, "job": j.id, "state": "submitted", "sha": sha,
        "review": rev["issue"]["id"], "risk_low": low}),
    )
}

/// Owner-facing items that stop new builds at `needs_you_max` (§14.5).
/// The start-up cost alarm is shown but not counted: it is a cost warning,
/// not a decision, and only a new build can clear it (on 2026-12-02 it
/// and four waits held both slots idle for 2.5 hours).
pub fn needs_you(ait: &Ait, repo: &Repo) -> Result<usize> {
    let blocked = ait
        .list("blocked")?
        .iter()
        .filter(|i| {
            i["reason"]
                .as_str()
                .is_some_and(|r| r.trim_end().ends_with("wake: owner"))
        })
        .count();
    let alarms = crate::canary::standing(repo)?
        .iter()
        .filter(|(kind, _)| *kind != "boot")
        .count();
    Ok(blocked + alarms)
}

pub fn risk_low(show: &Value) -> bool {
    show["issue"]["labels"]
        .as_array()
        .is_some_and(|l| l.iter().any(|x| x == "risk-low"))
}
