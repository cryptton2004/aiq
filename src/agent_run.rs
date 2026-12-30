//! Running one task on an agent, in this PC's own clone of the project.
//!
//! - **job**: an engine job. The commits it needs come from the host as a
//!   bundle; its worktree is made in this clone's worktree folder (on the
//!   task branch, or detached for a review); the host's paths in its
//!   command, environment and brief become this PC's. The engine runs under
//!   the same watchdog as on the host. Then its log and the files it wrote
//!   go back, and so do its new commits on the task branch.
//! - **check**: a gate step on one commit, in this clone's gate worktree;
//!   its log and results go back.
//!
//! Each task has its own folder, `AIQ_HOME/agent/<task>`.

use crate::client::Host;
use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::git;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub fn folder(id: &str) -> Result<PathBuf> {
    let d = crate::home::dir()?.join("agent").join(id);
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// Runs task `t` and reports its result to the host (an error is reported
/// too, so the host never waits for nothing).
pub fn run(host: &Host, t: &Value) {
    let id = t["id"].as_str().unwrap_or("");
    let result = match t["kind"].as_str() {
        Some("job") => job(host, t),
        Some("check") => check(host, t),
        _ => Err(AiqError::usage("unknown task kind")),
    };
    let body = match result {
        Ok(v) => v,
        Err(e) => {
            crate::console::say(
                crate::console::Tone::Bad,
                &format!("aiq agent: task {id} failed: {}", e.message),
            );
            json!({"code": null, "why": format!("the agent could not run it: {}", e.message),
                   "error": e.message})
        }
    };
    for _ in 0..5 {
        if host
            .json("POST", &format!("/agent/done/{id}"), &body)
            .is_ok()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
    }
    if let Ok(d) = folder(id) {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// This PC's clone of `project` and its config.
fn local(project: &str) -> Result<(Repo, Config)> {
    let p = crate::home::projects()?
        .into_iter()
        .find(|p| p.name == project)
        .ok_or_else(|| {
            AiqError::new("NOT_FOUND", format!("no project '{project}' on this PC"))
                .next(format!("aiq project add <clone> --name {project}"))
        })?;
    let repo = Repo::discover(&p.path)?;
    let cfg = Config::load(&repo, None)?;
    Ok((repo, cfg))
}

/// Brings the task's commit into the clone; returns it.
fn fetch(host: &Host, repo: &Repo, id: &str, want: &str, dir: &Path) -> Result<()> {
    if git::commit(&repo.root, want)?.is_some() {
        return Ok(());
    }
    let haves = crate::sync::haves(&repo.root)?.join(",");
    let a = host.send("GET", &format!("/agent/bundle/{id}?have={haves}"), &[])?;
    if a.code != 200 {
        return Err(crate::client::refused(&a, "/agent/bundle"));
    }
    if a.body.is_empty() {
        return Err(AiqError::git(format!(
            "the host sent no commits for {want}"
        )));
    }
    let file = dir.join("in.bundle");
    std::fs::write(&file, &a.body)?;
    crate::sync::fetch_one(&repo.root, &file, "refs/aiq/host/last")?;
    let _ = std::fs::remove_file(&file);
    Ok(())
}

/// A worktree at `dir` on `commit`: on `branch` (made or moved there), or
/// detached. What a previous task left in it is discarded.
fn worktree(repo: &Repo, dir: &Path, branch: Option<&str>, commit: &str) -> Result<()> {
    let d = dir.to_string_lossy().to_string();
    let want = std::fs::canonicalize(dir).ok();
    let exists = want.is_some()
        && git::worktrees(&repo.root)?
            .iter()
            .any(|w| std::fs::canonicalize(&w.path).ok() == want);
    if exists {
        match branch {
            Some(b) => git::ok(dir, &["checkout", "-q", "--force", "-B", b, commit])?,
            None => git::ok(dir, &["checkout", "-q", "--force", "--detach", commit])?,
        };
        git::ok(dir, &["clean", "-ffd", "-q"])?;
        return Ok(());
    }
    if dir.exists() {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "{} exists and is not a worktree of {}",
                d,
                repo.root.display()
            ),
        ));
    }
    match branch {
        Some(b) => git::ok(
            &repo.root,
            &["worktree", "add", "-q", "-f", "-B", b, &d, commit],
        )?,
        None => git::ok(
            &repo.root,
            &["worktree", "add", "-q", "-f", "--detach", &d, commit],
        )?,
    };
    Ok(())
}

/// Host paths in a string, made this PC's (longest first).
fn map(s: &str, pairs: &[(String, String)]) -> String {
    let mut out = s.to_string();
    for (from, to) in pairs {
        if !from.is_empty() {
            out = out.replace(from.as_str(), to);
        }
    }
    out
}

fn pairs(list: &[(&Value, &Path)]) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = list
        .iter()
        .filter_map(|(from, to)| {
            from.as_str()
                .map(|f| (f.to_string(), to.to_string_lossy().to_string()))
        })
        .collect();
    v.sort_by_key(|(f, _)| std::cmp::Reverse(f.len()));
    v
}

/// Sends every file of `dir` (but those in `skip`) to the task's folder on
/// the host, under its relative name.
fn upload(host: &Host, id: &str, dir: &Path, rel: &str, skip: &[&str]) -> Result<()> {
    for e in std::fs::read_dir(dir.join(rel))? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        let r = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if skip.contains(&r.as_str()) {
            continue;
        }
        if e.file_type()?.is_dir() {
            upload(host, id, dir, &r, skip)?;
        } else if crate::agent_host::safe_rel(&r).is_some() {
            let bytes = std::fs::read(e.path())?;
            let a = host.send("POST", &format!("/agent/file/{id}?name={r}"), &bytes)?;
            if a.code != 200 {
                return Err(crate::client::refused(&a, "/agent/file"));
            }
        }
    }
    Ok(())
}

fn job(host: &Host, t: &Value) -> Result<Value> {
    let id = t["id"].as_str().unwrap_or("");
    let spec = &t["spec"];
    let (repo, cfg) = local(t["project"].as_str().unwrap_or(""))?;
    let here = folder(id)?;
    let tip = spec["tip"].as_str().unwrap_or("");
    fetch(host, &repo, id, tip, &here)?;
    let host_dir = PathBuf::from(spec["dir"].as_str().unwrap_or(""));
    let name = host_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| format!("job-{id}"));
    let dir = repo.worktrees_dir(&cfg).join(name);
    if let Some(p) = dir.parent() {
        std::fs::create_dir_all(p)?;
    }
    let branch = spec["branch"].as_str();
    crate::lease::free(&dir)?;
    worktree(&repo, &dir, branch, tip)?;
    let pairs = pairs(&[
        (&spec["logs"], here.as_path()),
        (&spec["dir"], dir.as_path()),
        (&spec["root"], repo.root.as_path()),
    ]);
    for (rel, text) in spec["pack"].as_object().into_iter().flatten() {
        if let (Some(r), Some(text)) = (crate::agent_host::safe_rel(rel), text.as_str()) {
            let to = here.join("pack").join(r);
            if let Some(p) = to.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::write(to, text)?;
        }
    }
    let ait = crate::ait::resolve(&repo, &cfg)?.0;
    let ait_line = ait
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
    let words: Vec<Value> = spec["words"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|w| json!(map(w, &pairs)))
        .collect();
    let env: Vec<Value> = spec["env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p[0].as_str()?, p[1].as_str()?)))
        .map(|(k, v)| {
            if k == "AIQ_AIT" {
                json!([k, ait_line])
            } else {
                json!([k, map(v, &pairs)])
            }
        })
        .collect();
    let brief = here.join("brief.md");
    std::fs::write(&brief, map(spec["brief"].as_str().unwrap_or(""), &pairs))?;
    let log = here.join("engine.log");
    let d = json!({
        "words": words, "dir": dir, "env": env, "brief": brief, "log": log,
        "timeout_min": spec["timeout_min"], "stall_min": spec["stall_min"],
        "tool_stall_min": cfg.num("stall_tool_minutes")?, "budget": spec["budget"],
        "ceiling": spec["ceiling"], "ceiling_from": spec["ceiling_from"],
        "stuck_tokens": spec["stuck_tokens"],
        "brief_room": spec["brief_room"], "cpu": spec["cpu"],
    });
    // The brief as this PC has it (its paths may be longer) must fit too.
    let ran = match crate::context::unfit(&d) {
        Some(why) => Ok((None, why, None)),
        None => crate::worker::run(&d),
    };
    let (code, why, boot) = match ran {
        Ok(r) => r,
        Err(e) => (
            None,
            format!("could not run the engine: {}", e.message),
            None,
        ),
    };
    upload(host, id, &here, "", &["brief.md", "pack", "in.bundle"])?;
    let mut bundle = false;
    if let Some(b) = branch {
        let now = git::ok(&dir, &["rev-parse", "HEAD"])?;
        if now != tip {
            let file = here.join("result.bundle");
            let f = file.to_string_lossy().to_string();
            git::ok(
                &repo.root,
                &[
                    "bundle",
                    "create",
                    "-q",
                    &f,
                    &format!("refs/heads/{b}"),
                    &format!("^{tip}"),
                ],
            )?;
            let bytes = std::fs::read(&file)?;
            let a = host.send(
                "POST",
                &format!("/agent/file/{id}?name=result.bundle"),
                &bytes,
            )?;
            if a.code != 200 {
                return Err(crate::client::refused(&a, "/agent/file"));
            }
            bundle = true;
        }
    }
    if branch.is_none() {
        // A review's (or a planner's) detached worktree is not kept here.
        crate::review::remove_worktree(&repo, &dir);
    }
    Ok(json!({"code": code, "why": why, "boot": boot, "bundle": bundle}))
}

fn check(host: &Host, t: &Value) -> Result<Value> {
    let id = t["id"].as_str().unwrap_or("");
    let spec = &t["spec"];
    let (repo, mut cfg) = local(t["project"].as_str().unwrap_or(""))?;
    let here = folder(id)?;
    let commit = spec["commit"].as_str().unwrap_or("");
    fetch(host, &repo, id, commit, &here)?;
    let wt = repo.gate_worktree(&cfg);
    if let Some(p) = wt.parent() {
        std::fs::create_dir_all(p)?;
    }
    crate::lease::free(&wt)?;
    worktree(&repo, &wt, None, commit)?;
    let key = spec["key"].as_str().unwrap_or("gate").to_string();
    cfg.values
        .insert(key.clone(), spec["line"].as_str().unwrap_or("").to_string());
    let drop = spec["drop"].as_str().unwrap_or("").to_string();
    cfg.values.insert("worker_env_drop".into(), drop);
    cfg.values.insert(
        "gate_timeout_minutes".into(),
        spec["timeout_min"].as_u64().unwrap_or(45).to_string(),
    );
    std::fs::create_dir_all(here.join("results"))?;
    let env: Vec<(String, String)> = spec["env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p[0].as_str()?.to_string(), p[1].as_str()?.to_string())))
        .collect();
    let env: Vec<(&str, String)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let ran = crate::gate::run(&repo, &cfg, &key, &wt, &here, &env, &mut |_| Ok(()))?
        .ok_or_else(|| AiqError::config(format!("no {key} command")))?;
    upload(host, id, &here, "", &["in.bundle"])?;
    Ok(json!({"code": ran.code, "seconds": ran.seconds, "hung": ran.hung}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_paths_become_this_pcs_longest_first() {
        let logs = json!("E:\\aiq\\logs\\demo\\7");
        let dir = json!("E:\\w\\demo.worktrees\\task-APP-1-01");
        let root = json!("E:\\w\\demo");
        let p = pairs(&[
            (&logs, Path::new("C:\\a\\agent\\t1")),
            (&dir, Path::new("C:\\c\\demo.worktrees\\task-APP-1-01")),
            (&root, Path::new("C:\\c\\demo")),
        ]);
        assert_eq!(
            map("--pack E:\\aiq\\logs\\demo\\7\\pack", &p),
            "--pack C:\\a\\agent\\t1\\pack"
        );
        assert_eq!(map("cd E:\\w\\demo\\src", &p), "cd C:\\c\\demo\\src");
        assert_eq!(
            map("E:\\w\\demo.worktrees\\task-APP-1-01\\x", &p),
            "C:\\c\\demo.worktrees\\task-APP-1-01\\x"
        );
    }
}
