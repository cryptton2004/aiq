//! Frame jobs (design §6 dispatch item 5, §11 mid-run questions, §14.2;
//! slice S6).
//!
//! - **Questions** (`frame_jobs = on`, default off). A worker that needs an
//!   answer releases its issue with a `question: ...` note. That issue is
//!   not built again until the question is answered: with frame jobs on, a
//!   planning model answers it (`answer:`) or passes it to the owner; with
//!   them off, the issue is blocked `... wake: owner` at once.
//! - **Planning when idle** (`frame_when_idle = on`, the default). When a
//!   worker slot is still free after every buildable issue has started, the
//!   next issue `ait next --frame` offers (idea or planned, approved for
//!   framing in ait) that no agent filed on its own is split into ready
//!   child issues with their dependencies, in `next --frame`'s order.
//!   Building always comes first. The planner proposes; aiq files the
//!   children (`origin: agent frame job <n>`), so they inherit the parent's
//!   approval, and the brief says they may add no outcome beyond the
//!   parent's.
//!
//! The planner writes `child: <title> | <outcome> | <criterion>; ...`,
//! `needs: <n> <m>` (child n needs child m), `answer: <text>` or
//! `owner: <question>` lines to `AIQ_PLAN`. Nothing usable blocks the issue
//! for the owner. It runs on `tier.frame` (default `claude:sonnet`) in a
//! detached checkout of main; `pack.frame` can carry the design notes.
//! A claim ait refuses at its WIP limit starts nothing: the issue waits for
//! the next free claim.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::frame_plan::{Plan, parse};
use crate::{git, launch, review};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

fn notes(show: &Value) -> Vec<String> {
    show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str().map(str::to_string))
        .collect()
}

/// The open question of an issue: its last `question:` note with no
/// `answer:` note after it.
pub fn open_question(show: &Value) -> Option<String> {
    let n = notes(show);
    let q = n.iter().rposition(|b| b.starts_with("question:"))?;
    (!n[q..].iter().any(|b| b.starts_with("answer:"))).then(|| n[q].clone())
}

pub fn enabled(cfg: &Config) -> bool {
    cfg.on("frame_jobs")
}

/// Planning when a slot is idle is on unless `frame_when_idle = off`.
pub fn idle_enabled(cfg: &Config) -> bool {
    cfg.on("frame_when_idle")
}

/// The notes one overview call reads for this module.
const NOTED: &str = "question:,answer:,framed into ";

/// Ready issues waiting on an answer: framed (or blocked for the owner when
/// frame jobs are off), up to `slots`.
pub fn questions(ait: &Ait, repo: &Repo, cfg: &Config, slots: usize) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    // One call names the issues with a question; only those are read.
    let noted = crate::overview::noted(ait, NOTED)?;
    for issue in ait.list("ready")? {
        let Some(id) = issue["id"].as_str() else {
            continue;
        };
        let asks = |m: &HashMap<String, Value>| m.get(id).is_none_or(crate::overview::may_ask);
        if !issue["claim"].is_null() || !noted.as_ref().is_none_or(asks) {
            continue;
        }
        let show = ait.show(id)?;
        let Some(q) = open_question(&show) else {
            continue;
        };
        if !enabled(cfg) {
            ait.state(id, "blocked", &format!("{q} wake: owner"))?;
            rows.push(json!({"issue": id, "state": "blocked", "reason": q}));
        } else if started(&rows) < slots {
            match launch_one(ait, repo, cfg, &show, "question") {
                Ok(r) => rows.push(r),
                Err(e) if crate::ait::is_wip_limit(&e) => {
                    rows.push(wip_row(id, &e));
                    break;
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(rows)
}

fn started(rows: &[Value]) -> usize {
    rows.iter().filter(|r| r["state"] == "started").count()
}

/// The row of a job ait's WIP limit kept from starting.
pub fn wip_row(id: &str, e: &crate::error::AiqError) -> Value {
    json!({"issue": id, "state": "queued",
        "reason": format!("waits for a free claim: {} (raise ait's WIP limit to at least `workers`)", e.message)})
}

/// Planning jobs for the slots building left free: the issues
/// `offer::frame` gives, in its order, up to `slots`.
pub fn plan_idle(ait: &Ait, repo: &Repo, cfg: &Config, slots: usize) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    if !idle_enabled(cfg) || slots == 0 {
        return Ok(rows);
    }
    let offered = crate::offer::frame(ait, repo, cfg, true)?;
    if offered.is_empty() {
        return Ok(rows);
    }
    // Framed once (by aiq or by hand): its children carry the work. Told
    // from two calls for all of them, not two per issue.
    let noted = crate::overview::noted(ait, NOTED)?.unwrap_or_default();
    let most = crate::ait_snap::MOST.to_string();
    let parents: HashSet<String> = ait.call(&["list", "--all", "--limit", &most])?["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|k| k["state"] != "dropped")
        .filter_map(|k| k["parent"].as_str().map(str::to_string))
        .collect();
    for issue in &offered {
        if started(&rows) >= slots {
            break;
        }
        let Some(id) = issue["id"].as_str() else {
            continue;
        };
        if !issue["claim"].is_null()
            || parents.contains(id)
            || noted
                .get(id)
                .is_some_and(|i| !i["notes"]["framed into "].is_null())
            || crate::tooling::held_idea(ait, repo, cfg, id)?
        {
            continue;
        }
        let show = ait.show(id)?;
        // Its last plan could not be filed, or tooling lacks the go: the owner looks first.
        if not_filed_since(repo, id, &show)?
            || crate::tooling::waits(repo, cfg, id, &show)?.is_some()
        {
            continue;
        }
        if notes(&show).iter().any(|n| n.starts_with("framed into ")) {
            continue;
        }
        match launch_one(ait, repo, cfg, &show, "plan") {
            Ok(mut r) => {
                r["reason"] = json!("a worker was free and nothing was ready to build");
                rows.push(r);
            }
            Err(e) if crate::ait::is_wip_limit(&e) => {
                rows.push(wip_row(id, &e));
                break;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(rows)
}

pub fn launch_one(ait: &Ait, repo: &Repo, cfg: &Config, show: &Value, mode: &str) -> Result<Value> {
    let id = show["issue"]["id"].as_str().unwrap_or("");
    let (engine, model) = review::pick(cfg, "frame");
    let clean = launch::clean_room(repo)?;
    let template = launch::template(cfg, &engine, "frame", clean, false)?.0;
    let session = format!("{}frame-{id}", cfg.get("session_prefix", "aiq-"));
    let me = ait.as_session(&session);
    let timeout = cfg.num("timeout.frame")?;
    let main = git::ok(&repo.root, &["rev-parse", &repo.main_ref(cfg)])?
        .trim()
        .to_string();
    // The claim first: one ait refuses (a WIP limit) leaves nothing behind.
    let g = me.claim(id, timeout.div_ceil(60) + 1)?["claim"]["generation"].to_string();
    // The worker checks it out (crate::prepare): no checkout in the tick.
    let dir = repo.worktrees_dir(cfg).join(format!("frame-{id}"));
    let token = format!("{:x}-{:x}-f", now_i64(), std::process::id());
    let exe = std::env::current_exe()?;
    let c = db::open()?;
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, session, attempt, data)
             VALUES (?1, 'frame', ?2, 'starting', ?3, ?4, ?5, ?6, 1, '{}')",
            params![repo.project, id, token, exe.to_string_lossy(), now_i64(), session],
        )
        .db()?;
        Ok(c.last_insert_rowid())
    })?;
    let logs = crate::home::dir()?
        .join("logs")
        .join(&repo.project)
        .join(job.to_string());
    std::fs::create_dir_all(&logs)?;
    let pack = launch::pack(repo, cfg, "frame", id, &logs)?;
    let mut words: Vec<String> = crate::proc::split(&launch::with_tools(cfg, "frame", &template))?
        .into_iter()
        .map(|w| {
            w.replace("{model}", &model)
                .replace("{session}", &launch::uuid())
                .replace("{pack}", &pack.to_string_lossy())
        })
        .collect();
    let effort = crate::effort::apply(cfg, "frame", &mut words)?;
    let out = logs.join("plan.txt");
    let brief_path = logs.join("brief.md");
    std::fs::write(
        &brief_path,
        crate::frame_plan::brief(repo, cfg, show, mode, &out)?
            + &crate::skills::section("frame", &pack, &words),
    )?;
    let mut data = json!({
        "words": words,
        "dir": dir.to_string_lossy(),
        "env": [
            ["AIT_SESSION", session],
            ["AIQ_ISSUE", id],
            ["AIQ_GEN", g],
            ["AIQ_ATTEMPT", "1"],
            ["AIQ_PLAN", out.to_string_lossy()],
            ["AIQ_JOB_TOKEN", token],
            ["AIQ_KIND", "frame"],
        ],
        "brief": brief_path.to_string_lossy(),
        "log": logs.join("engine.log").to_string_lossy(),
        "out": out.to_string_lossy(),
        "timeout_min": timeout,
        "stall_min": cfg.num("stall_minutes")?,
        "budget": cfg.num("budget.frame")?,
        "engine": engine,
        "model": model,
        "mode": mode,
        "generation": g,
    });
    effort.stamp(&mut data);
    data["prepare"] =
        json!({"worktree": crate::prepare::detached(repo, &dir, &main), "scratch": true});
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    launch::spawn(repo, cfg, job, &token)?;
    events::append(
        repo,
        Some(id),
        "frame",
        "started",
        json!({"job": job, "effort": effort.level, "mode": mode}),
    )?;
    Ok(
        json!({"issue": id, "kind": "frame", "mode": mode, "job": job, "state": "started",
        "engine": engine, "model": model}),
    )
}

/// Collects frame jobs; returns their rows and how many still run.
pub fn collect(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, started, session, data FROM jobs
             WHERE project = ?1 AND kind = 'frame' AND state IN ('starting', 'running', 'exited')",
        )
        .db()?;
    type Row = (
        i64,
        String,
        String,
        Option<u32>,
        String,
        Option<String>,
        i64,
        String,
        String,
    );
    let open: Vec<Row> = st
        .query_map(params![repo.project], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                r.get(8)?,
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut rows = Vec::new();
    let mut running = 0;
    for (job, id, state, pid, token, program, started, session, data) in open {
        let on = id.clone();
        // One job's error is that job's (crate::isolate): the others are read.
        let r = (|| -> Result<()> {
            let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            // A process not found is looked at again before it counts as gone.
            let seen = if state == "exited" {
                crate::faults::Seen::Gone
            } else {
                crate::alive::look(
                    job,
                    pid,
                    &token,
                    program.as_deref().unwrap_or(""),
                    started,
                    &d,
                )?
            };
            let alive = seen != crate::faults::Seen::Gone;
            let lost = state != "exited" && !alive;
            if lost {
                crate::faults::mark(
                    job,
                    "running",
                    "the worker process is gone (a crash, a reboot or an aiq update)",
                )?;
            }
            if alive {
                running += 1;
                rows.push(json!({"issue": id, "kind": "frame", "job": job, "state": "framing"}));
                return Ok(());
            }
            review::remove_worktree(repo, Path::new(d["dir"].as_str().unwrap_or("")));
            let text = std::fs::read_to_string(d["out"].as_str().unwrap_or("")).unwrap_or_default();
            let plan = parse(&text);
            let me = ait.as_session(&session);
            let g = d["generation"].as_str().unwrap_or("0").to_string();
            let _ = me.call(&["release", &id, "--gen", &g]);
            if lost {
                // aiq's fault, not the planner's: nothing to apply, and the
                // question is framed again, until `fault_retries` park it.
                c.execute(
                    "UPDATE jobs SET state = 'interrupted' WHERE id = ?1",
                    params![job],
                )
                .db()?;
                let n = crate::faults::count(repo, "frame", &id)?;
                let mut row = json!({"issue": id, "kind": "frame", "job": job, "state": "lost",
                "reason": "the worker process is gone; not charged"});
                if n > cfg.num("fault_retries")? as i64 {
                    let why = crate::faults::parked_reason(
                        "planning",
                        n,
                        &crate::faults::gone_why(job, "the worker process is gone"),
                    );
                    ait.state(&id, "blocked", &why)?;
                    row["state"] = json!("parked");
                    row["reason"] = json!(why);
                }
                rows.push(row);
                return Ok(());
            }
            c.execute(
                "UPDATE jobs SET state = 'ok', ended = COALESCE(ended, ?1) WHERE id = ?2",
                params![now_i64(), job],
            )
            .db()?;
            // A plan aiq could not file must not send the issue back to be
            // planned again and again (2026-12-08: one issue was planned for
            // 14 hours while ait refused each filing), nor stop the tick.
            if let Some(r) =
                crate::tooling::proposed(ait, repo, &id, job, &text, plan.children.is_empty())?
            {
                rows.push(r);
                return Ok(());
            }
            let mut filed = Vec::new();
            let mode = d["mode"].as_str().unwrap_or("");
            match apply(ait, repo, cfg, &id, job, mode, &plan, &mut filed) {
                Ok(r) => rows.push(r),
                Err(e) => rows.push(not_filed(ait, repo, &id, job, &e, &filed)?),
            }
            Ok(())
        })();
        if let Err(e) = r {
            rows.push(crate::isolate::failed(ait, repo, "frame", job, &on, &e)?);
        }
    }
    Ok((rows, running))
}

/// Files `plan`; each child id goes into `ids` as soon as ait gave it.
#[allow(clippy::too_many_arguments)]
fn apply(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    job: i64,
    mode: &str,
    plan: &Plan,
    ids: &mut Vec<String>,
) -> Result<Value> {
    let row = |state: &str, why: &str| json!({"issue": id, "kind": "frame", "job": job, "state": state, "reason": why});
    let block = |why: &str| -> Result<Value> {
        ait.state(id, "blocked", &format!("{why} wake: owner"))?;
        events::append(
            repo,
            Some(id),
            "frame",
            "owner",
            json!({"job": job, "reason": why}),
        )?;
        Ok(row("blocked", why))
    };
    if let Some(q) = &plan.owner {
        return block(&format!("question for the owner: {q}"));
    }
    if mode == "question" {
        let Some(a) = &plan.answer else {
            return block("the planner could not answer the question");
        };
        ait.note(id, &format!("answer: {a} (frame job {job})"))?;
        events::append(repo, Some(id), "frame", "answered", json!({"job": job}))?;
        return Ok(row("answered", a));
    }
    if plan.children.is_empty() {
        return block("the planner proposed no child issue");
    }
    // A child only a failing test could prove would loop through builds
    // the gate refuses: the owner restates it before anything is filed.
    if let Some(why) = crate::proofkinds::unprovable(
        plan.children
            .iter()
            .flat_map(|c| c.criteria.iter().map(String::as_str)),
    ) {
        return block(&format!("the plan cannot be proven: {why}"));
    }
    // A child waits for what its parent waits for.
    let needs = crate::frame_plan::parent_needs(&ait.show(id)?);
    let mut fields = Vec::new();
    // Children are filed planned and made ready only once all of them and
    // their links are in: a half-filed plan never starts a build.
    for ch in &plan.children {
        let (title, outcome) = (&ch.title, &ch.outcome);
        let crit = ch.criteria.join("\n");
        let tag = crate::tooling::labels_for(cfg, &repo.root, &[title, outcome, &crit]);
        let risk = crate::frame_plan::risk(ch);
        let tag = crate::frame_plan::labels(&tag, risk.as_deref());
        let mut more = vec!["--body", outcome, "--criteria", &crit, "--state", "planned"];
        more.extend(tag.iter().map(String::as_str));
        let agent = crate::frame_plan::agent(ch);
        if let Some(a) = &agent {
            more.extend(["--agent", a.as_str()]);
        }
        if let Some(n) = &needs {
            more.extend(["--needs", n.as_str()]);
        }
        let reviewer = crate::frame_plan::reviewer(cfg, ch);
        if let Some(r) = &reviewer {
            more.extend(["--reviewer", r.as_str()]);
        }
        let v = crate::ait::add_child(ait, id, title, &more)?;
        let child = v["issue"]["id"].as_str().unwrap_or("").to_string();
        fields.push(
            json!({"id": child, "tier": agent, "risk": risk, "review": reviewer,
            "asked": {"tier": ch.tier, "risk": ch.risk, "review": ch.review}}),
        );
        ids.push(child);
    }
    for child in ids.iter() {
        ait.note(child, &format!("origin: agent frame job {job}"))?;
    }
    for (a, b) in &plan.needs {
        if let (Some(x), Some(y)) = (ids.get(a.wrapping_sub(1)), ids.get(b.wrapping_sub(1))) {
            ait.call(&["link", x, "needs", y])?;
        }
    }
    for child in ids.iter() {
        ait.state(child, "ready", &format!("filed by frame job {job}"))?;
    }
    ait.note(
        id,
        &format!("framed into {} by frame job {job}", ids.join(", ")),
    )?;
    if ait.show(id)?["issue"]["state"] == "idea" {
        ait.state(id, "planned", "framed into child issues")?;
    }
    events::append(
        repo,
        Some(id),
        "frame",
        "framed",
        json!({"job": job, "children": ids, "fields": fields}),
    )?;
    Ok(json!({"issue": id, "kind": "frame", "job": job, "state": "framed", "children": ids}))
}

/// A plan aiq could not record in ait (2026-12-08: one issue was planned
/// again and again for 14 hours while ait refused each filing). It is never
/// planned again on its own: the issue is blocked for the owner with ait's
/// reason, and the children filed so far are dropped, so none of a
/// half-filed plan is built or planned. The event comes last, so it is
/// newer than aiq's own block: [`not_filed_since`] keeps the issue from
/// being planned again even when the block failed, until someone changes it.
fn not_filed(
    ait: &Ait,
    repo: &Repo,
    id: &str,
    job: i64,
    e: &crate::error::AiqError,
    filed: &[String],
) -> Result<Value> {
    for child in filed {
        let _ = ait.call(&[
            "state",
            child,
            "dropped",
            "--reason",
            &format!("its plan (frame job {job}) could not be filed completely"),
            "--force",
        ]);
    }
    let why = format!(
        "aiq could not record frame job {job}'s plan in ait: {}. Dropped the children \
         it had filed: {}. NEXT: fix the cause, then set the issue back to planned \
         to plan it again",
        e.message,
        if filed.is_empty() {
            "none".to_string()
        } else {
            filed.join(", ")
        }
    );
    let blocked = ait.state(id, "blocked", &format!("{why} wake: owner"));
    let version = ait
        .fresh(&["show", id, "--notes", "0"])
        .map(|v| v["issue"]["version"].clone())
        .unwrap_or(Value::Null);
    events::append(
        repo,
        Some(id),
        "frame",
        "not_filed",
        json!({"job": job, "reason": why, "code": e.code, "dropped": filed, "version": version}),
    )?;
    let mut row =
        json!({"issue": id, "kind": "frame", "job": job, "state": "blocked", "reason": why});
    if let Err(b) = blocked {
        row["state"] = json!("not_filed");
        row["reason"] = json!(format!("{why} (blocking it failed too: {})", b.message));
    }
    Ok(row)
}

/// Whether `id`'s last plan could not be filed and nobody changed the issue
/// since (ait's `version` of it is the one aiq saw then): it is not planned
/// again, even when blocking it failed.
pub fn not_filed_since(repo: &Repo, id: &str, show: &Value) -> Result<bool> {
    let c = db::open()?;
    let data: Option<String> = c
        .query_row(
            "SELECT data FROM events WHERE project = ?1 AND issue = ?2
             AND kind = 'frame' AND to_state = 'not_filed' ORDER BY at_ms DESC, rowid DESC LIMIT 1",
            params![repo.project, id],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    let seen = data
        .and_then(|d| serde_json::from_str::<Value>(&d).ok())
        .map(|d| d["version"].clone())
        .unwrap_or(Value::Null);
    Ok(!seen.is_null() && seen == show["issue"]["version"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions() {
        let show =
            |n: &[&str]| json!({"notes": n.iter().map(|b| json!({"body": b})).collect::<Vec<_>>()});
        assert!(open_question(&show(&["question: red?"])).is_some());
        assert!(open_question(&show(&["question: red?", "answer: yes"])).is_none());
        assert!(open_question(&show(&["answer: yes", "question: blue?"])).is_some());
    }
}
