//! A job's own preparation, run by `aiq worker` before its engine starts:
//! the tick only decides, claims and records (a checkout of a large tree
//! held every project's tick for minutes while a gate ran, 2026-12-18).
//!
//! `data.prepare` names what to make: `worktree` (`{root, dir, at,
//! branch?, main?}`), `brief` (`verify`: the review brief, which reads the
//! checkout) and `scratch` (the worktree goes once the engine has ended).

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::git;
use rusqlite::params;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// The spec of a worktree for the worker to make: a detached checkout of
/// `at`, made anew.
pub fn detached(repo: &Repo, dir: &Path, at: &str) -> Value {
    json!({"root": repo.root, "dir": dir, "at": at})
}

/// The spec of a task worktree on `branch` (made from `main` if new).
pub fn task(repo: &Repo, dir: &Path, branch: &str, main: &str) -> Value {
    json!({"root": repo.root, "dir": dir, "branch": branch, "main": main})
}

/// What the worker needs to load the project as the tick saw it.
pub fn project(repo: &Repo, cfg: &Config) -> Value {
    json!({"common_dir": repo.common_dir, "root": repo.root, "name": repo.name,
        "project": repo.project, "ait": repo.ait, "values": cfg.values, "file": cfg.file})
}

fn load(v: &Value) -> Result<(Repo, Config)> {
    let path = |k: &str| PathBuf::from(v[k].as_str().unwrap_or(""));
    let repo = Repo {
        common_dir: path("common_dir"),
        root: path("root"),
        name: v["name"].as_str().unwrap_or("").to_string(),
        project: v["project"].as_str().unwrap_or("").to_string(),
        ait: v["ait"].as_str().map(PathBuf::from),
    };
    let values = serde_json::from_value(v["values"].clone()).unwrap_or_default();
    let cfg = Config::from_values(values, v["file"].as_str().map(PathBuf::from))?;
    Ok((repo, cfg))
}

/// Makes the worktree `w` names. A task worktree that exists is kept.
fn worktree(w: &Value) -> Result<()> {
    let root = PathBuf::from(w["root"].as_str().unwrap_or("."));
    let dir = PathBuf::from(w["dir"].as_str().unwrap_or(""));
    crate::lease::free(&dir)?;
    if let Some(branch) = w["branch"].as_str() {
        let main = w["main"].as_str().unwrap_or("main");
        task_worktree_at(&root, &dir, branch, main)?;
        return Ok(());
    }
    let at = w["at"].as_str().unwrap_or("");
    remove(&root, &dir);
    let d = dir.to_string_lossy().to_string();
    git::ok(&root, &["worktree", "add", "-q", "-f", "--detach", &d, at])?;
    Ok(())
}

/// Removes a scratch worktree (and its record), if it is there.
pub fn remove(root: &Path, dir: &Path) {
    if dir.as_os_str().is_empty() || !dir.exists() {
        return;
    }
    let d = dir.to_string_lossy().to_string();
    let _ = git::run(root, &["worktree", "remove", "--force", &d]);
    let _ = git::run(root, &["worktree", "prune"]);
}

/// Prepares job `job` (`d` its data) and returns its data as the engine
/// then needs it. A job with no `prepare` was made ready by the tick.
pub fn run(job: i64, d: &Value) -> Result<Value> {
    let p = &d["prepare"];
    if !p.is_object() {
        return Ok(d.clone());
    }
    let mut stamps = Map::new();
    if p["worktree"].is_object() {
        worktree(&p["worktree"])?;
    }
    if p["brief"] == "verify" {
        let (repo, cfg) = load(&p["project"])?;
        let (unshown, supplied) = crate::review::write_brief(&repo, &cfg, d)?;
        stamps.insert("unshown".into(), json!(unshown));
        stamps.insert("supplied".into(), json!(supplied));
    }
    let mut out = d.clone();
    for (k, v) in &stamps {
        out[k] = v.clone();
    }
    out["prepared"] = json!(true);
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET data = json_patch(data, ?1) WHERE id = ?2",
        params![Value::Object(stamps).to_string(), job],
    )
    .db()?;
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.prepared', json('true')) WHERE id = ?1",
        params![job],
    )
    .db()?;
    Ok(out)
}

/// After the engine: a scratch worktree goes, so the tick that collects
/// the job spends no git on it.
pub fn after(d: &Value) {
    let p = &d["prepare"];
    if p["scratch"] == true {
        let root = PathBuf::from(p["worktree"]["root"].as_str().unwrap_or(""));
        remove(&root, Path::new(d["dir"].as_str().unwrap_or("")));
    }
}

/// [`run`] for `aiq worker` (`data`, the job's data as stored). A failure
/// is kept on the job (`prepare_error`) and ends the worker without a
/// verdict: the job is found gone and counts as lost to aiq, never charged.
pub fn for_worker(job: i64, data: &str) -> Result<Value> {
    run(job, &serde_json::from_str(data).unwrap_or(Value::Null)).inspect_err(|e| {
        let _ = failed(job, e);
    })
}

fn failed(job: i64, e: &AiqError) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.prepare_error', ?1) WHERE id = ?2",
        params![format!("could not prepare the job: {}", e.message), job],
    )
    .db()?;
    Ok(())
}

/// `<worktrees>/task-<ID>` on `branch` (made from main if it is new).
pub fn task_worktree(repo: &Repo, cfg: &Config, id: &str, branch: &str) -> Result<PathBuf> {
    let (dir, make) = task_dir(repo, cfg, id, branch)?;
    if make {
        task_worktree_at(&repo.root, &dir, branch, &repo.main_ref(cfg))?;
    }
    Ok(dir)
}

/// Where `id`'s task worktree is, and whether it must still be made: the
/// branch may be checked out elsewhere (a worker's own folder).
pub fn task_dir(repo: &Repo, cfg: &Config, id: &str, branch: &str) -> Result<(PathBuf, bool)> {
    let dir = repo.worktrees_dir(cfg).join(format!("task-{id}"));
    let full = format!("refs/heads/{branch}");
    let want = std::fs::canonicalize(&dir).ok();
    let list = git::worktrees(&repo.root)?;
    if want.is_some()
        && list
            .iter()
            .any(|w| std::fs::canonicalize(&w.path).ok() == want)
    {
        return Ok((dir, false));
    }
    match list
        .into_iter()
        .find(|w| w.branch.as_deref() == Some(full.as_str()))
    {
        Some(w) => Ok((w.path, false)),
        None => Ok((dir, true)),
    }
}

/// Makes the task worktree `dir` on `branch` (from `main` if the branch is
/// new), unless it is already one.
pub fn task_worktree_at(root: &Path, dir: &Path, branch: &str, main: &str) -> Result<()> {
    let want = std::fs::canonicalize(dir).ok();
    if want.is_some()
        && git::worktrees(root)?
            .iter()
            .any(|w| std::fs::canonicalize(&w.path).ok() == want)
    {
        return Ok(());
    }
    let d = dir.to_string_lossy().to_string();
    if git::commit(root, &format!("refs/heads/{branch}"))?.is_some() {
        git::ok(root, &["worktree", "add", "-q", &d, branch])?;
    } else {
        git::ok(root, &["worktree", "add", "-q", "-b", branch, &d, main])?;
    }
    Ok(())
}
