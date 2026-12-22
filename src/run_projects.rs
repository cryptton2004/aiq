//! The projects one `aiq run` serves: one thread each, and, for a run over
//! the registry, the projects registered after it started (a project added
//! while a run was going was never ticked until a restart, 2026-12-04).
//!
//! Rules: at most one live thread per project. A project whose thread
//! ended because it was removed starts again once it is registered and
//! active again; one that ended its `--ticks` does not. Nothing new starts
//! once the run is stopping.

use crate::config::{Config, Repo};
use crate::error::Result;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::{Scope, ScopedJoinHandle};

/// A project's thread: its name, and whether it still runs.
type Alive = (String, Arc<AtomicBool>);
use std::time::Duration;

/// One project the run serves, and its config as its last tick read it
/// (the samples use it).
pub struct Served {
    pub repo: Repo,
    pub live: Mutex<Config>,
}

/// What every project thread shares.
pub struct Shared<'a> {
    pub explicit: Option<&'a str>,
    pub json_mode: bool,
    pub fixed: Option<u64>,
    pub secs: u64,
    pub max: Option<u64>,
    pub longest: &'a AtomicI64,
    pub ticks: &'a AtomicU64,
    pub stop: &'a AtomicBool,
    /// Projects whose thread ended because they were removed.
    pub removed: Mutex<Vec<String>>,
    /// Every project served (the sampler reads it).
    pub served: Mutex<Vec<Arc<Served>>>,
    /// The project threads, by project.
    pub threads: Mutex<Vec<Alive>>,
}

impl Shared<'_> {
    /// A project's tick interval: `--interval`, else its `tick_seconds`.
    pub fn every(&self, cfg: &Config) -> Result<u64> {
        match self.fixed {
            Some(s) => Ok(s),
            None => cfg.num("tick_seconds"),
        }
    }

    /// The served projects with their configs now.
    pub fn now_cfg(&self) -> Vec<(Repo, Config)> {
        let list = self.served.lock().map(|l| l.clone()).unwrap_or_default();
        list.iter()
            .map(|s| {
                let c = match s.live.lock() {
                    Ok(c) => c.clone(),
                    Err(e) => e.into_inner().clone(),
                };
                (s.repo.clone(), c)
            })
            .collect()
    }

    /// Is any project thread still running?
    pub fn any_alive(&self) -> bool {
        self.threads
            .lock()
            .map(|t| t.iter().any(|(_, a)| a.load(Relaxed)))
            .unwrap_or(false)
    }
}

/// Starts `repo`'s thread.
pub fn start<'scope, 'env>(
    s: &'scope Scope<'scope, 'env>,
    sh: &'scope Shared<'env>,
    repo: Repo,
    first: Config,
    watched: bool,
) {
    let served = Arc::new(Served {
        repo,
        live: Mutex::new(first.clone()),
    });
    let name = served.repo.project.clone();
    if let Ok(mut l) = sh.served.lock() {
        l.retain(|x| x.repo.project != name);
        l.push(served.clone());
    }
    let alive = Arc::new(AtomicBool::new(true));
    if let Ok(mut t) = sh.threads.lock() {
        t.retain(|(n, _)| n != &name);
        t.push((name, alive.clone()));
    }
    s.spawn(move || {
        if serve(sh, &served, first, watched)
            && let Ok(mut r) = sh.removed.lock()
        {
            r.push(served.repo.project.clone());
        }
        alive.store(false, Relaxed);
    });
}

/// One project's loop; true when it ended because it was removed.
fn serve(sh: &Shared<'_>, served: &Served, first: Config, watched: bool) -> bool {
    let repo = &served.repo;
    let mut removed = false;
    std::thread::scope(|inner| {
        let mut n = 0u64;
        let mut cfg = first;
        let mut gate: Option<ScopedJoinHandle<'_, ()>> = None;
        loop {
            n += 1;
            if n == 1 {
                crate::config_alarm::fit(repo, &cfg);
            } else {
                crate::tick::refresh(repo, &mut cfg, sh.explicit);
                if let Ok(mut m) = served.live.lock() {
                    *m = cfg.clone();
                }
            }
            let began = crate::events::now_i64();
            // A project removed from the registry is no longer served; a
            // paused one skips its ticks.
            let standing = if watched {
                crate::project::standing(&repo.project).unwrap_or(crate::project::Standing::Active)
            } else {
                crate::project::Standing::Active
            };
            if standing == crate::project::Standing::Removed {
                removed = true;
                break;
            }
            let skip = standing != crate::project::Standing::Active;
            // A new integration starts once the last one ended.
            if !skip && gate.as_ref().is_none_or(|g| g.is_finished()) {
                if let Some(g) = gate.take() {
                    let _ = g.join();
                }
                let c = cfg.clone();
                let json_mode = sh.json_mode;
                gate = Some(inner.spawn(move || crate::tick::one(repo, &c, n, json_mode, true)));
            }
            if !skip {
                crate::tick::one(repo, &cfg, n, sh.json_mode, false);
            }
            sh.longest
                .fetch_max(crate::events::now_i64() - began, Relaxed);
            sh.ticks.fetch_max(n, Relaxed);
            if sh.max.is_some_and(|m| n >= m) {
                break;
            }
            // Sleep in slices, so an update's restart waits only for the
            // tick that is running, not for the next one.
            let secs = sh.every(&cfg).unwrap_or(sh.secs);
            if !nap(sh, secs.max(1)) {
                break;
            }
        }
    });
    removed
}

/// Sleeps `secs` in slices; false when the run is stopping.
fn nap(sh: &Shared<'_>, secs: u64) -> bool {
    let wake = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < wake {
        if sh.stop.load(Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !sh.stop.load(Relaxed)
}

/// For a run over the registry: every `secs`, starts a thread for each
/// registered, active project that has none (or whose thread ended because
/// it was removed). Ends with the run.
pub fn discover<'scope, 'env>(
    s: &'scope Scope<'scope, 'env>,
    sh: &'scope Shared<'env>,
    done: &AtomicBool,
) {
    // Each project that failed to load is said once.
    let mut said: Vec<String> = Vec::new();
    loop {
        if !nap(sh, sh.secs.clamp(1, 60)) || done.load(Relaxed) {
            return;
        }
        let Ok(list) = crate::home::projects() else {
            continue;
        };
        for p in list {
            let live = sh
                .threads
                .lock()
                .is_ok_and(|t| t.iter().any(|(n, a)| n == &p.name && a.load(Relaxed)));
            if live {
                continue;
            }
            let was_removed = sh.removed.lock().is_ok_and(|r| r.contains(&p.name));
            let known = sh
                .threads
                .lock()
                .is_ok_and(|t| t.iter().any(|(n, _)| n == &p.name));
            // A thread that ended its --ticks is not started again.
            if known && !was_removed {
                continue;
            }
            if crate::project::standing(&p.name).ok() != Some(crate::project::Standing::Active) {
                continue;
            }
            let loaded =
                Repo::discover(&p.path).and_then(|r| Config::load(&r, None).map(|c| (r, c)));
            match loaded {
                Ok((repo, cfg)) => {
                    if let Ok(mut r) = sh.removed.lock() {
                        r.retain(|n| n != &p.name);
                    }
                    let _ = crate::events::append(
                        &repo,
                        None,
                        "run",
                        "added",
                        json!({"reason": "registered while aiq run was going"}),
                    );
                    if sh.stop.load(Relaxed) || done.load(Relaxed) {
                        return;
                    }
                    start(s, sh, repo, cfg, true);
                }
                Err(e) if !said.contains(&p.name) => {
                    said.push(p.name.clone());
                    crate::console::say(
                        crate::console::Tone::Bad,
                        &format!("aiq run: cannot serve {} yet: {}", p.name, e.message),
                    );
                }
                Err(_) => {}
            }
        }
    }
}
