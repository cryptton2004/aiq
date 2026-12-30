//! The ait aiq ships: the release named in `tools/aiq/ait-version` (the one
//! aiq's own tests run), kept under `<AIQ_HOME>/ait/<tag>/` and fetched by
//! aiq itself from the public ait releases, checked against their sha256.
//! A project with no ait of its own (no registry pin, no config `ait`, no
//! `AIT_EXE`) uses it instead of `ait` on PATH, so every such project runs
//! the same, current ait, and it moves on with aiq's updates. One project
//! ran an old ait of its own whose calls hung up to 120 s (2026-12-16).
//!
//! A tracker is never moved to another ait silently: before a project's
//! first call by this ait, aiq backs its tracker up with the ait it used
//! before (or this one when there was none), and keeps the old one if that
//! fails. A project whose own ait is older than this one is named on Waits
//! on me and in `aiq status`.

use crate::config::Repo;
use crate::db;
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

const PINNED: &str = include_str!("../tools/aiq/ait-version");
const EXE: &str = std::env::consts::EXE_SUFFIX;
/// How long a failed download is not tried again (ms).
const RETRY_MS: i64 = 60 * 60_000;

/// The pinned release tag, such as `v0.3.5`.
pub fn tag() -> &'static str {
    PINNED.trim()
}

/// The pinned version, such as `0.3.5`.
pub fn version() -> &'static str {
    tag().trim_start_matches('v')
}

/// Where the pinned ait lives: `<AIQ_HOME>/ait/<tag>/`, or
/// `AIQ_TEST_AIT_HOME` in tests (a folder holding a prepared ait).
fn dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var("AIQ_TEST_AIT_HOME")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        return Ok(PathBuf::from(d));
    }
    Ok(crate::home::dir()?.join("ait").join(tag()))
}

/// The pinned ait, fetched first when it is missing. `None` when it is
/// not there and cannot be fetched now (tried again after an hour).
pub fn exe() -> Option<PathBuf> {
    let d = dir().ok()?;
    let exe = d.join(format!("ait{EXE}"));
    if exe.is_file() {
        return Some(exe);
    }
    if std::env::var("AIQ_TEST_AIT_HOME").is_ok() {
        return None;
    }
    let c = db::open().ok()?;
    let tried = db::kv_get(&c, "*", "ait_fetch_failed")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok());
    if tried.is_some_and(|t| now_i64() - t < RETRY_MS) {
        return None;
    }
    match fetch(&d) {
        Ok(()) => Some(exe),
        Err(e) => {
            let _ = db::kv_set(&c, "*", "ait_fetch_failed", &now_i64().to_string());
            crate::console::say(
                crate::console::Tone::Bad,
                &format!("aiq: could not fetch ait {}: {}", tag(), e.message),
            );
            None
        }
    }
}

/// Downloads the pinned release for this platform into `into`.
fn fetch(into: &std::path::Path) -> Result<()> {
    let os = if cfg!(windows) {
        "windows-x64"
    } else {
        "linux-x64"
    };
    let name = format!("ait-{}-{os}", tag());
    let base = format!(
        "https://github.com/cryptton2004/ait/releases/download/{}/{name}.zip",
        tag()
    );
    let work = crate::update::work_dir("ait")?;
    let zip = crate::update::fetch_checked(&base, &format!("{base}.sha256"), &work)?;
    let x = work.join("x");
    crate::update::unpack(&zip, &x)?;
    let found = x.join(&name).join(format!("ait{EXE}"));
    let found = if found.is_file() {
        found
    } else {
        x.join(format!("ait{EXE}"))
    };
    if probe(&found).is_none() {
        return Err(AiqError::new(
            "REFUSED",
            format!("{name}.zip holds no ait that answers `version`"),
        ));
    }
    std::fs::create_dir_all(into)?;
    std::fs::copy(&found, into.join(format!("ait{EXE}")))?;
    Ok(())
}

/// `ait version --json` of a command line, within 10 s.
pub fn probe_words(words: &[String]) -> Option<Value> {
    let (first, rest) = words.split_first()?;
    let mut c = Command::new(first);
    c.args(rest)
        .args(["version", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let scratch = crate::home::dir().ok()?.join("tmp");
    let out = crate::proc::output_within(c, Some(Duration::from_secs(10)), &scratch).ok()??;
    serde_json::from_slice::<Value>(&out.stdout)
        .ok()
        .filter(|v| v["version"].is_string())
}

fn probe(exe: &std::path::Path) -> Option<Value> {
    probe_words(&[exe.to_string_lossy().to_string()])
}

/// Whether version `a` is older than `b` (dotted numbers).
pub fn older(a: &str, b: &str) -> bool {
    let n = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v')
            .split('.')
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    n(a) < n(b)
}

/// The version of a project's ait, asked at most once per command line
/// and program file change (kv `ait_version`).
pub fn project_version(project: &str, words: &[String]) -> Option<String> {
    let c = db::open().ok()?;
    let stamp = words
        .first()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let key = format!("{}|{stamp}", words.join(" "));
    let kept: Value = db::kv_get(&c, project, "ait_version")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    if kept["key"] == key.as_str() {
        return kept["version"].as_str().map(str::to_string);
    }
    let v = probe_words(words)?["version"].as_str()?.to_string();
    let _ = db::kv_set(
        &c,
        project,
        "ait_version",
        &json!({"key": key, "version": v}).to_string(),
    );
    Some(v)
}

/// A warning when `project`'s ait is older than the one aiq ships.
pub fn older_warning(repo: &Repo, words: &[String], from: &str) -> Option<String> {
    if from == "bundled" {
        return None;
    }
    let v = project_version(&repo.project, words)?;
    older(&v, version()).then(|| {
        format!(
            "{} uses ait {v} (from {from}), older than the ait aiq ships ({}): run \
             aiq project add {} --ait bundled, or update its own ait",
            repo.project,
            version(),
            repo.root.display()
        )
    })
}

/// Before a project's first call by the pinned ait: back its tracker up
/// with the ait it used before (`before`, if it answers), else with the
/// pinned one. `Ok(false)` keeps the project on `before`: the backup
/// failed, and the reason is an event.
pub fn switch_ok(repo: &Repo, pinned: &std::path::Path, before: &[String]) -> Result<bool> {
    let c = db::open()?;
    let used = db::kv_get(&c, &repo.project, "ait_used")?.unwrap_or_default();
    if used == tag() {
        return Ok(true);
    }
    let _lock = crate::queue::file_lock(
        repo,
        "ait-switch.lock",
        "another aiq is moving this project's tracker to aiq's ait",
    )?;
    if db::kv_get(&c, &repo.project, "ait_used")?.as_deref() == Some(tag()) {
        return Ok(true);
    }
    let old = probe_words(before).and_then(|v| v["version"].as_str().map(str::to_string));
    let by: Vec<String> = match &old {
        Some(_) => before.to_vec(),
        None => vec![pinned.to_string_lossy().to_string()],
    };
    let ran = backup(repo, &by);
    let ok = ran.is_ok();
    events::append(
        repo,
        None,
        "ait",
        if ok { "switched" } else { "switch-refused" },
        json!({"from": old, "to": version(), "backup": ran.as_ref().ok(),
            "reason": ran.as_ref().err()}),
    )?;
    if ok {
        db::kv_set(&c, &repo.project, "ait_used", tag())?;
    }
    Ok(ok)
}

/// `ait backup` by `words` in the project's checkout, within 10 minutes.
fn backup(repo: &Repo, words: &[String]) -> std::result::Result<Value, String> {
    let (first, rest) = words.split_first().ok_or("no ait")?;
    let mut c = Command::new(first);
    c.args(rest)
        .args(["backup", "--json"])
        .current_dir(&repo.root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let scratch = crate::home::dir().map_err(|e| e.message)?.join("tmp");
    let out = crate::proc::output_within(c, Some(Duration::from_secs(600)), &scratch)
        .map_err(|e| e.message)?
        .ok_or("ait backup did not finish within 10 minutes")?;
    if !out.status.success() {
        return Err(format!(
            "ait backup failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(serde_json::from_slice(&out.stdout).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert!(older("0.2.0", "0.3.5"));
        assert!(older("v0.3.4", "0.3.5"));
        assert!(!older("0.3.5", "v0.3.5"));
        assert!(!older("0.3.10", "0.3.9"));
        assert!(tag().starts_with('v'), "{}", tag());
    }
}
