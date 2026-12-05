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
    (!text.trim().is_empty() && p.is_file()).then_some(p)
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
            "\"{0}\" {command}; or, to make this copy the PC's aiq: \"{0}\" update --from \"{1}\", then delete {1}",
            r.display(),
            me.display()
        ))),
        Some(_) => Ok(()),
        None => {
            std::fs::write(record()?, format!("{}\n", me.display()))?;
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
}

/// Written by `aiq run` at start: which aiq the run is.
pub fn write_run() -> Result<()> {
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
    let waiting = home
        .as_ref()
        .and_then(|h| std::fs::read_to_string(h.join("restart")).ok())
        .map(|t| t.trim().to_string());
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
    json!({
        "this": this,
        "run": run_version,
        "installed": recorded().map(|p| p.to_string_lossy().to_string()),
        "update_waiting": waiting,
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
