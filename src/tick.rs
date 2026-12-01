//! `aiq tick` (one pass, then exit) and `aiq run` (a pass every
//! `tick_seconds`). A pass publishes what the queue can publish, closes
//! issues whose merges reached main, integrates the reviewed issues (up to
//! `batch_max` in one gate), and runs the gate canary when it is due.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::output::{Output, line};
use crate::{integrate, queue};
use serde_json::{Value, json};
use std::io::Write;
use std::time::Duration;

/// Integration runs when the repository has an ait tracker (its default
/// place, `<git-common-dir>/ait/tracker.db`) or an ait command is set.
fn has_tracker(repo: &Repo, cfg: &Config) -> bool {
    cfg.values.contains_key("ait") || repo.common_dir.join("ait").join("tracker.db").exists()
}

pub fn pass(repo: &Repo, cfg: &Config) -> Result<Value> {
    let q = queue::tick(repo, cfg)?;
    let issues = if has_tracker(repo, cfg) {
        let mut rows = integrate::pass(repo, cfg)?;
        let ait = crate::ait::Ait::new(repo, cfg)?;
        rows.extend(crate::claims::sweep(&ait, repo, cfg)?);
        rows
    } else {
        Vec::new()
    };
    let workers = if has_tracker(repo, cfg) {
        crate::trials::markers(repo, cfg)?;
        let _one = crate::share::dispatch_lock()?;
        crate::dispatch::pass(repo, cfg)?
    } else {
        Vec::new()
    };
    let canary = crate::canary::maybe(repo, cfg)?;
    let main = crate::publish::main_sha(repo, cfg)?;
    let mut out = json!({"main": main, "results": q["results"], "issues": issues});
    if !workers.is_empty() {
        out["workers"] = json!(workers);
    }
    if let Some(c) = canary {
        out["canary"] = c;
    }
    Ok(out)
}

fn text(p: &Value) -> String {
    let mut t = String::new();
    for r in p["results"].as_array().into_iter().flatten() {
        t.push_str(&format!(
            "{} {} {}",
            r["state"].as_str().unwrap_or(""),
            r["sha"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(10)
                .collect::<String>(),
            line(r["subject"].as_str().unwrap_or(""), 60)
        ));
        if let Some(reason) = r["reason"].as_str() {
            t.push_str(&format!(": {reason}"));
        }
        t.push('\n');
        for p in r["paths"].as_array().into_iter().flatten() {
            t.push_str(&format!(
                "  path: {}\n",
                line(p.as_str().unwrap_or(""), 200)
            ));
        }
    }
    for r in p["issues"].as_array().into_iter().flatten() {
        t.push_str(&format!(
            "{} {}",
            r["state"].as_str().unwrap_or(""),
            line(r["issue"].as_str().unwrap_or(""), 40)
        ));
        if let Some(reason) = r["reason"].as_str() {
            t.push_str(&format!(": {}", line(reason, 400)));
        }
        if let Some(m) = r["merge"].as_str() {
            t.push_str(&format!(
                " (merge {})",
                m.chars().take(10).collect::<String>()
            ));
        }
        t.push('\n');
        for c in r["cleanup"].as_array().into_iter().flatten() {
            t.push_str(&format!("  {}\n", line(c.as_str().unwrap_or(""), 300)));
        }
    }
    for w in p["workers"].as_array().into_iter().flatten() {
        t.push_str(&format!(
            "worker {} {}",
            w["state"].as_str().unwrap_or(""),
            line(w["issue"].as_str().unwrap_or(""), 40)
        ));
        if let Some(r) = w["reason"].as_str() {
            t.push_str(&format!(": {}", line(r, 300)));
        }
        t.push('\n');
    }
    if let Some(c) = p["canary"].as_object() {
        match c.get("reason").and_then(Value::as_str) {
            Some(r) => t.push_str(&format!("CANARY ALARM: {}\n", line(r, 300))),
            None => t.push_str("canary: the gate failed the known-bad commit, as it should\n"),
        }
    }
    t
}

fn empty(p: &Value) -> bool {
    let n = |k: &str| p[k].as_array().map(Vec::len).unwrap_or(0);
    let working = p["workers"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|w| !matches!(w["state"].as_str(), Some("idle" | "skipped" | "dropped")));
    n("results") == 0 && n("issues") == 0 && p["canary"].is_null() && !working
}

pub fn cmd_tick(repo: &Repo, cfg: &Config) -> Result<Output> {
    let p = pass(repo, cfg)?;
    if empty(&p) {
        let idle = p["workers"]
            .as_array()
            .and_then(|a| a.iter().find(|w| w["state"] == "idle"))
            .and_then(|w| w["reason"].as_str())
            .map(|r| format!("; workers: {r}"))
            .unwrap_or_default();
        // Work aiq will not build stays visible (agent-made ready issues).
        let skipped: String = p["workers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["state"] == "skipped")
            .map(|w| {
                format!(
                    "; skipped {}: {}",
                    w["issue"].as_str().unwrap_or(""),
                    w["reason"].as_str().unwrap_or("")
                )
            })
            .collect();
        return Err(AiqError::new(
            "NOTHING_TO_DO",
            format!("the queue is empty and no issue is in review{idle}{skipped}"),
        ));
    }
    let t = text(&p);
    Ok(Output::new(p, t))
}

/// One pass of one project in `aiq run`: printed as it ends, an event when
/// it fails, and the project's `last_tick`.
fn one(repo: &Repo, cfg: &Config, n: u64, json_mode: bool) {
    let now = crate::events::now_i64().to_string();
    let row = match pass(repo, cfg) {
        Ok(p) => p,
        Err(e) => {
            // aiq's own errors are events too (design §11).
            let _ = crate::events::append(
                repo,
                None,
                "error",
                "error",
                json!({"reason": e.message, "code": e.code}),
            );
            e.to_json()
        }
    };
    if let Ok(c) = crate::db::open() {
        let _ = crate::db::kv_set(&c, &repo.project, "last_tick", &now);
    }
    let mut out = std::io::stdout().lock();
    if json_mode {
        let _ = writeln!(
            out,
            "{}",
            json!({"tick": n, "project": repo.project, "pass": row})
        );
    } else if row.get("error").is_some() {
        let _ = writeln!(
            out,
            "tick {n} {}: error: {}",
            repo.project,
            row["error"]["message"].as_str().unwrap_or("")
        );
    } else if !empty(&row) {
        let _ = write!(out, "tick {n} {}:\n{}", repo.project, text(&row));
    }
    let _ = out.flush();
}

/// Runs a pass over every project every `interval` seconds until stopped,
/// or `ticks` times. One `aiq run` per machine: an OS lock on
/// `<AIQ_HOME>/run.lock`. Each tick also writes the heartbeat
/// (`<AIQ_HOME>/heartbeat` and each project's `last_tick`), so a stopped
/// run shows as stopped, never as silence (design §14.6).
pub fn cmd_run(
    projects: &[(Repo, Config)],
    interval: Option<&str>,
    ticks: Option<&str>,
    json_mode: bool,
) -> Result<Output> {
    let secs = match interval {
        Some(v) => v.parse::<u64>().map_err(|_| {
            AiqError::usage(format!("--interval {v} is not a whole number of seconds"))
        })?,
        None => match projects.first() {
            Some((_, cfg)) => cfg.number("tick_seconds", 60)?,
            None => 60,
        },
    };
    let max = match ticks {
        Some(v) => Some(
            v.parse::<u64>()
                .map_err(|_| AiqError::usage(format!("--ticks {v} is not a whole number")))?,
        ),
        None => None,
    };
    let home = crate::home::dir()?;
    // Where this exe lives now: an update renames it, then puts the new
    // one at this path.
    let exe = crate::update::current()?;
    let run = run_lock(&home)?;
    // An update made while no run was going needs no restart.
    let restart = crate::update::restart_file()?;
    let _ = std::fs::remove_file(&restart);
    let stop = std::sync::atomic::AtomicBool::new(false);
    // Each project ticks on its own thread (design §12), so one project's
    // 45-minute gate never holds up another's publishes or dispatch. Gates
    // that share a `gate_resources` name still wait for each other.
    let longest = std::sync::atomic::AtomicI64::new(0);
    let ticks = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        let mut threads = Vec::new();
        for (repo, cfg) in projects {
            let (longest, ticks, stop) = (&longest, &ticks, &stop);
            threads.push(s.spawn(move || {
                let mut n = 0u64;
                loop {
                    n += 1;
                    let began = crate::events::now_i64();
                    one(repo, cfg, n, json_mode);
                    longest.fetch_max(
                        crate::events::now_i64() - began,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    ticks.fetch_max(n, std::sync::atomic::Ordering::Relaxed);
                    if max.is_some_and(|m| n >= m) {
                        break;
                    }
                    // Sleep in slices, so an update's restart waits only
                    // for the tick that is running, not for the next one.
                    let wake = std::time::Instant::now() + Duration::from_secs(secs.max(1));
                    while std::time::Instant::now() < wake
                        && !stop.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    if stop.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                }
            }));
        }
        // The heartbeat and the samples, from this thread.
        let mut next_beat = std::time::Instant::now();
        loop {
            if std::time::Instant::now() >= next_beat {
                let now = crate::events::now_i64().to_string();
                let _ = std::fs::write(home.join("heartbeat"), &now);
                let ms = longest.swap(0, std::sync::atomic::Ordering::Relaxed);
                let _ = crate::telemetry::sample(projects, ms);
                next_beat = std::time::Instant::now() + Duration::from_secs(secs.clamp(1, 60));
            }
            if restart.exists() {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if threads.iter().all(|t| t.is_finished()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    if stop.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = std::fs::remove_file(&restart);
        drop(run);
        return restart_run(&exe);
    }
    let n = ticks.load(std::sync::atomic::Ordering::Relaxed);
    // Every tick was printed as it ran; the last line only counts them.
    Ok(Output::new(json!({"ticks": n}), ""))
}

/// Takes the machine's run lock. A run that an update restarted waits for
/// the one it replaces to let go (it may still be finishing its tick).
fn run_lock(home: &std::path::Path) -> Result<queue::Lock> {
    let busy = "aiq run is already running on this machine";
    let path = home.join("run.lock");
    let tries = if std::env::var_os("AIQ_RUN_WAIT").is_some() {
        300
    } else {
        1
    };
    let mut last = None;
    for _ in 0..tries {
        match queue::lock_at(&path, busy) {
            Ok(l) => return Ok(l),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(last.unwrap_or_else(|| AiqError::new("BUSY", busy)))
}

/// After an update: runs `aiq run` again, with the same arguments, on the
/// exe that is now installed, and stays as its parent until it ends, so a
/// scheduled task or terminal that started this run keeps seeing it.
fn restart_run(exe: &std::path::Path) -> Result<Output> {
    let status = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env("AIQ_RUN_WAIT", "1")
        .stdin(std::process::Stdio::null())
        .status()?;
    std::process::exit(status.code().unwrap_or(1));
}
