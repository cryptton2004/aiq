//! `aiq`: the merge queue and worker dispatcher of an ait-tracked repository.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod account;
mod advice;
mod agent;
mod agent_host;
mod agent_run;
mod aiq_errors;
mod ait;
mod ait_backoff;
mod ait_limits;
mod ait_pin;
mod ait_snap;
mod alive;
mod args;
mod backpressure;
mod batch;
mod batch_finish;
mod breaker;
mod brief;
mod broken;
mod canary;
mod chart;
mod checks;
mod claimed;
mod claims;
mod client;
mod codex_log;
mod codex_session;
mod comment_only;
mod config;
mod config_alarm;
mod console;
mod context;
mod controls;
mod costs;
mod crashpeak;
mod db;
mod delegate;
mod deps;
mod diagnose;
mod digest;
mod dispatch;
mod effort;
mod envhold;
mod error;
mod events;
mod evidence;
mod evidence_collect;
mod failcause;
mod faults;
mod features;
mod flaky;
mod frame;
mod frame_plan;
mod fullrun;
mod gate;
mod gate_past;
mod gate_steps;
mod gate_times;
mod gate_trend;
mod gatemem;
mod gatewait;
mod git;
mod glob;
mod guard;
mod health;
mod help;
mod holds;
mod home;
mod install;
mod installed;
mod integrate;
mod interactive;
mod isolate;
mod jobs;
mod lan;
mod landed;
mod landed_measures;
mod landnow;
mod launch;
mod lead;
mod lead_report;
mod lean;
mod lease;
mod leftovers;
mod lenses;
mod listkeys;
mod machines;
mod mainred;
mod measures;
mod memo;
mod meter;
mod migrate;
mod money;
mod offer;
mod outcome;
mod output;
mod overtime;
mod overview;
mod own;
mod owner_only;
mod passed;
mod peak;
mod points;
mod policy;
mod prepare;
mod probe;
mod proc;
mod project;
mod prompts;
mod proof;
mod proofkinds;
mod protected;
mod publish;
mod queue;
mod recheck;
mod reconcile;
mod recount;
mod redgate;
mod redwords;
mod referee;
mod refine;
mod regate;
mod relay;
mod remote;
mod repairs;
mod repeat;
mod repro;
mod retro;
mod revert;
mod review;
mod review_history;
mod reviewdiff;
mod rework;
mod reworkq;
mod run_projects;
mod runlog;
mod serve;
mod settings;
mod settings_view;
mod sha256;
mod share;
mod skills;
mod slots;
mod stack;
mod stalls;
mod stats;
mod status;
mod steps;
mod stops;
mod stuck;
mod submission;
mod submitkeys;
mod sync;
mod telemetry;
mod testkeys;
mod tick;
mod tick_text;
mod tiers;
mod timeout;
mod timesplit;
mod tls;
mod tooling;
mod topmem;
mod touches;
mod triage;
mod triage_apply;
mod triage_view;
mod trials;
mod update;
mod usage;
mod views;
mod views_charts;
mod views_gate;
mod views_pages;
mod views_waits;
mod views_work;
mod waits;
mod waits_text;
mod wakes;
mod weekly;
#[cfg(windows)]
mod win;
mod worker;

use args::Args;
use config::{Config, Repo};
use error::{AiqError, Result};
use output::Output;
use serde_json::json;
use std::path::PathBuf;

fn main() {
    update::remember_exe();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let json_mode = args::Args::wants_json(&raw);
    let mut r = run(&raw);
    // A run that meets a newer aiq.db before its loop (its config reads
    // aiq.db) says so where the owner looks, as one in the loop does.
    let is_run = raw
        .iter()
        .find(|a| !a.starts_with('-'))
        .is_some_and(|c| c == "run");
    if is_run && db::newer_seen() && r.as_ref().is_err_and(|e| e.code == "CONFIG") {
        r = Err(installed::newer_db_stop());
    }
    let code = match r {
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
    let json_mode = args::Args::wants_json(raw);
    let a = Args::parse(raw)?;
    if a.command.is_empty() || a.command == "help" || a.flag("help") {
        return Ok(Output::new(json!({"help": help::HELP}), help::HELP));
    }
    if a.command == "version" {
        a.allow(&[])?;
        let v = env!("CARGO_PKG_VERSION");
        return Ok(Output::new(
            json!({"version": v, "schema": db::schema(), "api": features::API, "features": features::FEATURES,
                "ait": ait_pin::tag()}),
            format!("aiq {v}"),
        ));
    }
    owner_only::check(&a)?;
    if a.command == "update" {
        a.allow(&["from", "check", "rollback"])?;
        a.exactly(0, "update [--from <aiq.exe or zip>] [--check] [--rollback]")?;
        if !a.flag("check") {
            installed::check("update")?;
        }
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
        installed::check("agent")?;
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
        return project::cmd(&a);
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
        return crate::stats::cmd_stats(&list, a.opt("since"));
    }
    if a.command == "run" && !single {
        a.allow(&["interval", "ticks"])?;
        a.exactly(0, "no arguments")?;
        installed::check("run")?;
        let mut list = Vec::new();
        for p in home::projects()? {
            let repo = Repo::discover(&p.path)?;
            let cfg = Config::load(&repo, None)?;
            list.push((repo, cfg));
        }
        let registry = !list.is_empty();
        if list.is_empty() {
            let repo = Repo::discover(&std::env::current_dir()?)?;
            let cfg = Config::load(&repo, None)?;
            list.push((repo, cfg));
        }
        return tick::cmd_run(
            &list,
            None,
            a.opt("interval"),
            a.opt("ticks"),
            json_mode,
            registry,
        );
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
            landed::cmd_land(&repo, &cfg, &rev)
        }
        "tick" => {
            a.allow(&[])?;
            a.exactly(0, "no arguments")?;
            tick::cmd_tick(&repo, &cfg)
        }
        "run" => {
            a.allow(&["interval", "ticks"])?;
            a.exactly(0, "no arguments")?;
            installed::check("run")?;
            let list = [(repo, cfg)];
            tick::cmd_run(
                &list,
                a.opt("config"),
                a.opt("interval"),
                a.opt("ticks"),
                json_mode,
                false,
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
                follow: true,
            };
            installed::check("serve")?;
            serve::cmd_serve(&repo, a.opt("config"), a.opt("port"), &lan)
        }
        "stats" => {
            a.allow(&["since"])?;
            a.exactly(0, "no arguments")?;
            crate::stats::cmd_stats(&[(repo, cfg)], a.opt("since"))
        }
        "log" => {
            a.allow(&["tail", "grep", "digest"])?;
            let job = a.exactly(1, "aiq log <job> [--digest | --tail N | --grep p]")?[0].clone();
            digest::cmd_log(&repo, &job, a.opt("tail"), a.opt("grep"))
        }
        "trial" => {
            a.allow(&[])?;
            match a.exactly_at_most(1, "aiq trial [lead]")? {
                [] => trials::cmd_trial(&repo, &cfg),
                [w] if w == "lead" => lead_report::cmd(&repo, &cfg),
                _ => Err(error::AiqError::usage("aiq trial [lead]")),
            }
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
        "approve" => {
            a.allow(&[])?;
            let id = a.exactly(1, "one issue id: aiq approve <ID>")?[0].clone();
            tooling::cmd_approve(&repo, &cfg, &id)
        }
        "allow" => {
            a.allow(&[])?;
            let id = a.exactly(1, "one issue id: aiq allow <ID>")?[0].clone();
            project::cmd_allow(&repo, &cfg, &id)
        }
        "unpark" => {
            a.allow(&[])?;
            let id = a.exactly(1, "one issue id: aiq unpark <ID>")?[0].clone();
            outcome::cmd_unpark(&repo, &id)
        }
        "land-now" => {
            a.allow(&[])?;
            let id = a.exactly(1, "one issue id: aiq land-now <ID>")?[0].clone();
            landnow::cmd(&repo, &cfg, &id)
        }
        "gate-next" => {
            a.allow(&["off"])?;
            let id = a.exactly(1, "one issue id: aiq gate-next <ID> [--off]")?[0].clone();
            batch::next::cmd(&repo, &cfg, &id, !a.flag("off"))
        }
        "regate" => {
            a.allow(&[])?;
            let id = a.exactly(1, "one issue id: aiq regate <ID>")?[0].clone();
            regate::cmd_regate(&repo, &cfg, &id)
        }
        other => Err(AiqError::usage(format!("unknown command '{other}'")).next("aiq help")),
    }
}

/// Silence is never success (design §14.6): in a registered project, any
/// command but those that show it already warns on stderr when `aiq run`
/// has stopped ticking.
fn stale_warning(repo: &Repo, cfg: &Config, command: &str) {
    let registered = || {
        home::projects()
            .map(|p| p.iter().any(|x| x.name == repo.project))
            .unwrap_or(false)
    };
    if matches!(command, "run" | "status" | "serve" | "worker" | "tick") || !registered() {
        return;
    }
    if let Ok(h) = status::heartbeat(cfg)
        && h["stale"] == true
    {
        let when = match h["minutes_ago"].as_u64() {
            Some(m) => format!("stopped {m} min ago"),
            None => "has never ticked".to_string(),
        };
        let text = format!("WARNING: aiq run {when}: nothing lands until it runs again");
        console::say(console::Tone::Waits, &text);
    }
}
