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
use crate::tick_text::{empty, text};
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
    // Integration failing never skips scheduling: its error is a row.
    let mut out =
        half(|| integration(repo, cfg)).or_else(|e| crate::isolate::integration_error(repo, &e))?;
    let s = half(|| scheduling(repo, cfg))?;
    if let (Some(a), Some(b)) = (out["issues"].as_array_mut(), s["issues"].as_array()) {
        a.extend(b.iter().cloned());
    }
    if s["workers"] != json!([]) {
        out["workers"] = s["workers"].clone();
    }
    Ok(out)
}

/// Each half of a tick reads git and ait once per question (crate::memo);
/// nothing read in one half answers the other.
fn half(f: impl FnOnce() -> Result<Value>) -> Result<Value> {
    crate::memo::scope(f)
}

/// The integration half of a pass: `{main, results, issues, canary?}`.
fn integration(repo: &Repo, cfg: &Config) -> Result<Value> {
    not_handed_over()?;
    if let Some(why) = crate::ait_backoff::active(&repo.project) {
        return Ok(json!({"main": null, "results": [], "issues": [], "tracker": why}));
    }
    // Dashboard values set for a while whose time is up: removed, each
    // with one event (the loaded config already ignores them).
    crate::steps::time("expire", || crate::controls::expire(repo, cfg))?;
    let q = crate::steps::time("queue", || queue::tick(repo, cfg))?;
    // While the host role is being handed over, no gate starts.
    let draining = crate::migrate::holding()?.is_some();
    let issues = if has_tracker(repo, cfg) && !draining {
        let rows = crate::steps::time("integrate", || integrate::pass(repo, cfg))?;
        crate::steps::time("watchdog", || crate::outcome::watchdog(repo, cfg))?;
        rows
    } else {
        Vec::new()
    };
    let canary = crate::steps::time("canary", || crate::canary::maybe(repo, cfg))?;
    let main = crate::steps::time("main_sha", || crate::publish::main_sha(repo, cfg))?;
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
    // An idle project (no workers here or on an agent, no open job) is
    // scheduled only when its sweep is due; a backed-off tracker, never.
    let off = crate::ait_backoff::active(&repo.project);
    let idle = || -> Result<bool> {
        Ok(!crate::isolate::sweep_due(repo, cfg)?
            && crate::machines::serving(&repo.project)?.is_empty())
    };
    if !has_tracker(repo, cfg) || off.is_some() || idle()? {
        return Ok(json!({"issues": [], "workers": [], "tracker": off}));
    }
    let _one = crate::steps::time("dispatch_lock", crate::share::dispatch_lock)?;
    let ait = crate::ait::Ait::new(repo, cfg)?;
    // One `ait list` for the whole pass (crate::ait_snap).
    let _snap = crate::ait_snap::begin(ait.tracker());
    let mut rows = Vec::new();
    if crate::migrate::holding()?.is_none() && crate::isolate::sweep_due(repo, cfg)? {
        // Claims and worktrees swept, older jobs counted again: each step
        // on its own, so one error never stops the tick.
        let swept = crate::isolate::sweeps(&ait, repo, cfg)?;
        crate::isolate::swept(repo, &swept)?;
        rows.extend(swept);
    }
    crate::steps::time("markers", || crate::trials::markers(repo, cfg))?;
    let ov = crate::overview::get(&ait)?;
    rows.extend(crate::steps::time("wakes", || {
        crate::wakes::pass(&ait, repo, cfg, &ov)
    })?);
    let workers = crate::steps::time("dispatch", || crate::dispatch::pass(repo, cfg))?;
    let out = json!({"issues": rows, "workers": workers});
    if let Ok(c) = crate::db::open() {
        let _ = crate::db::kv_set(&c, &repo.project, START_REASONS, &reasons(&out));
        let _ = crate::db::kv_set(&c, &repo.project, LAST_START, &last_start(&out).to_string());
    }
    Ok(out)
}

const LAST_START: &str = "last_start";

/// What the scheduling half decided, for the dashboard to show as said:
/// `{at, idle: [reason], queued: {issue: reason}}`. The dashboard never
/// works out a hold or a limit again on its own.
fn last_start(p: &Value) -> Value {
    let rows = p["workers"].as_array().cloned().unwrap_or_default();
    let idle: Vec<Value> = rows
        .iter()
        .filter(|w| w["state"] == "idle")
        .filter_map(|w| w["reason"].as_str().map(|r| json!(r)))
        .collect();
    let mut queued = serde_json::Map::new();
    for w in rows.iter().filter(|w| w["state"] == "queued") {
        if let (Some(i), Some(r)) = (w["issue"].as_str(), w["reason"].as_str()) {
            queued.entry(i).or_insert_with(|| json!(r));
        }
    }
    json!({"at": crate::events::now_i64(), "idle": idle, "queued": queued})
}

/// The last scheduling tick's decision ([`last_start`]) while it is under
/// ten minutes old; an older one says nothing about now.
pub fn last_decision(repo: &Repo) -> Option<Value> {
    let c = crate::db::open().ok()?;
    let v: Value =
        serde_json::from_str(&crate::db::kv_get(&c, &repo.project, LAST_START).ok()??).ok()?;
    let age = crate::events::now_i64() - v["at"].as_i64()?;
    (age < 10 * 60_000).then_some(v)
}

pub fn cmd_tick(repo: &Repo, cfg: &Config) -> Result<Output> {
    let p = pass(repo, cfg)?;
    if let Some(why) = p["tracker"].as_str() {
        return Err(crate::ait_backoff::refused(why.to_string()));
    }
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

const START_REASONS: &str = "start_reasons";

/// Why the scheduling half started no build: its idle, skipped, waiting
/// and note rows, kept so the dashboard can say why ready work waits.
fn reasons(p: &Value) -> String {
    let started = p["workers"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|w| matches!(w["state"].as_str(), Some("started" | "rework" | "resumed")));
    if started {
        return String::new();
    }
    let parts: Vec<String> = p["workers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| {
            matches!(
                w["state"].as_str(),
                Some("idle" | "skipped" | "waiting" | "note")
            )
        })
        .take(6)
        .map(|w| match w["issue"].as_str() {
            Some(i) => format!("{i}: {}", line(w["reason"].as_str().unwrap_or(""), 160)),
            None => line(w["reason"].as_str().unwrap_or(""), 200),
        })
        .collect();
    parts.join("; ")
}

/// The last scheduling tick's reasons for starting nothing, if any.
pub fn start_reasons(repo: &Repo) -> Option<String> {
    let c = crate::db::open().ok()?;
    crate::db::kv_get(&c, &repo.project, START_REASONS)
        .ok()
        .flatten()
        .filter(|r| !r.is_empty())
}

/// One half of a pass of one project in `aiq run`: printed as it ends
/// (scheduling only when it has workers' rows), an event when it fails,
/// and, for scheduling, the project's `last_tick`.
pub fn one(repo: &Repo, cfg: &Config, n: u64, json_mode: bool, gate_half: bool) {
    if crate::migrate::handed_over().unwrap_or(false) {
        return;
    }
    let now = crate::events::now_i64().to_string();
    let began = std::time::Instant::now();
    let _ = crate::steps::take();
    let ran = if gate_half {
        half(|| integration(repo, cfg))
    } else {
        half(|| scheduling(repo, cfg))
    };
    let half_name = if gate_half {
        "integration"
    } else {
        "scheduling"
    };
    let ms = began.elapsed().as_millis() as i64;
    let took = crate::steps::take();
    crate::steps::offer(&repo.project, half_name, ms, &took);
    let slow = ms >= crate::steps::slow_ms();
    if !gate_half
        && !slow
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
    if slow {
        // A slow half says which steps took the time (crate::steps).
        let mut logged = row.clone();
        let over = crate::steps::over_budget(&took);
        if over.as_object().is_some_and(|o| !o.is_empty()) {
            logged["over_budget"] = over;
        }
        logged["took_ms"] = took;
        logged["ms"] = json!(ms);
        crate::runlog::write(&repo.project, half_name, &logged);
    } else if row.get("error").is_some() || !empty(&row) {
        crate::runlog::write(&repo.project, half_name, &row);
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
    registry: bool,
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
    let file = &crate::installed::start_run()?;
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
    // --config names one project's file; a run over the registry reads
    // each project's own.
    let explicit = if projects.len() == 1 { explicit } else { None };
    let registered: Vec<String> = crate::home::projects()
        .map(|l| l.into_iter().map(|p| p.name).collect())
        .unwrap_or_default();
    let sh = crate::run_projects::Shared {
        explicit,
        json_mode,
        fixed,
        secs,
        max,
        longest: &longest,
        ticks: &ticks,
        stop: &stop,
        removed: std::sync::Mutex::new(Vec::new()),
        served: std::sync::Mutex::new(Vec::new()),
        threads: std::sync::Mutex::new(Vec::new()),
    };
    std::thread::scope(|s| {
        let (sh, done) = (&sh, &done);
        for (repo, first) in projects {
            // Only a project registered when the run began follows the
            // registry (`aiq project remove`, `aiq project pause`).
            let watched = registered.contains(&repo.project);
            crate::run_projects::start(s, sh, repo.clone(), first.clone(), watched);
        }
        // A run over the registry also serves projects registered later.
        if registry {
            s.spawn(move || crate::run_projects::discover(s, sh, done));
        }
        // The samples, and the check whether the host role moved (it reads
        // aiq.db), on a thread of their own: on a busy PC a sample once
        // took up to 26 minutes, and the heartbeat behind it went stale
        // (2026-12-04). Each sample is bounded and stops at `stop`.
        s.spawn(move || {
            let relaxed = std::sync::atomic::Ordering::Relaxed;
            // A failed sample is said on stderr (aiq run's log), at most
            // once per 15 minutes: an event would need the same aiq.db.
            let mut said: Option<std::time::Instant> = None;
            // The CPU baseline belongs to this sampler alone.
            let mut cpu: crate::probe::CpuBase = None;
            loop {
                if crate::migrate::moved().ok().flatten().is_some() {
                    sh.stop.store(true, relaxed);
                }
                let owned = sh.now_cfg();
                let now_cfg: Vec<(&Repo, Config)> =
                    owned.iter().map(|(r, c)| (r, c.clone())).collect();
                // Older gate rows move to stored-once test keys, a few
                // at a time (crate::passed).
                if let Ok(c) = crate::db::open() {
                    let _ = crate::passed::convert_some(&c);
                }
                let ms = sh.longest.load(relaxed);
                match crate::telemetry::sample(&now_cfg, ms, sh.stop, &mut cpu) {
                    Ok(true) => {
                        // Only a written sample starts a new longest tick
                        // (unless a longer one ended meanwhile).
                        let _ = sh.longest.compare_exchange(ms, 0, relaxed, relaxed);
                    }
                    Ok(false) => {}
                    Err(e) => {
                        if said.is_none_or(|t| t.elapsed() >= Duration::from_secs(900)) {
                            eprintln!("aiq run: sample failed: {}", e.message);
                            said = Some(std::time::Instant::now());
                        }
                    }
                }
                let wake = std::time::Instant::now() + Duration::from_secs(secs.clamp(1, 60));
                while std::time::Instant::now() < wake {
                    if done.load(relaxed) || sh.stop.load(relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
        // A replaced exe file restarts the run like the restart file.
        s.spawn(move || file.watch(sh.stop, done));
        // The heartbeat, from this thread, which does nothing slow: it
        // writes one small file and looks for the restart file.
        let mut next_beat = std::time::Instant::now();
        loop {
            if std::time::Instant::now() >= next_beat {
                let now = crate::events::now_i64().to_string();
                let _ = std::fs::write(home.join("heartbeat"), &now);
                next_beat = std::time::Instant::now() + Duration::from_secs(secs.clamp(1, 60));
            }
            // A newer aiq.db than this aiq knows: restart like an update.
            if restart.exists() || crate::db::newer_seen() {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if !sh.any_alive() {
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let stopping = stop.load(std::sync::atomic::Ordering::Relaxed);
    // Restarting must never need aiq.db: a newer aiq may have moved it on.
    let moved = match crate::migrate::moved() {
        Ok(m) => m,
        Err(e) if stopping => {
            eprintln!(
                "aiq run: restarting without the host-role check: {}",
                e.message
            );
            None
        }
        Err(e) => return Err(e),
    };
    if let Some((addr, token, fp)) = moved {
        // The host role went to another PC: this one becomes its agent.
        drop(run);
        eprintln!("aiq run: the host role moved to {addr}; this PC joins it as an agent");
        let host = crate::client::Host::new(&addr, &token, &fp)?;
        return crate::agent::join(&host, 2, 7421);
    }
    if stopping {
        drop(run);
        if crate::db::newer_seen() && !crate::installed::knows_newer(&exe) {
            // Nothing newer to restart on: stop once and say so, rather
            // than fail every pass.
            return Err(crate::installed::newer_db_stop());
        }
        let _ = std::fs::remove_file(&restart);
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
pub fn refresh(repo: &Repo, cfg: &mut Config, explicit: Option<&str>) {
    let alarm = |msg: &str| crate::config_alarm::set(repo, msg);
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
            crate::config_alarm::fit(repo, cfg);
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
