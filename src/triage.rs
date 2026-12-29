//! Triage jobs (`triage_jobs = on`, default off): a stop that would wait on
//! the owner goes first to a triage worker, which proposes one typed action;
//! aiq checks it and applies it once, or leaves the stop with the owner.
//!
//! - **Which stops.** Only these, from a `blocked` issue's reason: a build
//!   stopped twice, a review stopped twice (or ended the same way twice), a finish refused twice (any cause
//!   but a protected path or a failed review), an issue parked as an aiq fault, and a builder's
//!   question while planning jobs are off (with them on, the planner takes
//!   it: each question goes to one of the two, once). Never an owner stop, a
//!   wait on another issue, a repeated identical hold, a protected path, the
//!   breaker, approvals or spend.
//! - **What it may propose.** One line `action: <a>` of `retry`,
//!   `review-again`, `regate`, `split`, `decided` or `owner`, each allowed
//!   only for the stops it fits ([`actions`]), with `why:`; `decided` also
//!   gives `answer:` and `rule:`, a line of the project's `decisions` file
//!   (read from main, not from a checkout) that settles it; `split:` lists
//!   the parts it proposes, which stay a proposal for the owner.
//! - **How it is applied.** As aiq, never as the owner: its answer is an
//!   `answer: ... (triage job <n>, ...)` note that starts no count afresh,
//!   and its gate-again is not the owner's (a second red still blocks).
//!   Applied only if the issue still has the stop, the claim and the branch
//!   tip the worker was given; once per stop.
//! - **Caps.** `triage_max` jobs per issue in all (any causes), tokens
//!   `budget.triage`, minutes `timeout.triage`, and free worker slots only.
//!   Its model (`tier.triage`) must differ from the one that built or
//!   reviewed the issue; when it does not, `tier.deep`'s and then
//!   `tier.standard`'s are tried, and it starts only on one that differs.
//!
//! What triage decided is listed on Waits on me under "Decided for you",
//! where the owner can overrule it; it never counts toward the badge or
//! `needs_you_max`.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::{git, launch, reconcile, review};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::path::Path;

/// In every answer triage gives: such an answer starts no count afresh.
pub const MARK: &str = "(triage job ";

pub fn enabled(cfg: &Config) -> bool {
    cfg.on("triage_jobs")
}

/// The stop a blocked issue's reason names, when triage may take it.
pub fn cause(reason: &str) -> Option<&'static str> {
    let r = reason.trim();
    if r.starts_with(crate::faults::PARKED) {
        return Some("fault");
    }
    let r = r.strip_suffix("wake: owner")?.trim_end();
    // Only aiq's own words classify it, never the engine's it quotes.
    let r = crate::aiq_errors::own(r);
    // A protected path is the owner's; so is a review loop: triage's answer
    // sent it back to the builder for yet another round (2026-12-13).
    if r.contains("protected path") || r.starts_with("finish refused [review]") {
        return None;
    }
    if r.starts_with("build stopped twice:") {
        Some("build")
    } else if r.starts_with("review stopped twice:")
        || r.starts_with("review ended the same way twice:")
    {
        Some("review")
    } else if r.starts_with("finish refused [gate-red]") {
        Some("gate-red")
    } else if r.starts_with("finish refused [") {
        Some("finish")
    } else if r.starts_with("question:") {
        Some("question")
    } else {
        None
    }
}

/// The actions triage may propose for a stop.
pub fn actions(cause: &str) -> &'static [&'static str] {
    match cause {
        "fault" => &["retry", "owner"],
        "build" => &["retry", "decided", "split", "owner"],
        "review" => &["review-again", "owner"],
        "gate-red" => &["regate", "decided", "split", "owner"],
        "finish" => &["decided", "split", "owner"],
        "question" => &["decided", "owner"],
        _ => &["owner"],
    }
}

/// The key that keeps one triage per stop.
pub fn key(id: &str) -> String {
    format!("triaged:{id}")
}

fn started(rows: &[Value]) -> usize {
    rows.iter().filter(|r| r["state"] == "started").count()
}

/// Triage jobs on an issue that counted (not lost to an aiq fault, nor
/// refused by the engine over the account).
fn attempts(repo: &Repo, id: &str) -> Result<i64> {
    let c = db::open()?;
    c.query_row(
        &format!(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = 'triage' AND issue = ?2
             AND json_extract(data, '$.aiq_error') IS NULL AND {}",
            crate::account::NOT_REFUSED
        ),
        params![repo.project, id],
        |r| r.get(0),
    )
    .db()
}

/// The model that last built or reviewed the issue; else the standard
/// tier's.
fn worker_model(repo: &Repo, cfg: &Config, id: &str) -> Result<String> {
    let c = db::open()?;
    let m: Option<Option<String>> = c
        .query_row(
            "SELECT json_extract(data, '$.model') FROM jobs WHERE project = ?1 AND issue = ?2
             AND kind IN ('build', 'verify') ORDER BY id DESC LIMIT 1",
            params![repo.project, id],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    Ok(m.flatten()
        .unwrap_or_else(|| review::pick(cfg, "standard").1))
}

/// The tier, engine and model a triage runs on (the tier names its
/// effort): `tier.triage`'s, or, when that
/// is the model that worked on the issue (`worked`), the first of
/// `tier.deep` and `tier.standard` that is not. `None` when all are: a
/// review skipped triage that way twice and the owner got both stops
/// (2026-12-15).
pub fn model_for(cfg: &Config, worked: &str) -> Option<(String, String, String)> {
    ["triage", "deep", "standard"]
        .into_iter()
        .map(|t| {
            let (e, m) = review::pick(cfg, t);
            (t.to_string(), e, m)
        })
        .find(|(_, _, m)| m != worked)
}

/// Triage jobs for the slots left free, up to `slots`.
pub fn start(ait: &Ait, repo: &Repo, cfg: &Config, slots: usize) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    if !enabled(cfg) || slots == 0 {
        return Ok(rows);
    }
    let c = db::open()?;
    let open: Vec<String> = {
        let mut st = c
            .prepare(
                "SELECT issue FROM jobs WHERE project = ?1 AND kind = 'triage'
                 AND state IN ('starting', 'running', 'exited')",
            )
            .db()?;
        st.query_map(params![repo.project], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?
    };
    for issue in ait.list("blocked")? {
        if started(&rows) >= slots {
            break;
        }
        let (Some(id), Some(reason)) = (issue["id"].as_str(), issue["reason"].as_str()) else {
            continue;
        };
        let Some(cause) = cause(reason) else {
            continue;
        };
        if open.iter().any(|o| o == id)
            || db::kv_get(&c, &repo.project, &key(id))?.as_deref() == Some(reason)
            || attempts(repo, id)? >= cfg.num("triage_max")? as i64
        {
            continue;
        }
        let worked = worker_model(repo, cfg, id)?;
        let Some((tier, engine, model)) = model_for(cfg, &worked) else {
            let why = format!(
                "not triaged: tier.triage, tier.deep and tier.standard all use {worked}, the model \
                 that worked on it; triage needs another"
            );
            db::kv_set(&c, &repo.project, &key(id), reason)?;
            events::append(repo, Some(id), "triage", "skipped", json!({"reason": why}))?;
            rows.push(json!({"issue": id, "kind": "triage", "state": "skipped", "reason": why}));
            continue;
        };
        rows.push(launch_one(
            ait, repo, cfg, id, reason, cause, &tier, &engine, &model,
        )?);
    }
    Ok(rows)
}

/// The issue's task branch tip, or "" without one.
pub fn tip(repo: &Repo, cfg: &Config, id: &str) -> Result<String> {
    let branch = reconcile::task_branch(cfg, id);
    Ok(git::commit(&repo.root, &format!("refs/heads/{branch}"))?.unwrap_or_default())
}

/// What a triage is bound to: the issue's claim as ait shows it.
pub fn claim(show: &Value) -> String {
    format!(
        "{}/{}/{}",
        show["claim"]["session"].as_str().unwrap_or(""),
        show["claim"]["status"].as_str().unwrap_or(""),
        show["claim"]["generation"]
    )
}

#[allow(clippy::too_many_arguments)]
fn launch_one(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    stop: &str,
    cause: &str,
    tier: &str,
    engine: &str,
    model: &str,
) -> Result<Value> {
    let show = ait.show(id)?;
    // The blocked list is the pass's (crate::ait_snap): the owner may have
    // answered since, so triage only what ait still shows blocked for it.
    if show["issue"]["state"] != "blocked" || show["issue"]["reason"].as_str() != Some(stop) {
        return Ok(json!({"issue": id, "kind": "triage", "state": "skipped",
            "reason": "no longer blocked for that reason"}));
    }
    let clean = launch::clean_room(repo)?;
    let template = launch::template(cfg, engine, "triage", clean, false)?.0;
    let session = format!("{}triage-{id}", cfg.get("session_prefix", "aiq-"));
    let timeout = cfg.num("timeout.triage")?;
    let main = git::ok(&repo.root, &["rev-parse", &repo.main_ref(cfg)])?
        .trim()
        .to_string();
    let tip = tip(repo, cfg, id)?;
    let at = if tip.is_empty() { &main } else { &tip };
    // The worker checks it out (crate::prepare): no checkout in the tick.
    let dir = repo.worktrees_dir(cfg).join(format!("triage-{id}"));
    let token = format!("{:x}-{:x}-t", now_i64(), std::process::id());
    let exe = std::env::current_exe()?;
    let c = db::open()?;
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, session, attempt, data)
             VALUES (?1, 'triage', ?2, 'starting', ?3, ?4, ?5, ?6, 1, '{}')",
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
    let pack = launch::pack(repo, cfg, "triage", id, &logs)?;
    let mut words: Vec<String> = crate::proc::split(&launch::with_tools(cfg, "triage", &template))?
        .into_iter()
        .map(|w| {
            w.replace("{model}", model)
                .replace("{session}", &launch::uuid())
                .replace("{pack}", &pack.to_string_lossy())
        })
        .collect();
    let effort = crate::effort::apply(cfg, tier, &mut words)?;
    let out = logs.join("triage.txt");
    let brief_path = logs.join("brief.md");
    let rules = crate::triage_apply::decisions(repo, cfg)?;
    std::fs::write(
        &brief_path,
        crate::triage_apply::brief(&show, stop, cause, rules.as_deref(), &out)
            + &crate::skills::section("triage", &pack, &words),
    )?;
    let mut data = json!({
        "words": words,
        "dir": dir.to_string_lossy(),
        "env": [
            ["AIT_SESSION", session],
            ["AIQ_ISSUE", id],
            ["AIQ_GEN", "0"],
            ["AIQ_ATTEMPT", "1"],
            ["AIQ_PLAN", out.to_string_lossy()],
            ["AIQ_JOB_TOKEN", token],
            ["AIQ_KIND", "triage"],
        ],
        "brief": brief_path.to_string_lossy(),
        "log": logs.join("engine.log").to_string_lossy(),
        "out": out.to_string_lossy(),
        "timeout_min": timeout,
        "stall_min": cfg.num("stall_minutes")?,
        "budget": cfg.num("budget.triage")?,
        "engine": engine,
        "model": model,
        "stop": stop,
        "cause": cause,
        "claim": claim(&show),
        "tip": tip,
    });
    effort.stamp(&mut data);
    data["prepare"] =
        json!({"worktree": crate::prepare::detached(repo, &dir, at), "scratch": true});
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    launch::spawn(repo, cfg, job, &token)?;
    events::append(
        repo,
        Some(id),
        "triage",
        "started",
        json!({"job": job, "effort": effort.level, "cause": cause, "tier": tier,
            "engine": engine, "model": model}),
    )?;
    Ok(
        json!({"issue": id, "kind": "triage", "job": job, "state": "started", "cause": cause,
        "engine": engine, "model": model}),
    )
}

/// Collects triage jobs; returns their rows and how many still run.
pub fn collect(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, started, data FROM jobs
             WHERE project = ?1 AND kind = 'triage' AND state IN ('starting', 'running', 'exited')",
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
                r.get(7)?,
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut rows = Vec::new();
    let mut running = 0;
    for (job, id, state, pid, token, program, started, data) in open {
        let on = id.clone();
        // One job's error is that job's (crate::isolate): the others are read.
        let r = (|| -> Result<()> {
            let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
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
            if seen != crate::faults::Seen::Gone {
                running += 1;
                rows.push(json!({"issue": id, "kind": "triage", "job": job, "state": "triaging"}));
                return Ok(());
            }
            review::remove_worktree(repo, Path::new(d["dir"].as_str().unwrap_or("")));
            if state != "exited" {
                // aiq's fault, not the triage's: not counted, tried again on a
                // later tick until `fault_retries`, then left with the owner.
                crate::faults::mark(
                    job,
                    "interrupted",
                    "the worker process is gone (a crash, a reboot or an aiq update)",
                )?;
                if crate::faults::count(repo, "triage", &id)? > cfg.num("fault_retries")? as i64 {
                    db::kv_set(
                        &c,
                        &repo.project,
                        &key(&id),
                        d["stop"].as_str().unwrap_or(""),
                    )?;
                }
                rows.push(
                    json!({"issue": id, "kind": "triage", "job": job, "state": "lost",
                "reason": "the worker process is gone; not charged"}),
                );
                return Ok(());
            }
            let text = std::fs::read_to_string(d["out"].as_str().unwrap_or("")).unwrap_or_default();
            let row = crate::triage_apply::apply(
                ait,
                repo,
                cfg,
                &id,
                job,
                &d,
                &crate::triage_apply::parse(&text),
            )?;
            // Ended only once its ruling is applied: an error before this
            // leaves the job to be read again next tick.
            c.execute(
                "UPDATE jobs SET state = 'ok', ended = COALESCE(ended, ?1) WHERE id = ?2",
                params![now_i64(), job],
            )
            .db()?;
            rows.push(row);
            Ok(())
        })();
        if let Err(e) = r {
            rows.push(crate::isolate::failed(ait, repo, "triage", job, &on, &e)?);
        }
    }
    Ok((rows, running))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_allowed_stops() {
        assert_eq!(
            cause("build stopped twice: no commits wake: owner"),
            Some("build")
        );
        assert_eq!(
            cause("review stopped twice: time wake: owner"),
            Some("review")
        );
        assert_eq!(
            cause("finish refused [gate-red]: gate red (exit 1) wake: owner"),
            Some("gate-red")
        );
        assert_eq!(
            cause("finish refused [proof]: x wake: owner"),
            Some("finish")
        );
        assert_eq!(
            cause("question: which colour? wake: owner"),
            Some("question")
        );
        assert_eq!(cause("aiq fault: lost twice"), Some("fault"));
        // Never the owner's own stops, waits, holds or protected paths.
        assert_eq!(cause("stopped by the owner (x) wake: owner"), None);
        // A review loop is the owner's: triage never sends it back.
        assert_eq!(
            cause("finish refused [review]: changes needed; findings:\n- x wake: owner"),
            None
        );
        assert_eq!(
            cause("its builder waits for A-1, which was dropped wake: owner"),
            None
        );
        assert_eq!(cause("finish held twice: dirty wake: owner"), None);
        assert_eq!(
            cause("finish refused [x]: a protected path wake: owner"),
            None
        );
        assert_eq!(cause("build stopped twice: no commits"), None);
        assert!(!actions("fault").contains(&"decided"));
        assert!(actions("gate-red").contains(&"regate"));
        assert!(!actions("finish").contains(&"regate"));
        assert_eq!(
            cause("review ended the same way twice: it wrote no verdict wake: owner"),
            Some("review")
        );
    }

    #[test]
    fn triage_takes_another_tier_when_its_own_did_the_work() {
        let cfg = Config::from_text("").unwrap();
        assert_eq!(model_for(&cfg, "sonnet").unwrap().2, "opus");
        // Opus reviewed it: triage runs on the standard tier's model.
        assert_eq!(model_for(&cfg, "opus").unwrap().2, "sonnet");
        let one = Config::from_text(
            "tier.triage = claude:opus\ntier.deep = claude:opus\ntier.standard = claude:opus\n",
        )
        .unwrap();
        assert!(model_for(&one, "opus").is_none());
    }
}
