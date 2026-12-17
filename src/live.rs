//! Which aiq processes are alive on this PC, and on which aiq.db schema.
//! Each long-lived aiq (`run`, `serve`, `agent`) writes
//! `<AIQ_HOME>/live/<role>-<pid>.json` and holds an OS lock on the
//! `.lock` beside it for its whole life: a lock that can be taken means the
//! process is gone, so a crash or a reused pid never counts as alive.
//! [`fence`] keeps a newer aiq from migrating aiq.db under an older one.

use crate::error::{AiqError, Result};
use serde_json::{Value, json};
use std::path::PathBuf;

fn dir() -> Result<PathBuf> {
    let d = crate::home::dir()?.join("live");
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// This process's entry; dropping it removes the entry.
pub struct Live {
    lock: Option<crate::queue::Lock>,
    stem: PathBuf,
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.stem.with_extension("json"));
        // The lock goes first: Windows does not remove a file held open.
        self.lock.take();
        let _ = std::fs::remove_file(self.stem.with_extension("lock"));
    }
}

/// Registers this process as `role`. Never stops the caller: `None` when
/// the entry cannot be written (said on stderr).
pub fn announce(role: &str) -> Option<Live> {
    let made = (|| -> Result<Live> {
        let stem = dir()?.join(format!("{role}-{}", std::process::id()));
        let lock = crate::queue::lock_at(&stem.with_extension("lock"), "taken")?;
        let me = json!({
            "role": role, "pid": std::process::id(),
            "version": env!("CARGO_PKG_VERSION"), "schema": crate::db::schema(),
            "exe": crate::update::current()?.to_string_lossy(),
            "started_ms": crate::events::now_i64(),
        });
        std::fs::write(stem.with_extension("json"), me.to_string())?;
        Ok(Live {
            lock: Some(lock),
            stem,
        })
    })();
    match made {
        Ok(l) => Some(l),
        Err(e) => {
            eprintln!("aiq {role}: cannot record itself as running: {}", e.message);
            None
        }
    }
}

/// Every other live aiq process. Entries whose process is gone are removed.
pub fn others() -> Vec<Value> {
    list(false)
}

/// Every live aiq process, this one too when `with_me`.
pub fn list(with_me: bool) -> Vec<Value> {
    let Ok(d) = dir() else { return Vec::new() };
    let mut out = Vec::new();
    for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let Some(v) = std::fs::read_to_string(&p)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            continue;
        };
        let me = v["pid"].as_u64() == Some(u64::from(std::process::id()));
        if me && !with_me {
            continue;
        }
        let lock = p.with_extension("lock");
        let alive = me || (lock.exists() && crate::queue::lock_at(&lock, "taken").is_err());
        if alive {
            out.push(v);
        } else {
            let _ = std::fs::remove_file(&p);
            let _ = std::fs::remove_file(&lock);
        }
    }
    out.sort_by_key(|v| v["started_ms"].as_i64().unwrap_or(0));
    out
}

/// How long a newer aiq waits for older ones to restart before it
/// migrates anyway (then they restart on meeting the newer schema).
fn wait_ms() -> i64 {
    60 * i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000)
}

fn names(list: &[Value]) -> String {
    list.iter()
        .map(|v| {
            format!(
                "aiq {} {} (pid {})",
                v["role"].as_str().unwrap_or("?"),
                v["version"].as_str().unwrap_or("?"),
                v["pid"]
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Before this aiq migrates aiq.db from `at` to `want`: `Ok` when no live
/// aiq is on an older schema (or they have had [`wait_ms`] to restart).
/// Otherwise it asks them to restart (the `restart` marker `aiq run`
/// watches) and answers `BUSY`, so the old ones finish their work on the
/// schema they know and the restarted run migrates. Only the PC's installed
/// aiq asks or outwaits them: another copy never moves the db under them.
pub fn fence(at: usize, want: usize) -> Result<()> {
    let older: Vec<Value> = others()
        .into_iter()
        .filter(|v| v["schema"].as_u64().unwrap_or(0) < want as u64)
        .collect();
    let mark = crate::home::dir()?.join("migrate-wait");
    if older.is_empty() {
        let _ = std::fs::remove_file(&mark);
        return Ok(());
    }
    let ours = crate::installed::is_this();
    if ours {
        let restart = crate::update::restart_file()?;
        if !restart.exists() {
            let _ = std::fs::write(
                &restart,
                format!(
                    "aiq.db schema {want} waits: restart on {}\n",
                    env!("CARGO_PKG_VERSION")
                ),
            );
        }
        if !mark.exists() {
            let _ = std::fs::write(&mark, crate::events::now_i64().to_string());
        }
        let since = std::fs::read_to_string(&mark)
            .ok()
            .and_then(|t| t.trim().parse::<i64>().ok())
            .unwrap_or_else(crate::events::now_i64);
        if crate::events::now_i64() - since >= wait_ms() {
            eprintln!(
                "aiq: migrating aiq.db to schema {want} after waiting for {}",
                names(&older)
            );
            let _ = std::fs::remove_file(&mark);
            return Ok(());
        }
    }
    let next = if ours {
        "wait: aiq run restarts on this version after its current tick, then aiq.db is updated"
            .to_string()
    } else {
        match crate::installed::recorded() {
            Some(r) => format!("use this PC's aiq: \"{}\"", r.display()),
            None => "stop the older aiq, then run the command again".to_string(),
        }
    };
    Err(AiqError::new(
        "BUSY",
        format!(
            "aiq.db is at schema {at}; this aiq ({}) needs {want}, and {} still runs on the older one",
            env!("CARGO_PKG_VERSION"),
            names(&older)
        ),
    )
    .retryable()
    .next(next))
}
