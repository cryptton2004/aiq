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
use crate::{dispatch, git, integrate, jobs, launch, proof, reconcile, review};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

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
        .any(|(s, _)| matches!(s.as_str(), "starting" | "running" | "exited"))
    {
        return Ok(Some(row(
            id,
            "refining",
            "a refine job resolves its conflict with main",
        )));
    }
    if all.iter().any(|(_, d)| d["tip"] == tip) {
        return Ok(None);
    }
    let branch = reconcile::task_branch(cfg, id);
    let dir = launch::task_worktree(repo, cfg, id, &branch)?;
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
    let mut words: Vec<String> = crate::proc::split(&launch::with_tools(cfg, "refine", &template))?
        .into_iter()
        .map(|w| {
            w.replace("{model}", &model)
                .replace("{session}", &launch::uuid())
                .replace("{pack}", &pack.to_string_lossy())
        })
        .collect();
    let effort = crate::effort::apply(cfg, "light", &mut words)?;
    let brief_path = logs.join("brief.md");
    std::fs::write(
        &brief_path,
        brief(repo, cfg, &show, paths) + &crate::skills::section("refine", &pack, &words),
    )?;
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
        "sub": integrate::submitted(repo, &show)?.map(|s| s.sha),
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
         `BROKEN: <file>: <error>`, and aiq sends it back to the builder instead of \
         gating it. Then stop.\n",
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

/// Does `resolved` keep every line of `marked` outside its conflict
/// regions, in order, changing only what lay between the markers?
fn keeps_outside(marked: &str, resolved: &str) -> bool {
    if !marked.lines().any(|l| l.starts_with("<<<<<<< ")) {
        return marked == resolved;
    }
    let mut fixed: Vec<String> = vec![String::new()];
    let mut inside = false;
    for l in marked.split_inclusive('\n') {
        if !inside && l.starts_with("<<<<<<< ") {
            inside = true;
        } else if inside && l.starts_with(">>>>>>> ") {
            inside = false;
            fixed.push(String::new());
        } else if !inside && let Some(f) = fixed.last_mut() {
            f.push_str(l);
        }
    }
    let n = fixed.len();
    let mut at = 0;
    for (i, f) in fixed.iter().enumerate() {
        let found = if i == 0 {
            resolved.starts_with(f.as_str()).then_some(0)
        } else if i == n - 1 {
            (resolved.len() >= at + f.len() && resolved.ends_with(f.as_str()))
                .then(|| resolved.len() - f.len())
        } else {
            resolved[at..].find(f.as_str()).map(|p| p + at)
        };
        match found {
            Some(p) => at = p + f.len(),
            None => return false,
        }
    }
    true
}

/// Paths the resolution `merged` changed outside the conflicted hunks.
fn outside(dir: &Path, marked: &str, merged: &str, paths: &[String]) -> Result<Vec<String>> {
    let diff = git::ok(dir, &["diff", "--name-only", marked, merged])?;
    let mut out = Vec::new();
    for p in diff.lines().filter(|p| !p.is_empty()) {
        let ok = paths.iter().any(|c| c == p) && {
            let a = git::run(dir, &["show", &format!("{marked}:{p}")])?;
            let b = git::run(dir, &["show", &format!("{merged}:{p}")])?;
            a.ok && b.ok && keeps_outside(&a.out(), &b.out())
        };
        if !ok {
            out.push(p.to_string());
        }
    }
    Ok(out)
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
                crate::faults::look(
                    job,
                    pid.is_some_and(|p| {
                        jobs::is_ours(p, &token, &program.clone().unwrap_or_default())
                    }) || (pid.is_none() && now_i64() - started < 60_000),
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
            let (to, row) = match finish(ait, repo, cfg, &id, job, &d)? {
                Ok(v) => ("ok", v),
                Err(why) => {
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
                    ("failed", row)
                }
            };
            c.execute(
                "UPDATE jobs SET state = ?1, ended = COALESCE(ended, ?2) WHERE id = ?3",
                params![to, now_i64(), job],
            )
            .db()?;
            rows.push(row);
            Ok(())
        })();
        if let Err(e) = r {
            rows.push(crate::isolate::failed(ait, repo, "refine", job, &on, &e)?);
        }
    }
    Ok((rows, running))
}

fn finish(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    job: i64,
    d: &Value,
) -> Result<std::result::Result<Value, String>> {
    let dir = PathBuf::from(d["dir"].as_str().unwrap_or(""));
    let (tip, main) = (
        d["tip"].as_str().unwrap_or(""),
        d["main"].as_str().unwrap_or(""),
    );
    let paths: Vec<String> = serde_json::from_value(d["paths"].clone()).unwrap_or_default();
    let show = ait.show(id)?;
    if integrate::submitted(repo, &show)?.map(|s| s.sha).as_deref() != d["sub"].as_str() {
        return Ok(Err("the issue was submitted again meanwhile".to_string()));
    }
    if git::run(&dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?
        .out()
        .trim()
        != main
    {
        return Ok(Err("the merge is no longer in progress".to_string()));
    }
    for p in &paths {
        let text = std::fs::read_to_string(dir.join(p)).unwrap_or_default();
        if text
            .lines()
            .any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> "))
        {
            return Ok(Err(format!("conflict markers remain in {p}")));
        }
    }
    // From here the merge is committed: an error parks the issue at once
    // (a second read would find no merge in progress).
    crate::isolate::writing(job)?;
    git::ok(&dir, &["add", "-A"])?;
    let branch = reconcile::task_branch(cfg, id);
    let msg = format!(
        "Merge {} into {branch} (aiq refine job {job})",
        cfg.main_branch
    );
    let r = git::run(
        &dir,
        &["commit", "-q", "--no-verify", "--no-edit", "-m", &msg],
    )?;
    if !r.ok {
        return Ok(Err(format!(
            "the merge could not be committed: {}",
            r.stderr.trim()
        )));
    }
    let merged = git::ok(&dir, &["rev-parse", "HEAD"])?.trim().to_string();
    let parents = git::ok(&dir, &["rev-list", "--parents", "-n", "1", &merged])?;
    if parents.split_whitespace().skip(1).collect::<Vec<_>>() != [tip, main] {
        return Ok(Err(
            "the merge commit does not join the tip and main".to_string()
        ));
    }
    let wider = outside(&dir, d["marked"].as_str().unwrap_or(""), &merged, &paths)?;
    if let Some(said) = says_broken(d["engine_result"]["result"].as_str().unwrap_or("")) {
        // The refine job saw the merged result fail to build: no gate run
        // is needed to learn that (APP-6-10, 2026-12-01). The merge stays
        // on the branch, and the builder gets the job's own words.
        events::append(
            repo,
            Some(id),
            "refine",
            "broken",
            json!({"job": job, "sha": merged, "reason": said}),
        )?;
        let msg = format!(
            "main is merged into {branch} ({}), but the merged result does not build: {said}; \
             fix it on the branch, re-verify, submit again",
            reconcile::short(&merged)
        );
        let mut r = integrate::rework(ait, repo, cfg, id, "broken-merge", &msg, false)?;
        r["kind"] = json!("refine");
        r["job"] = json!(job);
        return Ok(Ok(r));
    }
    // The builder's claim is released once it submits, so aiq records the
    // merge as the submitted commit's successor (integrate::submitted).
    let first = proof::submitted(&show).map(|s| s.sha).unwrap_or_default();
    let c = db::open()?;
    db::kv_set(
        &c,
        &repo.project,
        &format!("refined:{id}"),
        &format!("{first} {merged}"),
    )?;
    ait.note(
        id,
        &format!(
            "refine job {job} merged main into {branch} ({}){}",
            paths.join(", "),
            if wider.is_empty() {
                String::new()
            } else {
                format!(
                    "; it changed more than the conflict ({}), so it is reviewed again",
                    wider.join(", ")
                )
            }
        ),
    )?;
    let review = if wider.is_empty() {
        Value::Null
    } else {
        launch::add_review(ait, cfg, id, &show)?.0["issue"]["id"].clone()
    };
    events::append(
        repo,
        Some(id),
        "refine",
        "resolved",
        json!({"job": job, "sha": merged, "paths": paths, "outside": wider}),
    )?;
    Ok(Ok(
        json!({"issue": id, "kind": "refine", "job": job, "state": "refined",
        "sha": merged, "outside": wider, "review": review}),
    ))
}

/// What a refine job said about a merge that does not build: its
/// `BROKEN:` line, or the sentence where it says the build fails.
pub fn says_broken(text: &str) -> Option<String> {
    if let Some(l) = text.lines().find_map(|l| l.trim().strip_prefix("BROKEN:")) {
        return Some(crate::output::line(l.trim(), 300));
    }
    const SAYS: [&str; 10] = [
        "build fails",
        "build failed",
        "does not build",
        "doesn't build",
        "does not compile",
        "doesn't compile",
        "fails to build",
        "fails to compile",
        "build is broken",
        "build breaks",
    ];
    let low = text.to_lowercase();
    let at = SAYS.iter().filter_map(|p| low.find(p)).min()?;
    let start = low[..at].rfind(". ").map_or(0, |i| i + 2);
    let end = low[at..].find(". ").map_or(text.len(), |i| at + i + 1);
    Some(crate::output::line(text.get(start..end)?.trim(), 300))
}

#[cfg(test)]
mod tests {
    use super::{keeps_outside, says_broken};

    #[test]
    fn a_refine_job_that_saw_a_broken_build_is_heard() {
        // Job 68's words for APP-6-10 (2026-12-01).
        let said = "Three of the five files are resolved. The other two are not, and the build fails on a file outside the conflict regions. Details follow.";
        assert_eq!(
            says_broken(said).as_deref(),
            Some(
                "The other two are not, and the build fails on a file outside the conflict regions."
            )
        );
        assert_eq!(
            says_broken("Done.\nBROKEN: src/F.cs: CS1503 argument 5").as_deref(),
            Some("src/F.cs: CS1503 argument 5")
        );
        assert_eq!(
            says_broken("All conflicts resolved; the build passes."),
            None
        );
    }

    #[test]
    fn only_the_conflict_may_change() {
        let marked = "a\n<<<<<<< main\nx\n=======\ny\n>>>>>>> tip\nb\n";
        assert!(keeps_outside(marked, "a\nxy\nb\n"));
        assert!(keeps_outside(marked, "a\nb\n"));
        assert!(!keeps_outside(marked, "A\nxy\nb\n"));
        assert!(!keeps_outside(marked, "a\nxy\nb\nc\n"));
        assert!(keeps_outside(
            "<<<<<<< m\nx\n=======\ny\n>>>>>>> t\n",
            "z\n"
        ));
    }
}
