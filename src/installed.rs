//! One aiq per PC. `<AIQ_HOME>/installed` names the exe that may run the
//! long-lived commands (`run`, `serve`, `agent`) and `update`. A second
//! copy that tries is refused, so an update can never reach one process and
//! miss another (2026-12-05: the dashboard ran 0.8.1 from one copy while
//! `aiq run` kept restarting on 0.7.2 from another, for about 12 hours).
//!
//! Each long-lived aiq also notes its exe file and restarts when that file
//! is replaced ([`Exe`]), and `aiq run` writes `<AIQ_HOME>/run.json` with
//! its version, so the dashboard can say when the run is on another one.

use crate::error::{AiqError, Result};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

fn record() -> Result<PathBuf> {
    Ok(crate::home::dir()?.join("installed"))
}

/// Paths compared the way the file system does: resolved, and on Windows
/// without regard to case.
fn same(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let s = p.to_string_lossy().to_string();
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    norm(a) == norm(b)
}

fn inside(exe: &Path, dir: &Path) -> bool {
    match (std::fs::canonicalize(exe), std::fs::canonicalize(dir)) {
        (Ok(e), Ok(d)) => {
            if cfg!(windows) {
                let (e, d) = (
                    e.to_string_lossy().to_lowercase(),
                    d.to_string_lossy().to_lowercase(),
                );
                Path::new(&e).starts_with(Path::new(&d))
            } else {
                e.starts_with(d)
            }
        }
        _ => false,
    }
}

fn version_of(exe: &Path) -> String {
    crate::update::probe(exe)
        .ok()
        .and_then(|v| v["version"].as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown version".to_string())
}

/// The PC's aiq, if one is recorded and its file is still there.
pub fn recorded() -> Option<PathBuf> {
    let text = std::fs::read_to_string(record().ok()?).ok()?;
    let p = PathBuf::from(text.trim());
    if text.trim().is_empty() {
        return None;
    }
    // While an update swaps the exe the file is briefly missing: the record
    // still stands.
    (p.is_file() || swapping()).then_some(p)
}

fn swap_file() -> Option<PathBuf> {
    crate::home::dir().ok().map(|h| h.join("updating"))
}

/// True while an update or rollback swaps the exe (a marker younger than
/// two minutes, so one left by a crash does not count for long).
fn swapping() -> bool {
    swap_file()
        .and_then(|f| std::fs::metadata(f).ok()?.modified().ok())
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|age| age < std::time::Duration::from_secs(120))
}

/// Marks an exe swap for its lifetime.
pub struct Swap(Option<PathBuf>);

impl Swap {
    pub fn begin() -> Swap {
        let f = swap_file();
        if let Some(f) = &f {
            let _ = std::fs::write(f, "");
        }
        Swap(f)
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        if let Some(f) = &self.0 {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// True once this process met a newer aiq.db and the exe at its own path
/// knows a newer schema than it does: time to restart on that exe.
pub fn newer_db_and_exe() -> bool {
    crate::db::newer_seen() && crate::update::current().is_ok_and(|p| knows_newer(&p))
}

/// True when the aiq at `exe` knows a newer aiq.db schema than this one.
pub fn knows_newer(exe: &Path) -> bool {
    crate::update::probe(exe)
        .ok()
        .and_then(|v| v["schema"].as_u64())
        .is_some_and(|s| s > crate::db::schema() as u64)
}

/// True when this exe is the PC's aiq, or no aiq is recorded yet.
pub fn is_this() -> bool {
    match (recorded(), crate::update::current()) {
        (Some(r), Ok(me)) => same(&r, &me),
        (None, _) => true,
        (Some(_), Err(_)) => false,
    }
}

/// Checks that this exe is the PC's aiq before `command` runs; records it
/// when no aiq is recorded yet (or the recorded file is gone).
pub fn check(command: &str) -> Result<()> {
    let me = crate::update::current()?;
    let mine = env!("CARGO_PKG_VERSION");
    // A copy inside a project's repository is never the PC's aiq: an
    // update would reach that project's copy and nothing else.
    for p in crate::home::projects().unwrap_or_default() {
        if inside(&me, &p.path) {
            let next = match recorded() {
                Some(r) => format!("\"{}\" {command}", r.display()),
                None => {
                    "install aiq once outside every project (INSTALL.md, step 1), then run that one"
                        .to_string()
                }
            };
            return Err(AiqError::new(
                "REFUSED",
                format!(
                    "{} (aiq {mine}) is inside project {}'s repository; aiq runs from one installed copy per PC",
                    me.display(),
                    p.name
                ),
            )
            .next(next));
        }
    }
    match recorded() {
        Some(r) if !same(&r, &me) => Err(AiqError::new(
            "REFUSED",
            format!(
                "this is {} (aiq {mine}); this PC's aiq is {} ({})",
                me.display(),
                r.display(),
                version_of(&r)
            ),
        )
        .next(format!(
            "\"{0}\" {command}; or, to install this copy's version as the PC's aiq: \"{0}\" update --from \"{1}\", then delete {1}",
            r.display(),
            me.display()
        ))),
        Some(_) => Ok(()),
        None => {
            // A record that cannot be written never stops aiq: the next
            // long-lived command tries again.
            if let Ok(r) = record() {
                let _ = std::fs::write(r, format!("{}\n", me.display()));
            }
            Ok(())
        }
    }
}

/// An exe file as it was when this process started: replaced means a new
/// aiq is in place and this process should restart on it.
pub struct Exe {
    path: PathBuf,
    seen: Option<Stamp>,
}

/// Size, modified time and creation time. Windows keeps the modified time
/// of a copied file, so a copy of a same-sized build is told apart by its
/// creation time (where the file system has one).
type Stamp = (u64, std::time::SystemTime, Option<std::time::SystemTime>);

fn stamp(p: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?, m.created().ok()))
}

impl Exe {
    pub fn now() -> Result<Exe> {
        let path = crate::update::current()?;
        let seen = stamp(&path);
        Ok(Exe { path, seen })
    }

    /// True once the file was replaced by one that answers as aiq. A file
    /// caught half-written, missing or not aiq is not a reason to restart.
    pub fn replaced(&self) -> bool {
        let now = stamp(&self.path);
        if now.is_none() || now == self.seen {
            return false;
        }
        // Let a copy that is still being written settle first.
        std::thread::sleep(std::time::Duration::from_millis(500));
        stamp(&self.path) == now && crate::update::probe(&self.path).is_ok()
    }

    /// `aiq run`'s watcher, on a thread of its own: looking at a replaced
    /// file runs it (`version --json`), which must never hold up the
    /// heartbeat. Sets `stop` once the file was replaced.
    pub fn watch(&self, stop: &AtomicBool, done: &AtomicBool) {
        loop {
            let wake = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < wake {
                if done.load(Relaxed) || stop.load(Relaxed) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if self.replaced() {
                stop.store(true, Relaxed);
            }
        }
    }
}

/// `aiq run` starting: writes which aiq the run is (the dashboard
/// compares) and notes its exe file as it is now.
pub fn start_run() -> Result<Exe> {
    write_run()?;
    Exe::now()
}

fn write_run() -> Result<()> {
    let v = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "exe": crate::update::current()?.to_string_lossy(),
        "pid": std::process::id(),
        "started_ms": crate::events::now_i64(),
    });
    std::fs::write(crate::home::dir()?.join("run.json"), v.to_string())?;
    Ok(())
}

/// The version facts the dashboard and `aiq status` show: the run's
/// version, this aiq's, and an update waiting for the run to restart.
/// A missing or unreadable run.json is just unknown, never an error.
pub fn versions() -> Value {
    let home = crate::home::dir().ok();
    let run: Value = home
        .as_ref()
        .and_then(|h| std::fs::read_to_string(h.join("run.json")).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    // An update made while no run was going also leaves the restart file:
    // it waits only when it is newer than the run that is going.
    let started = run["started_ms"].as_i64();
    let waiting = home.as_ref().and_then(|h| {
        let f = h.join("restart");
        let at = std::fs::metadata(&f)
            .ok()?
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis();
        let at = i64::try_from(at).ok()?;
        if started.is_none_or(|s| at < s) {
            return None;
        }
        std::fs::read_to_string(&f)
            .ok()
            .map(|t| t.trim().to_string())
    });
    let this = env!("CARGO_PKG_VERSION");
    let run_version = run["version"].as_str();
    let alarm = match (run_version, &waiting) {
        (_, Some(w)) => Some(format!(
            "an update is waiting ({w}): aiq run restarts on it when its current tick and gates end"
        )),
        (Some(r), None) if r != this => Some(format!(
            "aiq run is on {r} but this aiq is {this}: restart aiq run, or run aiq update"
        )),
        _ => None,
    };
    // Any other long-lived aiq on another version (a dashboard, an agent).
    let live = crate::live::list(true);
    let alarm = alarm.or_else(|| {
        live.iter()
            .find(|v| v["version"].as_str().is_some_and(|x| x != this))
            .map(|v| {
                format!(
                    "aiq {} (pid {}) is on {} but this aiq is {this}: restart it",
                    v["role"].as_str().unwrap_or("?"),
                    v["pid"],
                    v["version"].as_str().unwrap_or("?")
                )
            })
    });
    json!({
        "this": this,
        "run": run_version,
        "installed": recorded().map(|p| p.to_string_lossy().to_string()),
        "update_waiting": waiting,
        "live": live,
        "alarm": alarm,
    })
}

/// The Bridge's Machines tile: stopped, ticking (with the run's version),
/// or which part runs an older aiq.
pub fn machines_tile(run: &Value) -> (String, String, &'static str) {
    if let Some(a) = run["aiq"]["alarm"].as_str()
        && run["stale"] != true
    {
        return ("Version".into(), a.to_string(), "warn");
    }
    let stale = run["stale"] == true;
    let when = run["minutes_ago"]
        .as_u64()
        .map_or("aiq run never ticked".to_string(), |m| {
            format!("last tick {m} min ago")
        });
    let version = run["aiq"]["run"]
        .as_str()
        .map_or(String::new(), |v| format!(", aiq {v}"));
    (
        if stale { "Stopped" } else { "Ticking" }.into(),
        format!("{}, {when}{version}", crate::telemetry::host()),
        if stale { "bad" } else { "ok" },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_inside_its_folder_only() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("installed-{}", std::process::id()));
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("tools")).unwrap();
        std::fs::create_dir_all(base.join("repo2")).unwrap();
        let exe = repo.join("tools").join("aiq");
        std::fs::write(&exe, "x").unwrap();
        let other = base.join("repo2").join("aiq");
        std::fs::write(&other, "x").unwrap();
        assert!(inside(&exe, &repo));
        assert!(!inside(&other, &repo), "a sibling with a longer name");
        assert!(same(
            &exe,
            &repo.join("tools").join("..").join("tools").join("aiq")
        ));
        assert!(!same(&exe, &other));
        let _ = std::fs::remove_dir_all(&base);
    }
}
