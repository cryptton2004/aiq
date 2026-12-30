//! The host's side of work that runs on an agent.
//!
//! - **Engine jobs.** The host still starts `aiq worker <job>` for a job it
//!   placed on an agent; that process hands the job over as a task and
//!   waits for its result, so everything that watches a worker's process
//!   (collect, recovery, updates, the dashboard's Stop) works unchanged.
//!   The agent's log and files land in the job's own folder here, and its
//!   commits on the task branch.
//! - **Gate steps.** A gate placed on an agent waits here, in the tick, as
//!   a local gate would; the gate-resource locks stay with the host.
//!
//! An agent that stops answering loses the work: the job ends as an aiq
//! error (uncharged, resumed as usual), the gate as an error retried on the
//! next tick.

use crate::error::{AiqError, Result};
use crate::events::now_i64;
use crate::gate::Ran;
use crate::machines;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How the reason of a job begins whose agent lost it.
pub const LOST: &str = "agent lost: ";

/// How a wait for a task ended.
enum Waited {
    Done(Value),
    /// Why it was given up on.
    Lost(String),
}

/// Waits for task `id` on `machine`; gives up after `limit_ms`, when the
/// agent stops answering, or when `stop()` says so (then the agent is told
/// to stop too).
fn wait(id: &str, machine: &str, limit_ms: i64, stop: &dyn Fn() -> bool) -> Result<Waited> {
    let began = now_i64();
    loop {
        let Some(t) = machines::task(id)? else {
            return Ok(Waited::Lost("the task was forgotten".into()));
        };
        match t["state"].as_str() {
            Some("done") => return Ok(Waited::Done(t["result"].clone())),
            Some("cancelled") => return Ok(Waited::Lost("the task was cancelled".into())),
            _ => {}
        }
        if stop() && t["stop"] != true {
            machines::task_update(id, |t| {
                t["stop"] = json!(true);
                true
            })?;
        }
        let now = now_i64();
        let seen = machines::agent(machine)?
            .and_then(|m| m["seen"].as_i64())
            .unwrap_or(0);
        let lost = if now - seen > machines::lost_ms() {
            Some(format!(
                "the agent {machine} stopped answering (a crash, a reboot or the network)"
            ))
        } else if now - began > limit_ms {
            Some(format!("no answer from the agent {machine} in time"))
        } else {
            None
        };
        if let Some(why) = lost {
            // A result that came first wins: the next turn reads it.
            if give_up(id, &why)? {
                return Ok(Waited::Lost(why));
            }
            continue;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Cancels a task that has no result yet; false when it has one.
fn give_up(id: &str, why: &str) -> Result<bool> {
    let mut gone = true;
    machines::task_update(id, |t| {
        gone = t["state"] != "done";
        if gone {
            t["state"] = json!("cancelled");
            t["why"] = json!(why);
        }
        gone
    })?;
    Ok(gone)
}

/// Whether the engine of a job placed on an agent still runs there although
/// this PC's worker for it is gone: it is told to stop, and waited for
/// while its agent answers.
pub fn still_runs(d: &Value) -> Result<bool> {
    let (Some(machine), Some(id)) = (d["machine"].as_str(), d["task"].as_str()) else {
        return Ok(false);
    };
    let Some(t) = machines::task(id)? else {
        return Ok(false);
    };
    let seen = machines::agent(machine)?
        .and_then(|m| m["seen"].as_i64())
        .unwrap_or(0);
    let answers = now_i64() - seen <= machines::lost_ms();
    if t["state"] == "running" && answers {
        if t["stop"] != true {
            machines::task_update(id, |t| {
                t["stop"] = json!(true);
                true
            })?;
        }
        return Ok(true);
    }
    if matches!(t["state"].as_str(), Some("waiting" | "running")) {
        give_up(id, "the worker that waited for it is gone")?;
    }
    Ok(false)
}

fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    crate::git::run(dir, args)
        .ok()
        .filter(|r| r.ok)
        .map(|r| r.out())
}

/// An engine job placed on `machine` (`data.machine`): what the local
/// worker reports, as if it had run the engine itself.
pub fn job(job: i64, d: &Value, machine: &str) -> Result<(Option<i32>, String, Option<i64>)> {
    let c = crate::db::open()?;
    let (project, kind): (String, String) = c
        .query_row("SELECT project, kind FROM jobs WHERE id = ?1", [job], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|e| AiqError::new("DB", e.to_string()))?;
    drop(c);
    let dir = PathBuf::from(d["dir"].as_str().unwrap_or("."));
    let log = PathBuf::from(d["log"].as_str().unwrap_or(""));
    let logs = log.parent().map(Path::to_path_buf).unwrap_or_default();
    let brief = std::fs::read_to_string(d["brief"].as_str().unwrap_or(""))?;
    let common = git_out(
        &dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok_or_else(|| AiqError::git(format!("{} is not a git worktree", dir.display())))?;
    let root = Path::new(&common)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let branch = git_out(&dir, &["symbolic-ref", "-q", "--short", "HEAD"]);
    let tip = git_out(&dir, &["rev-parse", "HEAD"]).unwrap_or_default();
    let spec = json!({
        "job": job, "kind": kind, "words": d["words"], "env": d["env"], "brief": brief,
        "timeout_min": d["timeout_min"], "stall_min": d["stall_min"], "budget": d["budget"],
        "ceiling": d["ceiling"], "ceiling_from": d["ceiling_from"],
        "stuck_tokens": d["stuck_tokens"], "brief_room": d["brief_room"], "cpu": d["cpu"],
        "dir": dir, "logs": logs, "root": root, "branch": branch, "tip": tip,
        "out_dir": logs, "pack": pack_files(&logs.join("pack")),
    });
    let id = machines::task_new(machine, &project, "job", spec)?;
    let _ = crate::db::open().and_then(|c| {
        c.execute(
            "UPDATE jobs SET data = json_set(data, '$.task', ?1) WHERE id = ?2",
            rusqlite::params![id, job],
        )
        .map_err(|e| AiqError::new("DB", e.to_string()))
    });
    let minute = i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000);
    let limit = (d["timeout_min"].as_i64().unwrap_or(150) + 10) * minute;
    let stop_file = PathBuf::from(crate::controls::stop_file(&log.to_string_lossy()));
    let r = match wait(&id, machine, limit, &|| stop_file.exists())? {
        Waited::Lost(why) => return Ok((None, format!("{LOST}{why}"), None)),
        Waited::Done(r) => r,
    };
    let code = r["code"].as_i64().and_then(|c| i32::try_from(c).ok());
    let why = r["why"].as_str().unwrap_or("").to_string();
    let boot = r["boot"].as_i64();
    if let (Some(b), true) = (&branch, r["bundle"] == true) {
        let file = logs.join("result.bundle");
        let back = crate::sync::take_back(&root, &dir, b, &file, job);
        let _ = std::fs::remove_file(&file);
        if let Err(e) = back {
            return Ok((
                None,
                format!(
                    "could not take the commits back from {machine}: {}",
                    e.message
                ),
                boot,
            ));
        }
    }
    Ok((code, why, boot))
}

/// The job's pack (the folder copied for it), as relative name and text,
/// so the agent can put it in place.
fn pack_files(dir: &Path) -> Value {
    fn walk(dir: &Path, rel: &str, out: &mut serde_json::Map<String, Value>) {
        let Ok(list) = std::fs::read_dir(dir.join(rel)) else {
            return;
        };
        for e in list.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let r = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                walk(dir, &r, out);
            } else if let Ok(b) = std::fs::read(e.path()) {
                out.insert(r, json!(String::from_utf8_lossy(&b)));
            }
        }
    }
    let mut out = serde_json::Map::new();
    walk(dir, "", &mut out);
    Value::Object(out)
}

/// The gate step `key` (`gate`, `evidence_check` or `holdout`) on
/// `machine`, on commit `merge`; its log and results land in `dir`.
pub fn check(
    repo: &crate::config::Repo,
    cfg: &crate::config::Config,
    machine: &str,
    key: &str,
    merge: &str,
    dir: &Path,
    env: &[(&str, String)],
) -> Result<Option<Ran>> {
    let Some(line) = cfg.values.get(key) else {
        return Ok(None);
    };
    let minutes = cfg.num("gate_timeout_minutes")?;
    let spec = json!({
        "key": key, "line": line, "commit": merge, "root": repo.root,
        "env": env.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
        "timeout_min": minutes, "out_dir": dir, "drop": cfg.get("worker_env_drop", ""),
    });
    let _ = std::fs::remove_file(dir.join("results").join(crate::gate::TIMES));
    let _ = std::fs::remove_file(dir.join("results").join(crate::gate::RETRIED));
    let id = machines::task_new(machine, &repo.project, "check", spec)?;
    let limit = i64::try_from((minutes + 10) * 60_000).unwrap_or(i64::MAX / 2);
    let r = match wait(&id, machine, limit, &|| false)? {
        Waited::Lost(why) => {
            return Err(AiqError::new(
                "AGENT_LOST",
                format!("{key} on {machine}: {why}; it runs again on the next tick"),
            )
            .retryable());
        }
        Waited::Done(r) => r,
    };
    if let Some(e) = r["error"].as_str() {
        return Err(AiqError::new(
            "AGENT_FAILED",
            format!("{key} on {machine} could not run: {e}"),
        )
        .retryable());
    }
    let (passed, failed, times, retried) = crate::gate::results(&dir.join("results"));
    let code = r["code"].as_i64().and_then(|c| i32::try_from(c).ok());
    let log = dir.join(format!("{key}.log"));
    // An agent older than `hung` in its answer: the line aiq writes at the
    // end of a hung gate's log says so.
    let hung = code.is_none()
        && r["hung"].as_bool().unwrap_or_else(|| {
            std::fs::read_to_string(&log).is_ok_and(|l| l.contains(crate::gate::HUNG))
        });
    let steps = if key == "gate" {
        crate::gate_steps::kept(dir)
    } else {
        Value::Null
    };
    Ok(Some(Ran {
        steps,
        code,
        hung,
        seconds: r["seconds"].as_u64().unwrap_or(0),
        passed,
        failed,
        times,
        retried,
        log,
    }))
}
