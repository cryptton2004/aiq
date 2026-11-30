//! `aiq tick` (one pass, then exit) and `aiq run` (a pass every
//! `tick_seconds`). A pass publishes what the queue can publish, closes
//! issues whose merges reached main, and integrates at most one reviewed
//! issue (one gate).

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
        integrate::pass(repo, cfg)?
    } else {
        Vec::new()
    };
    let main = crate::publish::main_sha(repo, cfg)?;
    Ok(json!({"main": main, "results": q["results"], "issues": issues}))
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
    t
}

fn empty(p: &Value) -> bool {
    let n = |k: &str| p[k].as_array().map(Vec::len).unwrap_or(0);
    n("results") == 0 && n("issues") == 0
}

pub fn cmd_tick(repo: &Repo, cfg: &Config) -> Result<Output> {
    let p = pass(repo, cfg)?;
    if empty(&p) {
        return Err(AiqError::new(
            "NOTHING_TO_DO",
            "the queue is empty and no issue is in review",
        ));
    }
    let t = text(&p);
    Ok(Output::new(p, t))
}

/// Runs a pass every `interval` seconds until stopped, or `ticks` times.
/// One `aiq run` per repository (an OS lock on `run.lock`).
pub fn cmd_run(
    repo: &Repo,
    cfg: &Config,
    interval: Option<&str>,
    ticks: Option<&str>,
    json_mode: bool,
) -> Result<Output> {
    let secs = match interval {
        Some(v) => v.parse::<u64>().map_err(|_| {
            AiqError::usage(format!("--interval {v} is not a whole number of seconds"))
        })?,
        None => cfg.number("tick_seconds", 60)?,
    };
    let max = match ticks {
        Some(v) => Some(
            v.parse::<u64>()
                .map_err(|_| AiqError::usage(format!("--ticks {v} is not a whole number")))?,
        ),
        None => None,
    };
    let _run = queue::file_lock(
        repo,
        "run.lock",
        "aiq run is already running for this repository",
    )?;
    let mut n = 0u64;
    loop {
        n += 1;
        let row = match pass(repo, cfg) {
            Ok(p) => p,
            Err(e) => e.to_json(),
        };
        let mut out = std::io::stdout().lock();
        if json_mode {
            let _ = writeln!(out, "{}", json!({"tick": n, "pass": row}));
        } else if row.get("error").is_some() {
            let _ = writeln!(
                out,
                "tick {n}: error: {}",
                row["error"]["message"].as_str().unwrap_or("")
            );
        } else if !empty(&row) {
            let _ = write!(out, "tick {n}:\n{}", text(&row));
        }
        let _ = out.flush();
        drop(out);
        if max.is_some_and(|m| n >= m) {
            break;
        }
        std::thread::sleep(Duration::from_secs(secs.max(1)));
    }
    // Every tick was printed as it ran; the last line only counts them.
    Ok(Output::new(json!({"ticks": n}), ""))
}
