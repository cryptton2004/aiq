//! Sharing one PC between projects (design §12): free worker slots under the
//! machine-wide cap go first to the project with the least recent worker
//! time for its `weight`, and gates of different projects run at once
//! unless they share a named `gate_resources` entry.

use crate::config::Config;
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::now_i64;
use crate::home;
use crate::queue::{self, Lock};
use rusqlite::params;
use std::time::{Duration, Instant};

/// Recent worker time is counted over this window.
const WINDOW: i64 = 24 * 3_600_000;
/// A project's demand (ready work, set by `aiq run`'s sample) counts this long.
const DEMAND_FRESH: i64 = 5 * 60_000;

/// Worker milliseconds (every job but gates) in the last 24 h.
fn worker_ms(c: &rusqlite::Connection, project: &str, now: i64) -> Result<i64> {
    let from = now - WINDOW;
    c.query_row(
        "SELECT COALESCE(SUM(MIN(COALESCE(ended, ?3), ?3) - MAX(started, ?2)), 0)
         FROM jobs WHERE project = ?1 AND kind != 'gate' AND started IS NOT NULL
         AND (ended IS NULL OR ended >= ?2)",
        params![project, from, now],
        |r| r.get(0),
    )
    .db()
}

fn weight_of(projects: &[home::Project], name: &str) -> u64 {
    projects
        .iter()
        .find(|p| p.name == name)
        .map_or(1, |p| p.weight.max(1))
}

/// Recent worker time divided by the project's weight: lower goes first.
pub fn share(project: &str) -> Result<f64> {
    let c = db::open()?;
    let all = home::projects()?;
    Ok(worker_ms(&c, project, now_i64())? as f64 / weight_of(&all, project) as f64)
}

/// `aiq run` records whether the project has ready work it could build.
pub fn set_demand(project: &str, wants: bool) -> Result<()> {
    let c = db::open()?;
    let v = if wants {
        now_i64().to_string()
    } else {
        String::new()
    };
    db::kv_set(&c, project, "demand", &v)
}

/// Another project as the fair share sees it.
pub struct Other {
    pub name: String,
    pub share: f64,
    pub wants: bool,
    pub running: i64,
}

/// The projects a free slot is kept for: each that wants work, runs
/// nothing, and has had less worker time for its weight than `ours`.
pub fn hungrier(ours: f64, others: &[Other]) -> Vec<String> {
    others
        .iter()
        .filter(|o| o.wants && o.running == 0 && o.share < ours)
        .map(|o| o.name.clone())
        .collect()
}

/// The slots kept for hungrier projects, by name.
pub fn kept_for_others(project: &str) -> Result<Vec<String>> {
    let c = db::open()?;
    let now = now_i64();
    let all = home::projects()?;
    let ours = worker_ms(&c, project, now)? as f64 / weight_of(&all, project) as f64;
    let mut others = Vec::new();
    for p in all.iter().filter(|p| p.name != project) {
        let demand = db::kv_get(&c, &p.name, "demand")?
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        let running: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind != 'gate'
                 AND state IN ('starting', 'running')",
                params![p.name],
                |r| r.get(0),
            )
            .db()?;
        others.push(Other {
            name: p.name.clone(),
            share: worker_ms(&c, &p.name, now)? as f64 / p.weight.max(1) as f64,
            wants: now - demand < DEMAND_FRESH,
            running,
        });
    }
    Ok(hungrier(ours, &others))
}

/// Locks every resource the gate names (`gate_resources`) in `AIQ_HOME`,
/// waiting while another project's gate holds one, up to the gate's own
/// time limit.
pub fn gate_resources(cfg: &Config) -> Result<Vec<Lock>> {
    let names: Vec<String> = cfg
        .get("gate_resources", "")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let wait = Duration::from_secs(cfg.num("gate_timeout_minutes")? * 60);
    let home = home::dir()?;
    let mut held = Vec::new();
    let mut sorted = names.clone();
    sorted.sort();
    sorted.dedup();
    for n in sorted {
        if !n
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(AiqError::usage(format!(
                "gate_resources: '{n}' is not a name (letters, digits, - and _)"
            )));
        }
        let busy = format!("gate resource {n} is held by another project's gate");
        held.push(wait_lock(
            &home.join(format!("gate-{n}.lock")),
            &busy,
            wait,
        )?);
    }
    Ok(held)
}

/// Every `aiq run` project thread dispatches under this lock, so two
/// projects never both take the machine's last free slot.
pub fn dispatch_lock() -> Result<Lock> {
    wait_lock(
        &home::dir()?.join("dispatch.lock"),
        "another project is dispatching",
        Duration::from_secs(120),
    )
}

/// The lock file `path`, waited for at most `wait`; then BUSY with `busy`.
pub fn wait_lock(path: &std::path::Path, busy: &str, wait: Duration) -> Result<Lock> {
    let began = Instant::now();
    loop {
        match queue::lock_at(path, busy) {
            Ok(l) => return Ok(l),
            Err(e) if e.code == "BUSY" && began.elapsed() < wait => {
                std::thread::sleep(Duration::from_millis(500));
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(name: &str, share: f64, wants: bool, running: i64) -> Other {
        Other {
            name: name.into(),
            share,
            wants,
            running,
        }
    }

    #[test]
    fn a_slot_is_kept_only_for_a_hungrier_waiting_project() {
        let others = [
            o("web", 10.0, true, 0),   // less time, wants work: kept
            o("docs", 10.0, false, 0), // nothing ready
            o("api", 10.0, true, 1),   // already running
            o("big", 500.0, true, 0),  // had more time than us
        ];
        assert_eq!(hungrier(100.0, &others), vec!["web".to_string()]);
        assert!(hungrier(1.0, &others).is_empty());
    }

    #[test]
    fn a_shared_gate_resource_waits_for_the_other_gate() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/share-lock");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("gate-db-{}.lock", std::process::id()));
        let first = wait_lock(&path, "busy", Duration::from_secs(1)).unwrap();
        let began = Instant::now();
        let e = wait_lock(&path, "busy", Duration::from_millis(600))
            .err()
            .unwrap();
        assert_eq!(e.code, "BUSY");
        assert!(began.elapsed() >= Duration::from_millis(500));
        drop(first);
        assert!(wait_lock(&path, "busy", Duration::from_secs(1)).is_ok());
    }
}
