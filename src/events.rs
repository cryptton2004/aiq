//! The append-only event log (design §12): one JSON line per transition in
//! `<git-common-dir>/aiq/events.jsonl`. S3 moves it into aiq.db; until then
//! this file is the record, and it is never rewritten.

use crate::config::Repo;
use crate::error::Result;
use serde_json::{Value, json};
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Appends one event. `kind` names the transition (`integrate`, `publish`,
/// ...), `to` the state it ended in, `data` anything else worth keeping.
pub fn append(repo: &Repo, issue: Option<&str>, kind: &str, to: &str, data: Value) -> Result<()> {
    let e = json!({
        "at_ms": now_ms() as u64,
        "project": repo.name,
        "issue": issue,
        "kind": kind,
        "to": to,
        "data": data,
    });
    let path = repo.state_dir()?.join("events.jsonl");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(f, "{e}")?;
    Ok(())
}
