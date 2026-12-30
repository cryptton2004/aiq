//! The refinery for small conflicts (design §16 additions, slice S6).
//!
//! Before a conflict with main is charged as a refusal, aiq merges main
//! into the task branch itself, in the task worktree. git's own merge
//! (`merge-tree`, which integration already tries) is the automatic step;
//! what git leaves conflicted goes to one light-tier `refine` job that
//! resolves only the conflicted hunks and does not commit. aiq then:
//!
//! - refuses the result if conflict markers remain or nothing was resolved
//!   (the normal `conflict` rework, charged as before);
//! - commits the merge on the task branch and records it as the submitted
//!   commit (the builder's claim still holds it), so the next integration
//!   gates it as usual;
//! - runs the project's quick check on it ([`checked`]);
//! - adds a new review when the resolution changed anything outside the
//!   conflicted hunks (another file, or text git had merged on its own).
//!
//! One refine job per submitted tip; a second conflict at the same tip is
//! the normal rework. Needs an engine (`engine.<name>`), like every job.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::failcause::Cause;
use crate::jobs::end::{End, end};
use crate::{dispatch, git, integrate, launch, reconcile, review};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

mod broken;
pub mod checked;

fn jobs_of(repo: &Repo, id: &str) -> Result<Vec<(String, Value)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT state, data FROM jobs WHERE project = ?1 AND kind = 'refine' AND issue = ?2",
        )
        .db()?;
    let rows = st
        .query_map(params![repo.project, id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows
        .into_iter()
        .map(|(s, d)| (s, serde_json::from_str(&d).unwrap_or(Value::Null)))
        .collect())
}

/// Called when `id` (submitted at `tip`) conflicts with `main` on `paths`.
/// `Some(row)` while a refine job holds it; `None` when the conflict is
/// charged as usual.
pub fn on_conflict(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    tip: &str,
    main: &str,
    paths: &[String],
) -> Result<Option<Value>> {
    if !dispatch::enabled(cfg) {
        return Ok(None);
    }
    let all = jobs_of(repo, id)?;
    if all
        .iter()
        .any(|(s, _)| matches!(s.as_str(), "starting" | "running" | "exited" | "refused"))
    {
        return Ok(Some(row(
            id,
            "refining",
            "a refine job resolves its conflict with main",
        )));
    }
    // One try per submission; one the engine refused was no try.
    if all
        .iter()
        .any(|(_, d)| d["tip"] == tip && d["refused_by"].is_null())
    {
        return Ok(None);
    }
    if let Some(why) = crate::holds::engine_hold()? {
        return Ok(Some(row(id, "waiting", &why)));
    }
    let branch = reconcile::task_branch(cfg, id);
    let dir = crate::prepare::task_worktree(repo, cfg, id, &branch)?;
    let head = git::ok(&dir, &["rev-parse", "HEAD"])?.trim().to_string();
    let clean = git::ok(&dir, &["status", "--porcelain"])?.trim().is_empty();
    if head != tip || !clean {
        return Ok(None);
    }
    let marked = git::run(&repo.root, &["merge-tree", "--write-tree", main, tip])?
        .out()
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    let m = git::run(&dir, &["merge", "--no-ff", "--no-commit", "-q", main])?;
    if m.ok {
        // git merged it here after all: nothing for a model to do.
        let _ = git::run(&dir, &["merge", "--abort"]);
        return Ok(None);
    }
    Ok(Some(launch_one(
        ait, repo, cfg, id, tip, main, paths, &marked, &dir,
    )?))
}

fn row(id: &str, state: &str, why: &str) -> Value {
    json!({"issue": id, "state": state, "reason": why})
}

#[allow(clippy::too_many_arguments)]
fn launch_one(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    tip: &str,
    main: &str,
    paths: &[String],
    marked: &str,
    dir: &Path,
) -> Result<Value> {
    let show = ait.show(id)?;
    let (engine, model) = review::pick(cfg, "light");
    let template = launch::template(cfg, &engine, "light", launch::clean_room(repo)?, false)?.0;
    let session = format!("{}refine-{id}", cfg.get("session_prefix", "aiq-"));
    let token = format!("{:x}-{:x}-r", now_i64(), std::process::id());
    let exe = std::env::current_exe()?;
    let c = db::open()?;
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, session, attempt, data)
             VALUES (?1, 'refine', ?2, 'starting', ?3, ?4, ?5, ?6, 1, '{}')",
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
    let pack = launch::pack(repo, cfg, "refine", id, &logs)?;
    let mut words: Vec<String> = crate::lean::fill(
        &launch::with_tools(cfg, "refine", &template),
        &model,
        &launch::uuid(),
        &pack,
    )?;
    let effort = crate::effort::apply(cfg, "light", &mut words)?;
    let brief_path = logs.join("brief.md");
    std::fs::write(
        &brief_path,
        brief(repo, cfg, &show, paths) + &crate::skills::section("refine", &pack, &words),
    )?;
    let sub = integrate::submitted(repo, &show)?;
    let mut data = json!({
        "words": words,
        "dir": dir.to_string_lossy(),
        "env": [
            ["AIT_SESSION", session],
            ["AIQ_ISSUE", id],
            ["AIQ_ATTEMPT", "1"],
            ["AIQ_JOB_TOKEN", token],
            ["AIQ_KIND", "refine"],
        ],
        "brief": brief_path.to_string_lossy(),
        "log": logs.join("engine.log").to_string_lossy(),
        "timeout_min": cfg.num("timeout.refine")?,
        "stall_min": cfg.num("stall_minutes")?,
        "budget": cfg.num("budget.refine")?,
        "engine": engine,
        "model": model,
        "tip": tip,
        "sub": sub.as_ref().map(|s| s.sha.as_str()),
        "sub_note": sub.as_ref().map(crate::submission::note),
        "main": main,
        "paths": paths,
        "marked": marked,
    });
    effort.stamp(&mut data);
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    launch::spawn(repo, cfg, job, &token)?;
    events::append(
        repo,
        Some(id),
        "refine",
        "started",
        json!({"job": job, "effort": effort.level, "paths": paths}),
    )?;
    Ok(
        json!({"issue": id, "kind": "refine", "job": job, "state": "refining",
        "reason": format!("conflicts with main ({}): a refine job resolves it", paths.join(", ")),
        "engine": engine, "model": model}),
    )
}

fn brief(repo: &Repo, cfg: &Config, show: &Value, paths: &[String]) -> String {
    let issue = &show["issue"];
    let mut t = format!(
        "# Resolve the conflict of {}: {}\n\n\
         This folder is the task branch with main being merged into it. git left \
         conflict markers in:\n\n",
        issue["id"].as_str().unwrap_or(""),
        issue["title"].as_str().unwrap_or("")
    );
    for p in paths {
        t.push_str(&format!("- {p}\n"));
    }
    t.push_str("\nThe change was meant to do this:\n\n");
    for c in integrate::criteria(show) {
        t.push_str(&format!("- {}\n", c["text"].as_str().unwrap_or("")));
    }
    t.push_str(
        "\nEdit only the regions between the markers so that both main's change and \
         this change hold. Leave every other line and file as it is, and do not \
         commit: aiq commits the merge. If you can see that the merged result does \
         not build (a call that no longer matches what main changed, in a file \
         outside the markers too), do not fix it: end your answer with one line \
         `BROKEN: <file>: <error>`, naming the file and the error you saw, and aiq sends \
         it back to the builder instead of gating it. Write no such line otherwise: the \
         gate builds the merge. Then stop.\n",
    );
    if let Some(file) = cfg.values.get("prompt.refine")
        && let Ok(text) = std::fs::read_to_string(repo.root.join(file))
    {
        t.push('\n');
        t.push_str(text.trim_end());
        t.push('\n');
    }
    t
}

/// Collects refine jobs; returns their rows and how many still run.
pub fn collect(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, started, data FROM jobs
             WHERE project = ?1 AND kind = 'refine' AND state IN ('starting', 'running', 'exited')",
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
                rows.push(json!({"issue": id, "kind": "refine", "job": job, "state": "refining"}));
                return Ok(());
            }
            // Ended only once its outcome is written: an error before this
            // leaves the job to be read again next tick.
            let mut failed: Option<String> = None;
            let row = match checked::finish(ait, repo, cfg, &id, job, &d)? {
                checked::Done::Row(v) => v,
                checked::Done::Checking(v) => {
                    rows.push(v);
                    return Ok(());
                }
                checked::Done::Superseded(why) => {
                    end(job, End::Interrupted(Cause::Superseded, &why))?;
                    rows.push(json!({"issue": id, "kind": "refine", "job": job,
                        "state": "superseded", "reason": why}));
                    return Ok(());
                }
                checked::Done::Failed(why) => {
                    crate::isolate::writing(job)?;
                    let dir = PathBuf::from(d["dir"].as_str().unwrap_or(""));
                    let _ = git::run(&dir, &["merge", "--abort"]);
                    let branch = reconcile::task_branch(cfg, &id);
                    let msg = format!(
                        "{branch} conflicts with main and its refine job failed ({why}): \
                         resolve on the branch, re-verify, submit again"
                    );
                    events::append(
                        repo,
                        Some(&id),
                        "refine",
                        "failed",
                        json!({"job": job, "reason": why}),
                    )?;
                    let row = integrate::rework(ait, repo, cfg, &id, "conflict", &msg, false)?;
                    failed = Some(why);
                    row
                }
            };
            end(
                job,
                match &failed {
                    None => End::Ok,
                    Some(_) if lost => End::Failed(Cause::Machine, "the worker process is gone"),
                    Some(why) => {
                        let engine = d["why"].as_str().unwrap_or("");
                        End::Failed(crate::failcause::or(engine, &d, Cause::Refused), why)
                    }
                },
            )?;
            rows.push(row);
            Ok(())
        })();
        if let Err(e) = r {
            rows.push(crate::isolate::failed(ait, repo, "refine", job, &on, &e)?);
        }
    }
    Ok((rows, running))
}
