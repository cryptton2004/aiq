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
//! 2. **Start.** While fewer than `workers` builds run (one per lane when
//!    `lanes` is set), and fewer than `needs_you_max` items wait on the owner,
//!    the next ready issue (`ait next`, per lane prefix, in order) is
//!    claimed under its own session `<prefix>build-<ID>`, given a task
//!    worktree on `task/<ID>`, and handed to `aiq worker <job>` detached.
//!
//! Dispatch is off until an `engine.<name>` is configured.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::launch::{Resume, launch, rework};
use crate::{jobs, worker};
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
    let mut rows = Vec::new();
    let mut running: Vec<(String, i64)> = Vec::new();
    let mut paused: Vec<String> = Vec::new();
    for j in open(repo)? {
        let id = j.issue.clone();
        match collect(&ait, repo, cfg, &j) {
            Ok(r) => {
                if r["state"] == "building" || r["state"] == "resumed" {
                    running.push((id, j.data["lane"].as_i64().unwrap_or(0)));
                } else if r["state"] == "paused" {
                    // Still its builder's; it takes no worker while it waits.
                    paused.push(id);
                }
                rows.push(r);
            }
            Err(e) => {
                // A failed collect is an event too, so the log shows it.
                events::append(
                    repo,
                    Some(&id),
                    "error",
                    "error",
                    json!({"job": j.id, "reason": e.message, "code": e.code}),
                )?;
                rows.push(json!({"issue": id, "job": j.id, "state": "error", "reason": e.message}))
            }
        }
    }
    let (verify, verifying) = crate::review::collect(&ait, repo, cfg)?;
    rows.extend(verify);
    rows.extend(crate::guard::cap_ideas(&ait, repo, cfg)?);
    let (evidence, evidencing) = crate::evidence::collect(&ait, repo)?;
    rows.extend(evidence);
    let (frames, framing) = crate::frame::collect(&ait, repo)?;
    rows.extend(frames);
    let (refines, refining) = crate::refine::collect(&ait, repo, cfg)?;
    rows.extend(refines);
    let (retros, reflecting) = crate::retro::collect(&ait, repo, cfg)?;
    rows.extend(retros);
    let verifying = verifying + evidencing + framing + refining + reflecting;
    rows.extend(start(&ait, repo, cfg, &running, &paused, verifying)?);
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

fn set_state(job: i64, state: &str) -> Result<()> {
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
    };
    if j.state == "paused" {
        let due = j.data["resume_after"].as_i64().unwrap_or(0);
        if now_i64() < due {
            return Ok(json!({"issue": id, "job": j.id, "state": "paused",
                "reason": "over its token budget; it resumes later"}));
        }
        set_state(j.id, "interrupted")?;
        let why = "it was paused at its token budget; continue within the budget";
        let mut r = launch(ait, repo, cfg, id, lane, Some(&resume(why, stops)))?;
        r["state"] = json!("resumed");
        r["reason"] = json!(why);
        return Ok(r);
    }
    let why = if j.state == "exited" {
        None
    } else if j
        .pid
        .is_some_and(|p| jobs::is_ours(p, &j.token, &j.program))
        || (j.pid.is_none() && now_i64() - j.started < 60_000)
    {
        let minutes = (now_i64() - j.started) / 60_000;
        return Ok(json!({"issue": id, "job": j.id, "state": "building",
            "attempt": j.attempt, "minutes": minutes, "engine": j.data["engine"], "model": j.data["model"]}));
    } else {
        Some("the worker process is gone (a crash or a reboot)".to_string())
    };
    if j.state == "exited" {
        boot_cost(repo, cfg, j)?;
    }
    let me = ait.as_session(&j.session);
    if let Some(w) = j.data["why"]
        .as_str()
        .and_then(|w| w.strip_prefix(worker::OWNER_STOP))
    {
        // The owner pressed Stop: not resumed, it waits for them.
        set_state(j.id, "interrupted")?;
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
    let held = show["claim"]["session"] == j.session.as_str() && show["claim"]["status"] == "live";
    if why.is_none() && !held {
        // The worker gave the issue back (a question), or someone else took it.
        set_state(j.id, "ok")?;
        events::append(repo, Some(id), "build", "released", json!({"job": j.id}))?;
        return Ok(json!({"issue": id, "job": j.id, "state": "released",
            "reason": "the worker gave the issue back"}));
    }
    let why = match why {
        Some(w) => w,
        None => match submittable(repo, cfg, j, &show)? {
            Ok(sha) => return submit(ait, &me, repo, j, &show, &sha),
            Err(w) => w,
        },
    };
    if !held {
        set_state(j.id, "interrupted")?;
        return Ok(json!({"issue": id, "job": j.id, "state": "released", "reason": why}));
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
        let wait = cfg.number("budget_pause_minutes", 60)? * worker::minute_ms();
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
    if stops >= 1 {
        set_state(j.id, "failed")?;
        let reason = format!("build stopped twice: {why} wake: owner");
        me.state(id, "blocked", &reason)?;
        events::append(
            repo,
            Some(id),
            "build",
            "blocked",
            json!({"job": j.id, "reason": why}),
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
        json!({"job": j.id, "reason": why}),
    )?;
    let mut r = launch(ait, repo, cfg, id, lane, Some(&resume(&why, stops + 1)))?;
    r["state"] = json!("resumed");
    r["reason"] = json!(why);
    Ok(r)
}

/// Start-up tokens over `boot_budget` raise a Needs-you item (§16, item 3);
/// a later job under it clears the item. Only builds that started a fresh
/// session are measured (a resume replays its history), and reviews never
/// are (their brief carries the diff).
fn boot_cost(repo: &Repo, cfg: &Config, j: &Open) -> Result<()> {
    let Some(boot) = j.data["boot_tokens"].as_u64() else {
        return Ok(());
    };
    if j.data["resumed_session"] == true {
        return Ok(());
    }
    let budget = cfg.number("boot_budget", 0)?;
    if budget == 0 {
        return Ok(());
    }
    let c = db::open()?;
    if boot > budget {
        // About four characters a token: enough to tell a long brief apart.
        let brief = j.data["brief"]
            .as_str()
            .and_then(|p| std::fs::metadata(p).ok())
            .map_or(0, |m| m.len() / 4);
        let msg = format!(
            "job {} ({}) started a fresh session with {boot} tokens, over boot_budget {budget} \
             (its brief is about {brief} of them): something the engine loads before the brief grew, \
             such as its built-in tools, skills, MCP servers, the rules file or the pack. \
             NEXT: run aiq boot-cost in your own terminal to see which command grew, \
             then trim its tools or raise boot_budget",
            j.id, j.issue
        );
        let parts = json!({
            "headline": format!("Job {} ({}) started over its start-up budget", j.id, j.issue),
            "happened": format!("It started a fresh session with {boot} tokens; boot_budget is {budget}. Its brief is about {brief} of them."),
            "cause": "Something the engine loads before the brief grew: its built-in tools, skills, MCP servers, the rules file or the pack.",
            "next": "Run aiq boot-cost in your own terminal to see which command grew, then trim its tools or raise boot_budget."});
        crate::canary::raise(&c, &repo.project, "boot_alarm", &msg, &parts)?;
        events::append(
            repo,
            Some(&j.issue),
            "boot",
            "over",
            json!({"job": j.id, "tokens": boot}),
        )?;
    } else {
        crate::canary::raise(&c, &repo.project, "boot_alarm", "", &Value::Null)?;
    }
    Ok(())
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
    if j.code != Some(0) {
        return Ok(Err(code));
    }
    let dir = PathBuf::from(j.data["dir"].as_str().unwrap_or("."));
    crate::launch::submit_checks(repo, cfg, id, show, &dir)
}

/// The service submits (design §3): the note, `in_review`, a review child.
fn submit(ait: &Ait, me: &Ait, repo: &Repo, j: &Open, show: &Value, sha: &str) -> Result<Value> {
    let id = j.issue.as_str();
    me.note(id, &format!("submitted {sha}"))?;
    me.state(id, "in_review", "submitted by aiq after a build")?;
    let (rev, low) = crate::launch::add_review(ait, id, show)?;
    set_state(j.id, "ok")?;
    events::append(
        repo,
        Some(id),
        "build",
        "submitted",
        json!({"job": j.id, "sha": sha, "review": rev["issue"]["id"]}),
    )?;
    Ok(
        json!({"issue": id, "job": j.id, "state": "submitted", "sha": sha,
        "review": rev["issue"]["id"], "risk_low": low}),
    )
}

/// The lanes: prefix groups from `lanes = A,B | C`; none means one lane
/// of every prefix.
fn lanes(cfg: &Config) -> Vec<Vec<String>> {
    match cfg.values.get("lanes") {
        None => vec![Vec::new()],
        Some(l) => l
            .split('|')
            .map(|g| {
                g.split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect()
            })
            .collect(),
    }
}

/// Owner-facing items that stop new builds at `needs_you_max` (§14.5).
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
    Ok(blocked + crate::canary::standing(repo)?.len())
}

fn lane_of(lanes: &[Vec<String>], id: &str) -> i64 {
    let prefix = id.split('-').next().unwrap_or(id);
    lanes
        .iter()
        .position(|l| l.iter().any(|p| p == prefix))
        .unwrap_or(0) as i64
}

fn start(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    running: &[(String, i64)],
    paused: &[String],
    verifying: usize,
) -> Result<Vec<Value>> {
    let (workers, machine) =
        crate::project::worker_slots(repo, cfg.number("workers", 2)? as usize)?;
    let mut running: Vec<(String, i64)> = running.to_vec();
    let mut others = verifying;
    if running.len() + others >= workers {
        let why = machine.unwrap_or_else(|| format!("all {workers} workers are busy"));
        return Ok(vec![idle(&why)]);
    }
    let mut rows = Vec::new();
    // Reviews first (design §6): finished work lands before new work starts.
    match crate::peak::hold(repo, cfg, cfg.number("timeout.verify", 60)?)? {
        Some(why) => rows.push(idle(&why)),
        None => {
            let v = crate::review::start(ait, repo, cfg, workers - running.len() - others)?;
            others += v.len();
            rows.extend(v);
            let e = crate::evidence::start(ait, repo, cfg, workers - running.len() - others)?;
            others += e.len();
            rows.extend(e);
            let f = crate::frame::start(ait, repo, cfg, workers - running.len() - others)?;
            others += f.iter().filter(|r| r["state"] == "started").count();
            rows.extend(f);
            let r = crate::retro::start(
                ait,
                repo,
                cfg,
                workers.saturating_sub(running.len() + others),
            )?;
            others += r.len();
            rows.extend(r);
        }
    }
    if let Some(why) = crate::peak::hold(repo, cfg, cfg.number("timeout.build", 150)?)? {
        if rows.iter().all(|r| r["state"] != "idle") {
            rows.push(idle(&why));
        }
        return Ok(rows);
    }
    let workers = workers.saturating_sub(others);
    if running.len() >= workers {
        return Ok(rows);
    }
    let lanes = lanes(cfg);
    let laned = cfg.values.contains_key("lanes");
    // Rework first: issues sent back to ready while still claimed by their
    // builder's session go back to that session (deliver before new work).
    let prefix = cfg.get("session_prefix", "aiq-");
    let back = ait.call(&["list", "--state", "ready", "--claimed", "--limit", "1000"])?;
    for issue in back["issues"].as_array().into_iter().flatten() {
        let Some(id) = issue["id"].as_str() else {
            continue;
        };
        if issue["claim"]["session"] != format!("{prefix}build-{id}").as_str()
            || running.iter().any(|(r, _)| r == id)
            || paused.iter().any(|p| p == id)
            || running.len() >= workers
        {
            continue;
        }
        let li = lane_of(&lanes, id);
        if laned && running.iter().any(|(_, l)| *l == li) {
            continue;
        }
        let from = rework(ait, repo, cfg, id)?.unwrap_or_else(|| Resume {
            engine_session: String::new(),
            attempt: 1,
            stops: 0,
            from: None,
            why: "the issue came back to ready; carry on from the branch".to_string(),
        });
        let mut r = launch(ait, repo, cfg, id, li, Some(&from))?;
        r["state"] = json!("rework");
        r["reason"] = json!(from.why);
        rows.push(r);
        running.push((id.to_string(), li));
    }
    // Main red: its fix goes first, whatever its lane (design §6, item 3).
    if let Some(red) = crate::mainred::current(repo)?
        && let Some(bug) = red["bug"].as_str().filter(|b| !b.is_empty())
        && running.len() < workers
        && !running.iter().any(|(r, _)| r == bug)
        && !paused.iter().any(|p| p == bug)
    {
        let b = ait.show(bug)?;
        if b["issue"]["state"] == "ready" && b["claim"]["status"] != "live" {
            let back = rework(ait, repo, cfg, bug)?;
            let mut r = launch(ait, repo, cfg, bug, -1, back.as_ref())?;
            r["reason"] = json!("main is red: its fix goes first");
            rows.push(r);
            running.push((bug.to_string(), -1));
        }
    }
    let mut busy = running.len();
    if busy >= workers {
        return Ok(rows);
    }
    if let Some(why) = crate::breaker::check(repo, cfg)? {
        rows.push(idle(&format!("breaker open: {why}")));
        return Ok(rows);
    }
    let max = cfg.number("needs_you_max", 5)? as usize;
    let n = needs_you(ait, repo)?;
    if n >= max {
        let s = if n == 1 { "item needs" } else { "items need" };
        rows.push(idle(&format!("{n} {s} you (needs_you_max = {max})")));
        return Ok(rows);
    }
    let policy = crate::policy::of(cfg)?;
    let mut taken: Vec<String> = running.iter().map(|(i, _)| i.clone()).collect();
    taken.extend(paused.iter().cloned());
    for (li, lane) in lanes.iter().enumerate() {
        let li = li as i64;
        if laned && running.iter().any(|(_, l)| *l == li) {
            continue;
        }
        let prefixes: Vec<Option<&str>> = if lane.is_empty() {
            vec![None]
        } else {
            lane.iter().map(|p| Some(p.as_str())).collect()
        };
        'lane: for p in prefixes {
            let ready: Vec<Value> = ait.next(p)?.into_iter().filter(buildable).collect();
            for issue in crate::policy::order(policy, ready.clone()) {
                if busy >= workers {
                    break 'lane;
                }
                let Some(id) = issue["id"].as_str() else {
                    continue;
                };
                if taken.iter().any(|t| t == id) {
                    continue;
                }
                if crate::frame::open_question(&ait.show(id)?).is_some() {
                    continue;
                }
                if let Some(why) = crate::guard::unpromoted(ait, cfg, id)? {
                    rows.push(json!({"issue": id, "state": "skipped", "reason": why}));
                    taken.push(id.to_string());
                    continue;
                }
                let back = rework(ait, repo, cfg, id)?;
                let mut r = launch(ait, repo, cfg, id, li, back.as_ref())?;
                crate::policy::record(repo, id, &ready, policy)?;
                if let Some(b) = &back {
                    r["state"] = json!("rework");
                    r["reason"] = json!(b.why);
                }
                rows.push(r);
                taken.push(id.to_string());
                busy += 1;
                if laned {
                    break 'lane;
                }
            }
        }
    }
    if rows.is_empty() {
        rows.push(idle("no ready issue to build"));
    }
    Ok(rows)
}

pub fn risk_low(show: &Value) -> bool {
    show["issue"]["labels"]
        .as_array()
        .is_some_and(|l| l.iter().any(|x| x == "risk-low"))
}

/// Reviews go to reviewers (S6), and milestones and releases are not built.
fn buildable(issue: &Value) -> bool {
    !matches!(
        issue["type"].as_str(),
        Some("review" | "milestone" | "release")
    )
}

fn idle(why: &str) -> Value {
    json!({"state": "idle", "reason": why})
}
