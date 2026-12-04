//! `aiq tick` (one pass, then exit) and `aiq run` (a pass every
//! `tick_seconds`). A pass publishes what the queue can publish, closes
//! issues whose merges reached main, integrates the reviewed issues (up to
//! `batch_max` in one gate), and runs the gate canary when it is due.
//!
//! In `aiq run` the two halves of a pass run side by side in each project:
//! integration (the publish queue, the gate, the sweeps, the canary) on a
//! thread of its own, started again once it ends, and scheduling (the
//! workers) every `tick_seconds`, so builders keep starting while a gate
//! runs. `aiq tick` runs both halves in turn.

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

/// After the copy of aiq.db was made for the new host, nothing here may
/// change it any more.
fn not_handed_over() -> Result<()> {
    if crate::migrate::handed_over()? {
        return Err(AiqError::new(
            "NOTHING_TO_DO",
            "this PC handed the host role over; the new host does the work",
        ));
    }
    Ok(())
}

pub fn pass(repo: &Repo, cfg: &Config) -> Result<Value> {
    let mut out = integration(repo, cfg)?;
    let s = scheduling(repo, cfg)?;
    if let (Some(a), Some(b)) = (out["issues"].as_array_mut(), s["issues"].as_array()) {
        a.extend(b.iter().cloned());
    }
    if s["workers"] != json!([]) {
        out["workers"] = s["workers"].clone();
    }
    Ok(out)
}

/// The integration half of a pass: `{main, results, issues, canary?}`.
fn integration(repo: &Repo, cfg: &Config) -> Result<Value> {
    not_handed_over()?;
    // Dashboard values set for a while whose time is up: removed, each
    // with one event (the loaded config already ignores them).
    crate::controls::expire(repo, cfg)?;
    let q = queue::tick(repo, cfg)?;
    // While the host role is being handed over, no gate starts.
    let draining = crate::migrate::holding()?.is_some();
    let issues = if has_tracker(repo, cfg) && !draining {
        integrate::pass(repo, cfg)?
    } else {
        Vec::new()
    };
    let canary = crate::canary::maybe(repo, cfg)?;
    let main = crate::publish::main_sha(repo, cfg)?;
    let mut out = json!({"main": main, "results": q["results"], "issues": issues});
    if let Some(c) = canary {
        out["canary"] = c;
    }
    Ok(out)
}

/// The scheduling half of a pass: `{issues, workers}`, the claims and
/// worktrees it swept and the workers' rows.
fn scheduling(repo: &Repo, cfg: &Config) -> Result<Value> {
    not_handed_over()?;
    if !has_tracker(repo, cfg) {
        return Ok(json!({"issues": [], "workers": []}));
    }
    let _one = crate::share::dispatch_lock()?;
    let mut rows = Vec::new();
    if crate::migrate::holding()?.is_none() {
        let ait = crate::ait::Ait::new(repo, cfg)?;
        rows.extend(crate::claims::sweep(&ait, repo, cfg)?);
        rows.extend(crate::claims::sweep_orphans(&ait, repo, cfg)?);
        rows.extend(crate::reconcile::sweep_worktrees(repo, cfg)?);
    }
    crate::trials::markers(repo, cfg)?;
    let workers = crate::dispatch::pass(repo, cfg)?;
    Ok(json!({"issues": rows, "workers": workers}))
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

/// One half of a pass of one project in `aiq run`: printed as it ends
/// (scheduling only when it has workers' rows), an event when it fails,
/// and, for scheduling, the project's `last_tick`.
fn one(repo: &Repo, cfg: &Config, n: u64, json_mode: bool, gate_half: bool) {
    if crate::migrate::handed_over().unwrap_or(false) {
        return;
    }
    let now = crate::events::now_i64().to_string();
    let ran = if gate_half {
        integration(repo, cfg)
    } else {
        scheduling(repo, cfg)
    };
    if !gate_half
        && ran
            .as_ref()
            .is_ok_and(|p| p["workers"] == json!([]) && p["issues"] == json!([]))
    {
        if let Ok(c) = crate::db::open() {
            let _ = crate::db::kv_set(&c, &repo.project, "last_tick", &now);
        }
        return;
    }
    let row = match ran {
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
    if !gate_half && let Ok(c) = crate::db::open() {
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
    explicit: Option<&str>,
    interval: Option<&str>,
    ticks: Option<&str>,
    json_mode: bool,
) -> Result<Output> {
    let fixed = match interval {
        Some(v) => Some(v.parse::<u64>().map_err(|_| {
            AiqError::usage(format!("--interval {v} is not a whole number of seconds"))
        })?),
        None => None,
    };
    // Each project's tick_seconds, unless --interval fixes it; read again
    // with the config on every tick.
    let every = |cfg: &Config| -> Result<u64> {
        match fixed {
            Some(s) => Ok(s),
            None => cfg.num("tick_seconds"),
        }
    };
    let secs = match projects.first() {
        Some((_, cfg)) => every(cfg)?,
        None => fixed.unwrap_or(60),
    };
    for (_, cfg) in projects {
        every(cfg)?;
    }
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
    // that share a `gate_resources` name still wait for each other. Within
    // a project, integration runs on a thread of its own beside the
    // scheduling ticks, so a gate never holds up new builds either.
    let longest = std::sync::atomic::AtomicI64::new(0);
    let ticks = std::sync::atomic::AtomicU64::new(0);
    // Set once every project's thread has ended: the sampler ends too.
    let done = std::sync::atomic::AtomicBool::new(false);
    // Each project's config as its last tick read it (the samples use it).
    let live: Vec<std::sync::Mutex<Config>> = projects
        .iter()
        .map(|(_, c)| std::sync::Mutex::new(c.clone()))
        .collect();
    // --config names one project's file; a run over the registry reads
    // each project's own.
    let explicit = if projects.len() == 1 { explicit } else { None };
    let registered: Vec<String> = crate::home::projects()
        .map(|l| l.into_iter().map(|p| p.name).collect())
        .unwrap_or_default();
    let registered = &registered;
    std::thread::scope(|s| {
        let mut threads = Vec::new();
        for ((repo, first), mine) in projects.iter().zip(&live) {
            let (longest, ticks, stop, every) = (&longest, &ticks, &stop, &every);
            // Only a project registered when the run began follows the
            // registry (`aiq project remove`, `aiq project pause`).
            let watched = registered.contains(&repo.project);
            threads.push(s.spawn(move || {
                std::thread::scope(|inner| {
                    let mut n = 0u64;
                    let mut cfg = first.clone();
                    let mut gate: Option<std::thread::ScopedJoinHandle<'_, ()>> = None;
                    loop {
                        n += 1;
                        if n > 1 {
                            refresh(repo, &mut cfg, explicit);
                            if let Ok(mut m) = mine.lock() {
                                *m = cfg.clone();
                            }
                        }
                        let began = crate::events::now_i64();
                        // A project removed from the registry is no longer
                        // served; a paused one skips its ticks.
                        let standing = if watched {
                            crate::project::standing(&repo.project)
                                .unwrap_or(crate::project::Standing::Active)
                        } else {
                            crate::project::Standing::Active
                        };
                        if standing == crate::project::Standing::Removed {
                            break;
                        }
                        let skip = standing != crate::project::Standing::Active;
                        // A new integration starts once the last one ended.
                        if !skip && gate.as_ref().is_none_or(|g| g.is_finished()) {
                            if let Some(g) = gate.take() {
                                let _ = g.join();
                            }
                            let c = cfg.clone();
                            gate = Some(inner.spawn(move || one(repo, &c, n, json_mode, true)));
                        }
                        if !skip {
                            one(repo, &cfg, n, json_mode, false);
                        }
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
                        let secs = every(&cfg).unwrap_or(secs);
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
                })
            }));
        }
        // The samples, and the check whether the host role moved (it reads
        // aiq.db), on a thread of their own: on a busy PC a sample once
        // took up to 26 minutes, and the heartbeat behind it went stale
        // (2026-12-04). Each sample is bounded and stops at `stop`.
        let (done, stop, longest, live) = (&done, &stop, &longest, &live);
        s.spawn(move || {
            let relaxed = std::sync::atomic::Ordering::Relaxed;
            loop {
                if crate::migrate::moved().ok().flatten().is_some() {
                    stop.store(true, relaxed);
                }
                let now_cfg: Vec<(&Repo, Config)> = projects
                    .iter()
                    .zip(live)
                    .map(|((r, c), m)| (r, m.lock().map_or_else(|_| c.clone(), |m| m.clone())))
                    .collect();
                let ms = longest.load(relaxed);
                if let Ok(true) = crate::telemetry::sample(&now_cfg, ms, stop) {
                    // Only a written sample starts a new longest tick (unless
                    // a longer one ended meanwhile).
                    let _ = longest.compare_exchange(ms, 0, relaxed, relaxed);
                }
                let wake = std::time::Instant::now() + Duration::from_secs(secs.clamp(1, 60));
                while std::time::Instant::now() < wake {
                    if done.load(relaxed) || stop.load(relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
        // The heartbeat, from this thread, which does nothing slow: it
        // writes one small file and looks for the restart file.
        let mut next_beat = std::time::Instant::now();
        loop {
            if std::time::Instant::now() >= next_beat {
                let now = crate::events::now_i64().to_string();
                let _ = std::fs::write(home.join("heartbeat"), &now);
                next_beat = std::time::Instant::now() + Duration::from_secs(secs.clamp(1, 60));
            }
            if restart.exists() {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if threads.iter().all(|t| t.is_finished()) {
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    if let Some((addr, token, fp)) = crate::migrate::moved()? {
        // The host role went to another PC: this one becomes its agent.
        drop(run);
        eprintln!("aiq run: the host role moved to {addr}; this PC joins it as an agent");
        let host = crate::client::Host::new(&addr, &token, &fp)?;
        return crate::agent::join(&host, 2, 7421);
    }
    if stop.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = std::fs::remove_file(&restart);
        drop(run);
        if std::env::var_os(RUN_CHILD).is_some() {
            // A run an earlier update started: its parent starts the new
            // exe, so updates never pile up a chain of waiting runs.
            std::process::exit(RESTART_CODE);
        }
        return restart_run(&exe);
    }
    let n = ticks.load(std::sync::atomic::Ordering::Relaxed);
    // Every tick was printed as it ran; the last line only counts them.
    Ok(Output::new(json!({"ticks": n}), ""))
}

/// Reads the project's config again before a tick, so a change to the
/// file (or a dashboard setting) applies without restarting `aiq run`.
/// Changed keys are an event; a file that no longer reads keeps the last
/// good values and raises a standing alarm until it reads again.
fn refresh(repo: &Repo, cfg: &mut Config, explicit: Option<&str>) {
    let alarm = |msg: &str| {
        if let Ok(c) = crate::db::open() {
            let was = crate::db::kv_get(&c, &repo.project, CONFIG_ALARM)
                .ok()
                .flatten()
                .unwrap_or_default();
            if was != msg {
                let _ = crate::db::kv_set(&c, &repo.project, CONFIG_ALARM, msg);
                if !msg.is_empty() {
                    let _ = crate::events::append(
                        repo,
                        None,
                        "config",
                        "refused",
                        json!({"reason": msg}),
                    );
                }
            }
        }
    };
    match Config::load(repo, explicit) {
        Ok(newer) => {
            let keys = cfg.changed(&newer);
            if !keys.is_empty() {
                let _ = crate::events::append(
                    repo,
                    None,
                    "config",
                    "reloaded",
                    json!({"keys": keys, "reason": format!("changed: {}", keys.join(", "))}),
                );
            }
            *cfg = newer;
            alarm("");
        }
        Err(e) => {
            // The last good values, without the dashboard's lifts whose
            // time is up.
            cfg.drop_expired(crate::events::now_i64());
            alarm(&format!(
                "aiq run cannot read the config ({}), so it keeps the values it read last; \
             NEXT: fix the file, and the next tick reads it again",
                e.message
            ));
        }
    }
}

/// The standing alarm a config that no longer reads raises (kv key).
pub const CONFIG_ALARM: &str = "config_alarm";

/// The machine's run lock for `aiq agent` (which never runs beside
/// `aiq run` on one PC).
pub fn run_lock_for(busy: &str) -> Result<queue::Lock> {
    queue::lock_at(&crate::home::dir()?.join("run.lock"), busy)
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

/// Set on a run that [`restart_run`] started.
const RUN_CHILD: &str = "AIQ_RUN_CHILD";
/// How such a run asks its parent to start the new exe in its place.
const RESTART_CODE: i32 = 75;

/// After an update: runs `aiq run` again, with the same arguments, on the
/// exe that is now installed, and stays as its parent until it ends, so a
/// scheduled task or terminal that started this run keeps seeing it. A
/// later update of that run comes back here and is started again from
/// this one parent (one waiting parent, never a chain of them).
fn restart_run(exe: &std::path::Path) -> Result<Output> {
    loop {
        let status = std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env("AIQ_RUN_WAIT", "1")
            .env(RUN_CHILD, "1")
            .stdin(std::process::Stdio::null())
            .status()?;
        if status.code() != Some(RESTART_CODE) {
            std::process::exit(status.code().unwrap_or(1));
        }
    }
}
