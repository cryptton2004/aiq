//! The gate canary (design §16, item 26): on a schedule, aiq runs the
//! project's gate on a commit known to fail it (`canary_commit`). A gate
//! that passes it can no longer be trusted to catch anything, so that
//! raises an alarm the owner sees in `aiq status` until a later canary run
//! fails as it should. No model is called.
//!
//! It runs at most every `canary_hours` (default 24), after integration in
//! a tick, in the gate worktree, under the gate lock.

use crate::config::{Config, Repo};
use crate::db;
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::reconcile::short;
use crate::{gate, git, queue};
use serde_json::{Value, json};

const LAST: &str = "canary_last";
const ALARM: &str = "canary_alarm";

/// Runs the canary if one is configured and due. `None` when it did not run.
pub fn maybe(repo: &Repo, cfg: &Config) -> Result<Option<Value>> {
    let Some(want) = cfg.values.get("canary_commit") else {
        return Ok(None);
    };
    let hours = cfg.number("canary_hours", 24)?;
    let c = db::open()?;
    let last = db::kv_get(&c, &repo.project, LAST)?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let every = i64::try_from(hours.saturating_mul(3_600_000)).unwrap_or(i64::MAX);
    if now_i64() - last < every {
        return Ok(None);
    }
    let Some(commit) = git::commit(&repo.root, want)? else {
        return Err(AiqError::config(format!(
            "canary_commit '{want}' is not a commit in this repository"
        ))
        .next("point canary_commit at a commit (or tag) the gate must fail"));
    };
    let _gate = queue::file_lock(
        repo,
        "gate.lock",
        "another aiq is integrating in this repository",
    )?;
    let wt = gate::worktree(repo, cfg)?;
    let dir = gate::run_dir(repo, "canary")?;
    gate::checkout(&wt, &commit)?;
    let env = [
        ("GATE_CITED_TESTS", String::new()),
        ("AIQ_CANARY", "1".to_string()),
    ];
    let Some(ran) = gate::run(repo, cfg, "gate", &wt, &dir, &env, &mut |_| Ok(()))? else {
        return Ok(None);
    };
    let log = ran.log.to_string_lossy().to_string();
    db::kv_set(&c, &repo.project, LAST, &now_i64().to_string())?;
    let passed = ran.code == Some(0);
    events::append(
        repo,
        None,
        "canary",
        if passed { "passed" } else { "failed" },
        json!({"commit": commit, "code": ran.code, "seconds": ran.seconds, "log": log}),
    )?;
    if passed {
        let msg = format!(
            "the gate passed the canary commit {}, which it must fail: it may be catching nothing (log {log})",
            short(&commit)
        );
        let parts = json!({"headline": "The gate passed a commit it must fail",
            "happened": format!("The gate passed the canary commit {}, a commit known to fail it.", short(&commit)),
            "cause": "The gate may be catching nothing: its tests may be skipped, missing or always passing.",
            "next": "Read the gate log, fix the gate, and the alarm clears on the next canary run that fails.",
            "log": log});
        raise(&c, &repo.project, ALARM, &msg, &parts)?;
        return Ok(Some(
            json!({"state": "alarm", "commit": commit, "reason": msg}),
        ));
    }
    raise(&c, &repo.project, ALARM, "", &Value::Null)?;
    Ok(Some(
        json!({"state": "ok", "commit": commit, "code": ran.code}),
    ))
}

/// Sets a standing alarm: its message (empty clears it) and, for the
/// dashboard, the same alarm split into a headline, what happened, the
/// likely cause and the next step (key `<key>_parts`).
pub fn raise(
    c: &rusqlite::Connection,
    project: &str,
    key: &str,
    msg: &str,
    parts: &Value,
) -> Result<()> {
    db::kv_set(c, project, key, msg)?;
    let parts = if msg.is_empty() || parts.is_null() {
        String::new()
    } else {
        parts.to_string()
    };
    db::kv_set(c, project, &format!("{key}_parts"), &parts)
}

/// A standing alarm's parts (see `raise`), if it was raised with them.
pub fn parts(repo: &Repo, kind: &str) -> Result<Option<Value>> {
    let key = match kind {
        "canary" => ALARM,
        "boot" => "boot_alarm",
        _ => return Ok(None),
    };
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, &format!("{key}_parts"))?
        .and_then(|p| serde_json::from_str::<Value>(&p).ok())
        .filter(Value::is_object))
}

/// Standing alarms the owner must see (kind, message): the canary's and
/// the start-up cost's (`boot_budget`) and a config `aiq run` cannot read.
pub fn standing(repo: &Repo) -> Result<Vec<(&'static str, String)>> {
    let c = db::open()?;
    let mut out = Vec::new();
    for (kind, key) in [
        ("canary", ALARM),
        ("boot", "boot_alarm"),
        ("config", crate::tick::CONFIG_ALARM),
    ] {
        if let Some(m) = db::kv_get(&c, &repo.project, key)?.filter(|m| !m.is_empty()) {
            out.push((kind, m));
        }
    }
    Ok(out)
}
