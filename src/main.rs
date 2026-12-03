//! `aiq`: the merge queue (and, in later slices, the worker dispatcher) for
//! an ait-tracked repository. See docs/COMMANDS.md.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod agent;
mod agent_host;
mod agent_run;
mod ait;
mod args;
mod batch;
mod breaker;
mod brief;
mod canary;
mod claims;
mod client;
mod config;
mod controls;
mod db;
mod delegate;
mod digest;
mod dispatch;
mod error;
mod events;
mod evidence;
mod frame;
mod gate;
mod git;
mod glob;
mod guard;
mod holds;
mod home;
mod install;
mod integrate;
mod interactive;
mod jobs;
mod lan;
mod launch;
mod lean;
mod machines;
mod mainred;
mod measures;
mod migrate;
mod output;
mod overview;
mod peak;
mod policy;
mod proc;
mod project;
mod prompts;
mod proof;
mod publish;
mod queue;
mod reconcile;
mod redgate;
mod refine;
mod regate;
mod relay;
mod remote;
mod repairs;
mod retro;
mod review;
mod rework;
mod serve;
mod sha256;
mod share;
mod skills;
mod stalls;
mod status;
mod sync;
mod telemetry;
mod testkeys;
mod tick;
mod tls;
mod trials;
mod update;
mod views;
mod views_charts;
mod views_pages;
mod views_waits;
mod views_work;
mod waits_text;
mod weekly;
mod worker;

use args::Args;
use config::{Config, Repo};
use error::{AiqError, Result};
use output::{Output, line};
use publish::Verdict;
use serde_json::json;
use std::path::PathBuf;

const HELP: &str = "aiq: merge queue for an ait-tracked repository

Usage: aiq <command> [options] [--json] [--repo <path> | --project <name>] [--config <file>]

Commands:
  install        check the config and add the gate worktree
  status [--line]
                 main, the owner's checkout, the gate worktree, the queue,
                 alarms, stalls and idle workers; --line: one line for a
                 SessionStart hook
  land <rev>     queue a commit (a fast-forward of main) and try to publish it
  tick           one pass: publish what the queue can publish, close issues
                 whose merges reached main, integrate reviewed issues (up to
                 batch_max in one gate), collect finished workers and start
                 reviews and builds
  run            a tick of every registered project every tick_seconds
                 until stopped [--interval <seconds>] [--ticks <n>]
  project add <path> [--name n] [--weight w] [--ait <ait.exe>|off]
                 | project list
                 the projects aiq serves (AIQ_HOME/projects.cfg), and the
                 ait each uses; add again to change one
  workers [<n>|off]  the machine-wide cap on workers, over every project
  allow <ID>     let task/<ID>'s tip change protected paths
  regate <ID>    gate an issue a red gate sent back again, on the branch
                 it has (no rebuild): for a red that was not its fault
  start|submit|release <ID> --as <session> [--note t]
                 work an issue by hand through aiq's own paths: claim it and
                 get its worktree and brief; submit it for review; give it back
  delegate <ID>... [--now]
                 hand issues to aiq in any state: frame, build or review as
                 their state says, past lanes and workers (burst_max)
  push [--remote r]
                 ait backup, ait check --git, then main to origin (ff-only)
  prohibitions   the prohibition-list comparison per arm (prohibition_trial)
  trial          the impact-list and decisions-file trials so far
  replay --policy <name> [--since 30d]  what another dispatch order would have picked
  clean-room [on|off]  workers load only the brief, rules and pack (clean.<engine>)
  boot-cost      measure each engine command's start-up tokens per role on this PC
  lint-prompts   count prohibition lines in the prompt.* files
  pause [--reason r] | resume
                 stop or restart new workers in this project (running jobs
                 finish; integration goes on)
  serve [--port n] [--lan [--lan-port n] [--bind addr]]
                 the dashboard on http://127.0.0.1:<port>/ (default 7420):
                 Bridge, Waits on me, Work, Project settings; --lan also
                 serves it to other devices over HTTPS (port + 1), each
                 signed in with its own token
  remote add <name> | remote list | remote remove <name>
                 the devices that may open the LAN dashboard (a token each)
  agent --host <addr:port> --token <t> --fingerprint <sha256:...>
        [--slots n] [--lan-port n] [--check]
                 join a host's aiq serve --lan from this PC and run the jobs
                 and gates it hands over (checks this PC first; --check
                 only prints the checks)
  machines [forget <name>]
                 the host and its agents: online, busy slots, what is missing
  migrate --to <agent> | --cancel
                 hand the host role (aiq.db, branches, devices) to an agent
  log <job> [--digest | --tail N | --grep p]
                 a job's digest (made in code), or a bounded tail or grep
  stats [--since 7d]
                 the dashboard's numbers as JSON, per project
  price [<model> <in> <out> [<cache read> [<cache write>]]]
                 prices per million tokens, so costs show in money
  marker add <name> [--minutes n] | marker list
                 a named moment (or range) on every chart
  version        print the version
  update [--from <aiq.exe or zip>] [--check] [--rollback]
                 install the latest release (or a file), or put the last one back

Exit codes: 0 ok, 1 error, 2 usage/config, 3 not found, 4 refused,
5 busy, 6 nothing to do, 7 check failed. See docs/COMMANDS.md.";

fn main() {
    update::remember_exe();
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

/// The version of the JSON contract in docs/API.md; within it changes are
/// additive only.
const API: u32 = 1;
/// Optional abilities, so a client uses one only when it is listed. A new
/// one adds its name here and a line to the docs/API.md changelog.
const FEATURES: [&str; 19] = [
    "serve",
    "update",
    "dashboard-controls",
    "workers",
    "delegate",
    "trials",
    "replay",
    "fair-share",
    "regate",
    "readable-waits",
    "gate-diagnosis",
    "usage-limit-hold",
    "lan",
    "project-ait",
    "machines",
    "test-keys",
    "lean-workers",
    "engine-costs",
    "role-skills",
];

fn run(raw: &[String]) -> Result<Output> {
    let json_mode = raw.iter().take_while(|a| *a != "--").any(|a| a == "--json");
    let a = Args::parse(raw)?;
    if a.command.is_empty() || a.command == "help" || a.flag("help") {
        return Ok(Output::new(json!({"help": HELP}), HELP));
    }
    if a.command == "version" {
        a.allow(&[])?;
        let v = env!("CARGO_PKG_VERSION");
        return Ok(Output::new(
            json!({"version": v, "schema": db::SCHEMA, "api": API, "features": FEATURES}),
            format!("aiq {v}"),
        ));
    }
    if a.command == "update" {
        a.allow(&["from", "check", "rollback"])?;
        a.exactly(0, "update [--from <aiq.exe or zip>] [--check] [--rollback]")?;
        return update::cmd_update(a.opt("from"), a.flag("check"), a.flag("rollback"));
    }
    if a.command == "workers" {
        a.allow(&[])?;
        let to = a.exactly_at_most(1, "workers [<n>|off]")?;
        return project::cmd_workers(to.first().map(String::as_str));
    }
    if a.command == "remote" {
        a.allow(&[])?;
        return remote::cmd_remote(
            a.exactly_at_least(1, "remote add <name> | list | remove <name>")?,
        );
    }
    if a.command == "agent" {
        a.allow(&["host", "token", "fingerprint", "slots", "lan-port", "check"])?;
        a.exactly(
            0,
            "agent --host <addr:port> --token <t> --fingerprint <sha256:...>",
        )?;
        let need = |k: &str| {
            a.opt(k).ok_or_else(|| {
                AiqError::usage(format!(
                    "aiq agent needs --{k}: agent --host <addr:port> --token <t> --fingerprint <sha256:...>"
                ))
                .next("on the host: aiq remote add <this PC's name>, and aiq serve --lan prints the fingerprint")
            })
        };
        return agent::cmd_agent(&agent::Opts {
            host: need("host")?,
            token: need("token")?,
            fingerprint: need("fingerprint")?,
            slots: a.opt("slots"),
            lan_port: a.opt("lan-port"),
            check: a.flag("check"),
        });
    }
    if a.command == "machines" {
        a.allow(&[])?;
        return machines::cmd_machines(a.exactly_at_most(2, "machines [forget <name>]")?);
    }
    if a.command == "migrate" {
        a.allow(&["to", "cancel"])?;
        a.exactly(0, "migrate --to <agent> | --cancel")?;
        return migrate::cmd_migrate(a.opt("to"), a.flag("cancel"));
    }
    if a.command == "price" {
        a.allow(&[])?;
        return telemetry::cmd_price(
            a.exactly_at_most(5, "[<model> <in> <out> [<cache read> [<cache write>]]]")?,
        );
    }
    if a.command == "project" {
        let sub = a.exactly_at_least(1, "add <path> | list")?;
        return match sub[0].as_str() {
            "add" => {
                a.allow(&["name", "weight", "ait"])?;
                let p = a.exactly(2, "add <path>")?[1].clone();
                project::cmd_add(
                    &PathBuf::from(p),
                    a.opt("name"),
                    a.opt("weight"),
                    a.opt("ait"),
                )
            }
            "list" => {
                a.allow(&[])?;
                a.exactly(1, "list")?;
                project::cmd_list()
            }
            other => Err(AiqError::usage(format!("unknown 'project {other}'"))),
        };
    }
    if a.command == "worker" {
        // Started by aiq itself for one job (design §3); not for people.
        a.allow(&[])?;
        let job = a.exactly(1, "worker <job>")?[0].clone();
        let job = job
            .parse::<i64>()
            .map_err(|_| AiqError::usage(format!("'{job}' is not a job number")))?;
        return worker::cmd_worker(job);
    }
    let single = a.opt("repo").is_some() || a.opt("project").is_some() || a.opt("config").is_some();
    if a.command == "stats" && !single {
        a.allow(&["since"])?;
        a.exactly(0, "no arguments")?;
        let mut list = Vec::new();
        for p in home::projects()? {
            let repo = Repo::discover(&p.path)?;
            let cfg = Config::load(&repo, None)?;
            list.push((repo, cfg));
        }
        if list.is_empty() {
            let repo = Repo::discover(&std::env::current_dir()?)?;
            let cfg = Config::load(&repo, None)?;
            list.push((repo, cfg));
        }
        return telemetry::cmd_stats(&list, a.opt("since"));
    }
    if a.command == "run" && !single {
        a.allow(&["interval", "ticks"])?;
        a.exactly(0, "no arguments")?;
        let mut list = Vec::new();
        for p in home::projects()? {
            let repo = Repo::discover(&p.path)?;
            let cfg = Config::load(&repo, None)?;
            list.push((repo, cfg));
        }
        if list.is_empty() {
            let repo = Repo::discover(&std::env::current_dir()?)?;
            let cfg = Config::load(&repo, None)?;
            list.push((repo, cfg));
        }
        return tick::cmd_run(&list, None, a.opt("interval"), a.opt("ticks"), json_mode);
    }
    let start = match (a.opt("project"), a.opt("repo")) {
        (Some(name), _) => project::root_of(name)?,
        (None, Some(p)) => PathBuf::from(p),
        (None, None) => std::env::current_dir()?,
    };
    let repo = Repo::discover(&start)?;
    let cfg = Config::load(&repo, a.opt("config"))?;
    stale_warning(&repo, &cfg, a.command.as_str());
    match a.command.as_str() {
        "install" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            install::cmd_install(&repo, &cfg)
        }
        "status" => {
            a.allow(&["line"])?;
            a.exactly(0, "no arguments")?;
            if a.flag("line") {
                status::cmd_line(&repo, &cfg)
            } else {
                status::cmd_status(&repo, &cfg)
            }
        }
        "land" => {
            a.allow(&[])?;
            let rev = a.exactly(1, "one revision: aiq land <rev>")?[0].clone();
            cmd_land(&repo, &cfg, &rev)
        }
        "tick" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            tick::cmd_tick(&repo, &cfg)
        }
        "run" => {
            a.allow(&["interval", "ticks"])?;
            a.exactly(0, "no arguments")?;
            let list = [(repo, cfg)];
            tick::cmd_run(
                &list,
                a.opt("config"),
                a.opt("interval"),
                a.opt("ticks"),
                json_mode,
            )
        }
        "lint-prompts" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            prompts::cmd_lint(&repo, &cfg)
        }
        "boot-cost" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            prompts::cmd_boot_cost(&repo, &cfg)
        }
        "start" | "submit" | "release" => {
            a.allow(&["as", "note"])?;
            let id = a.exactly(
                1,
                "one issue id: aiq start|submit|release <ID> --as <session>",
            )?[0]
                .clone();
            match a.command.as_str() {
                "start" => interactive::cmd_start(&repo, &cfg, &id, a.opt("as")),
                "submit" => interactive::cmd_submit(&repo, &cfg, &id, a.opt("as")),
                _ => interactive::cmd_release(&repo, &cfg, &id, a.opt("as"), a.opt("note")),
            }
        }
        "delegate" => {
            a.allow(&["now"])?;
            let ids = a
                .exactly_at_least(1, "aiq delegate <ID> [<ID>...] [--now]")?
                .to_vec();
            delegate::cmd_delegate(&repo, &cfg, &ids, a.flag("now"))
        }
        "push" => {
            a.allow(&["remote"])?;
            a.exactly(0, "no arguments")?;
            interactive::cmd_push(&repo, &cfg, a.opt("remote"))
        }
        "prohibitions" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            prompts::cmd_trial(&repo)
        }
        "clean-room" => {
            a.allow(&[])?;
            let to = a.exactly_at_most(1, "clean-room [on|off]")?;
            launch::cmd_clean_room(&repo, to.first().map(String::as_str))
        }
        "pause" => {
            a.allow(&["reason"])?;
            a.exactly(0, "no arguments")?;
            peak::cmd_pause(&repo, true, a.opt("reason"))
        }
        "resume" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            peak::cmd_pause(&repo, false, None)
        }
        "serve" => {
            a.allow(&["port", "lan", "lan-port", "bind"])?;
            a.exactly(0, "no arguments")?;
            let lan = serve::LanOpts {
                lan: a.flag("lan"),
                lan_port: a.opt("lan-port"),
                bind: a.opt("bind"),
            };
            serve::cmd_serve(&repo, a.opt("config"), a.opt("port"), &lan)
        }
        "stats" => {
            a.allow(&["since"])?;
            a.exactly(0, "no arguments")?;
            telemetry::cmd_stats(&[(repo, cfg)], a.opt("since"))
        }
        "log" => {
            a.allow(&["tail", "grep", "digest"])?;
            let job = a.exactly(1, "aiq log <job> [--digest | --tail N | --grep p]")?[0].clone();
            digest::cmd_log(&repo, &job, a.opt("tail"), a.opt("grep"))
        }
        "trial" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            trials::cmd_trial(&repo, &cfg)
        }
        "replay" => {
            a.allow(&["policy", "since"])?;
            a.exactly(0, "aiq replay --policy <name> [--since 30d]")?;
            policy::cmd_replay(
                &repo,
                a.opt("policy")
                    .ok_or_else(|| AiqError::usage("aiq replay --policy <name> [--since 30d]"))?,
                a.opt("since"),
            )
        }
        "marker" => {
            a.allow(&["minutes"])?;
            let args = a
                .exactly_at_least(1, "aiq marker add <name> [--minutes n] | list")?
                .to_vec();
            telemetry::cmd_marker(&repo, &args, a.opt("minutes"))
        }
        "allow" => {
            a.allow(&[])?;
            let id = a.exactly(1, "one issue id: aiq allow <ID>")?[0].clone();
            project::cmd_allow(&repo, &cfg, &id)
        }
        "regate" => {
            a.allow(&[])?;
            let id = a.exactly(1, "one issue id: aiq regate <ID>")?[0].clone();
            regate::cmd_regate(&repo, &cfg, &id)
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

/// Silence is never success (design §14.6): in a registered project, any
/// command but those that show it already warns on stderr when `aiq run`
/// has stopped ticking.
fn stale_warning(repo: &Repo, cfg: &Config, command: &str) {
    if matches!(command, "run" | "status" | "serve" | "worker" | "tick") {
        return;
    }
    let registered = home::projects()
        .map(|p| p.iter().any(|x| x.name == repo.project))
        .unwrap_or(false);
    if !registered {
        return;
    }
    if let Ok(h) = status::heartbeat(cfg)
        && h["stale"] == true
    {
        let when = h["minutes_ago"]
            .as_u64()
            .map_or("has never ticked".to_string(), |m| {
                format!("stopped {m} min ago")
            });
        eprintln!("WARNING: aiq run {when}: nothing lands until it runs again");
    }
}
