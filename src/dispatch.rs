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
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::{brief, git, jobs, proof, reconcile};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};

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
    for j in open(repo)? {
        let id = j.issue.clone();
        match collect(&ait, repo, cfg, &j) {
            Ok(r) => {
                if r["state"] == "building" || r["state"] == "resumed" {
                    running.push((id, j.data["lane"].as_i64().unwrap_or(0)));
                }
                rows.push(r);
            }
            Err(e) => {
                rows.push(json!({"issue": id, "job": j.id, "state": "error", "reason": e.message}))
            }
        }
    }
    rows.extend(start(&ait, repo, cfg, &running)?);
    Ok(rows)
}

fn open(repo: &Repo) -> Result<Vec<Open>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, session, attempt, code, started, data
             FROM jobs WHERE project = ?1 AND kind = 'build'
             AND state IN ('starting', 'running', 'exited') ORDER BY id",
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
    let me = ait.as_session(&j.session);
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
    if j.attempt >= 2 {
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
    let lane = j.data["lane"].as_i64().unwrap_or(0);
    let mut r = launch(ait, repo, cfg, id, lane, Some((j, &why)))?;
    r["state"] = json!("resumed");
    r["reason"] = json!(why);
    Ok(r)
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
    let branch = reconcile::task_branch(cfg, id);
    let Some(tip) = git::commit(&repo.root, &format!("refs/heads/{branch}"))? else {
        return Ok(Err(format!("it left no branch {branch}")));
    };
    if git::is_ancestor(&repo.root, &tip, &repo.main_ref(cfg))? {
        return Ok(Err(format!("it exited without a commit on {branch}")));
    }
    let crit = show["criteria"].as_array().cloned().unwrap_or_default();
    if let Some(why) = proof::criteria_refusal(&crit) {
        return Ok(Err(format!(
            "it stopped before its criteria were proven: {why}"
        )));
    }
    if cfg.values.contains_key("evidence_check") {
        let dir = PathBuf::from(j.data["dir"].as_str().unwrap_or("."));
        let run = crate::gate::run_dir(repo, &format!("{id}-evidence"))?;
        let env = [
            ("AIQ_ISSUE", id.to_string()),
            ("AIQ_TIP", tip.clone()),
            ("GATE_CITED_TESTS", proof::cited_tests(&crit).join(" ")),
        ];
        if let Some(r) = crate::gate::run(cfg, "evidence_check", &dir, &run, &env, &mut |_| Ok(()))?
            && r.code != Some(0)
        {
            return Ok(Err(format!(
                "its evidence check failed: {}",
                crate::proc::tail(&r.log, 3)
            )));
        }
    }
    Ok(Ok(tip))
}

/// The service submits (design §3): the note, `in_review`, a review child.
fn submit(ait: &Ait, me: &Ait, repo: &Repo, j: &Open, show: &Value, sha: &str) -> Result<Value> {
    let id = j.issue.as_str();
    me.note(id, &format!("submitted {sha}"))?;
    me.state(id, "in_review", "submitted by aiq after a build")?;
    let prefix = id.split('-').next().unwrap_or(id);
    let title = show["issue"]["title"].as_str().unwrap_or("");
    let rev = ait.call(&[
        "add",
        prefix,
        &format!("Review {id}: {title}"),
        "--type",
        "review",
        "--parent",
        id,
    ])?;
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
        "review": rev["issue"]["id"]}),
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
fn needs_you(ait: &Ait, repo: &Repo) -> Result<usize> {
    let blocked = ait
        .list("blocked")?
        .iter()
        .filter(|i| {
            i["reason"]
                .as_str()
                .is_some_and(|r| r.trim_end().ends_with("wake: owner"))
        })
        .count();
    Ok(blocked + usize::from(crate::canary::alarm(repo)?.is_some()))
}

fn start(ait: &Ait, repo: &Repo, cfg: &Config, running: &[(String, i64)]) -> Result<Vec<Value>> {
    let workers = cfg.number("workers", 2)? as usize;
    let mut busy = running.len();
    if busy >= workers {
        return Ok(vec![idle(&format!("all {workers} workers are busy"))]);
    }
    let max = cfg.number("needs_you_max", 5)? as usize;
    let n = needs_you(ait, repo)?;
    if n >= max {
        let s = if n == 1 { "item needs" } else { "items need" };
        return Ok(vec![idle(&format!("{n} {s} you (needs_you_max = {max})"))]);
    }
    let lanes = lanes(cfg);
    let laned = cfg.values.contains_key("lanes");
    let mut rows = Vec::new();
    let mut taken: Vec<String> = running.iter().map(|(i, _)| i.clone()).collect();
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
            for issue in ait.next(p)? {
                if busy >= workers {
                    break 'lane;
                }
                let Some(id) = issue["id"].as_str() else {
                    continue;
                };
                if taken.iter().any(|t| t == id) {
                    continue;
                }
                rows.push(launch(ait, repo, cfg, id, li, None)?);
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

fn idle(why: &str) -> Value {
    json!({"state": "idle", "reason": why})
}

/// Claims `id` and starts `aiq worker` on a new job. `resume` names the job
/// this one resumes, and why.
fn launch(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    lane: i64,
    resume: Option<(&Open, &str)>,
) -> Result<Value> {
    let prefix = cfg.get("session_prefix", "aiq-");
    let session = format!("{prefix}build-{id}");
    let me = ait.as_session(&session);
    let timeout = cfg.number("timeout.build", 150)?;
    let claim = me.claim(id, timeout.div_ceil(60) + 1)?;
    let generation = claim["claim"]["generation"].to_string();
    let branch = reconcile::task_branch(cfg, id);
    let dir = task_worktree(repo, cfg, id, &branch)?;
    let show = ait.show(id)?;
    let parent = match show["issue"]["parent"].as_str() {
        Some(p) => Some(ait.show(p)?),
        None => None,
    };
    let tier = show["issue"]["agent"].as_str().unwrap_or("standard");
    let default = match tier {
        "light" => "claude:haiku",
        "deep" => "claude:opus",
        _ => "claude:sonnet",
    };
    let pick = cfg.get(&format!("tier.{tier}"), default);
    let (engine, model) = pick.split_once(':').unwrap_or((pick.as_str(), ""));
    let engine_session = match resume {
        Some((j, _)) => j.data["engine_session"].as_str().unwrap_or("").to_string(),
        None => uuid(),
    };
    let template = match resume {
        Some(_) if cfg.values.contains_key(&format!("resume.{engine}")) => {
            cfg.get(&format!("resume.{engine}"), "")
        }
        _ => cfg
            .values
            .get(&format!("engine.{engine}"))
            .cloned()
            .ok_or_else(|| {
                AiqError::config(format!(
                    "tier {tier} uses engine '{engine}', but engine.{engine} is not set"
                ))
                .next(format!(
                    "set engine.{engine} = <command> in tools/aiq/default.cfg"
                ))
            })?,
    };
    let words: Vec<String> = crate::proc::split(&template)?
        .into_iter()
        .map(|w| {
            w.replace("{model}", model)
                .replace("{session}", &engine_session)
        })
        .collect();
    let b = brief::Brief {
        id,
        show: &show,
        parent: parent.as_ref(),
        generation: &generation,
        branch: &branch,
        resumed: resume.map(|(_, w)| w),
    };
    let text = brief::build(repo, cfg, &b)?;
    let attempt = resume.map_or(1, |(j, _)| j.attempt + 1);
    let token = format!("{:x}-{:x}-{}", now_i64(), std::process::id(), attempt);
    let exe = std::env::current_exe()?;
    let c = db::open()?;
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, session, attempt, data)
             VALUES (?1, 'build', ?2, 'starting', ?3, ?4, ?5, ?6, ?7, '{}')",
            params![repo.project, id, token, exe.to_string_lossy(), now_i64(), session, attempt],
        )
        .db()?;
        Ok(c.last_insert_rowid())
    })?;
    let logs = crate::home::dir()?
        .join("logs")
        .join(&repo.project)
        .join(job.to_string());
    std::fs::create_dir_all(&logs)?;
    let brief_path = logs.join("brief.md");
    std::fs::write(&brief_path, &text)?;
    let ait_line = ait
        .words()
        .iter()
        .map(|w| {
            if w.contains(' ') {
                format!("\"{w}\"")
            } else {
                w.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let data = json!({
        "words": words,
        "dir": dir.to_string_lossy(),
        "env": [
            ["AIT_SESSION", session],
            ["AIQ_ISSUE", id],
            ["AIQ_GEN", generation],
            ["AIQ_ATTEMPT", attempt.to_string()],
            ["AIQ_AIT", ait_line],
            ["AIQ_JOB_TOKEN", token],
        ],
        "brief": brief_path.to_string_lossy(),
        "log": logs.join("engine.log").to_string_lossy(),
        "timeout_min": timeout,
        "stall_min": cfg.number("stall_minutes", 20)?,
        "engine": engine,
        "model": model,
        "tier": tier,
        "engine_session": engine_session,
        "lane": lane,
        "resumes": resume.map(|(j, _)| j.id),
    });
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    Command::new(&exe)
        .args(["worker", &job.to_string()])
        .env("AIQ_JOB_TOKEN", &token)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| AiqError::config(format!("could not start aiq worker: {e}")))?;
    events::append(
        repo,
        Some(id),
        "build",
        "started",
        json!({"job": job, "attempt": attempt, "engine": engine, "model": model}),
    )?;
    Ok(
        json!({"issue": id, "job": job, "state": "started", "attempt": attempt,
        "engine": engine, "model": model, "session": session}),
    )
}

/// `<worktrees>/task-<ID>` on `branch` (made from main if it is new).
fn task_worktree(repo: &Repo, cfg: &Config, id: &str, branch: &str) -> Result<PathBuf> {
    let dir = repo.worktrees_dir(cfg).join(format!("task-{id}"));
    let full = format!("refs/heads/{branch}");
    let want = std::fs::canonicalize(&dir).ok();
    if want.is_some()
        && git::worktrees(&repo.root)?
            .iter()
            .any(|w| std::fs::canonicalize(&w.path).ok() == want)
    {
        return Ok(dir);
    }
    let d = dir.to_string_lossy().to_string();
    if git::commit(&repo.root, &full)?.is_some() {
        // The branch may be checked out elsewhere (a worker's own folder).
        if let Some(w) = git::worktrees(&repo.root)?
            .into_iter()
            .find(|w| w.branch.as_deref() == Some(full.as_str()))
        {
            return Ok(w.path);
        }
        git::ok(&repo.root, &["worktree", "add", "-q", &d, branch])?;
    } else {
        let main = repo.main_ref(cfg);
        git::ok(
            &repo.root,
            &["worktree", "add", "-q", "-b", branch, &d, &main],
        )?;
    }
    Ok(dir)
}

/// A random version-4 UUID (for `claude --session-id`), from std's random
/// hasher keys.
fn uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut b = [0u8; 16];
    for (i, half) in b.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_i64(now_i64());
        h.write_usize(i);
        h.write_u32(std::process::id());
        half.copy_from_slice(&h.finish().to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x: String = b.iter().map(|v| format!("{v:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &x[0..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..32]
    )
}
