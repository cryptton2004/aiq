//! `aiq`: the merge queue (and, in later slices, the worker dispatcher) for
//! an ait-tracked repository. See docs/COMMANDS.md.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod args;
mod config;
mod error;
mod git;
mod install;
mod output;
mod publish;
mod queue;
mod status;

use args::Args;
use config::{Config, Repo};
use error::{AiqError, Result};
use output::{Output, line};
use publish::Verdict;
use serde_json::json;
use std::path::PathBuf;

const HELP: &str = "aiq: merge queue for an ait-tracked repository

Usage: aiq <command> [options] [--json] [--repo <path>] [--config <file>]

Commands:
  install        check the config and add the gate worktree
  status         main, the owner's checkout, the gate worktree and the queue
  land <rev>     queue a commit (a fast-forward of main) and try to publish it
  tick           one pass: publish every queued commit that can go now
  version        print the version

Exit codes: 0 ok, 1 error, 2 usage/config, 3 not found, 4 refused,
5 busy, 6 nothing to do, 7 check failed. See docs/COMMANDS.md.";

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let json_mode = raw.iter().take_while(|a| *a != "--").any(|a| a == "--json");
    let code = match run(&raw) {
        Ok(out) => {
            out.print(json_mode);
            out.exit
        }
        Err(e) => {
            e.print(json_mode);
            e.exit_code()
        }
    };
    std::process::exit(code);
}

fn run(raw: &[String]) -> Result<Output> {
    let a = Args::parse(raw)?;
    if a.command.is_empty() || a.command == "help" || a.flag("help") {
        return Ok(Output::new(json!({"help": HELP}), HELP));
    }
    if a.command == "version" {
        a.allow(&[])?;
        let v = env!("CARGO_PKG_VERSION");
        return Ok(Output::new(json!({"version": v}), format!("aiq {v}")));
    }
    let start = match a.opt("repo") {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir()?,
    };
    let repo = Repo::discover(&start)?;
    let cfg = Config::load(&repo, a.opt("config"))?;
    match a.command.as_str() {
        "install" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            install::cmd_install(&repo, &cfg)
        }
        "status" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            status::cmd_status(&repo, &cfg)
        }
        "land" => {
            a.allow(&[])?;
            let rev = a.exactly(1, "one revision: aiq land <rev>")?[0].clone();
            cmd_land(&repo, &cfg, &rev)
        }
        "tick" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            cmd_tick(&repo, &cfg)
        }
        other => Err(AiqError::usage(format!("unknown command '{other}'")).next("aiq help")),
    }
}

fn cmd_land(repo: &Repo, cfg: &Config, rev: &str) -> Result<Output> {
    let sha = git::commit(&repo.root, rev)?
        .ok_or_else(|| AiqError::new("NOT_FOUND", format!("'{rev}' is not a commit")))?;
    let c = publish::check(repo, cfg, &sha)?;
    match &c.verdict {
        Verdict::Done => {
            return Err(AiqError::new(
                "NOTHING_TO_DO",
                format!(
                    "{} is already on {}",
                    &sha[..10.min(sha.len())],
                    cfg.main_branch
                ),
            ));
        }
        Verdict::Stale { reason } => {
            return Err(
                AiqError::new("NOT_FAST_FORWARD", format!("cannot land {rev}: {reason}")).next(
                    format!("rebase it onto {} and land it again", cfg.main_branch),
                ),
            );
        }
        _ => {}
    }
    let (entry, queued) = {
        let _lock = queue::lock(repo)?;
        queue::add(repo, &sha)?
    };
    let pass = queue::tick(repo, cfg)?;
    let row = pass["results"]
        .as_array()
        .and_then(|rs| rs.iter().find(|r| r["sha"] == entry.sha))
        .cloned()
        .unwrap_or_else(|| json!({"sha": sha, "state": "queued"}));
    let state = row["state"].as_str().unwrap_or("queued").to_string();
    let mut text = match state.as_str() {
        "published" | "done" => format!(
            "published {} to {}",
            &sha[..10.min(sha.len())],
            cfg.main_branch
        ),
        "held" => {
            let mut t = format!(
                "held {}: {}",
                &sha[..10.min(sha.len())],
                row["reason"].as_str().unwrap_or("")
            );
            for p in row["paths"].as_array().into_iter().flatten() {
                t.push_str(&format!(
                    "\n  path: {}",
                    line(p.as_str().unwrap_or(""), 200)
                ));
            }
            t.push_str(
                "\nIt stays queued and publishes on the next tick once those paths are clean.",
            );
            t.push_str("\nNEXT: aiq tick");
            t
        }
        "behind" => format!(
            "queued {} behind a held publish ({})\nNEXT: aiq status",
            &sha[..10.min(sha.len())],
            row["behind"].as_str().unwrap_or("")
        ),
        s => format!("{s} {}", &sha[..10.min(sha.len())]),
    };
    if !queued {
        text = format!("(already queued)\n{text}");
    }
    let mut j = row;
    j["queued"] = json!(queued);
    j["main"] = pass["main"].clone();
    Ok(Output::new(j, text))
}

fn cmd_tick(repo: &Repo, cfg: &Config) -> Result<Output> {
    let pass = queue::tick(repo, cfg)?;
    let results = pass["results"].as_array().cloned().unwrap_or_default();
    if results.is_empty() {
        return Err(AiqError::new("NOTHING_TO_DO", "the queue is empty"));
    }
    let mut t = String::new();
    for r in &results {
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
    Ok(Output::new(pass, t))
}
