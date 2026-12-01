//! Claims aiq's own sessions still hold on closed issues. ait clears a
//! claim on `done`, but not when an issue is dropped (by the owner, or by
//! aiq when a review asks for changes); `ait check --git` then reports
//! `CLAIM_ON_CLOSED` and a push refuses. aiq releases such a claim as the
//! session that holds it, when it drops the issue and on every tick.
//!
//! A claim can also outlive its worker: a build stopped by a crash, a
//! reboot or a stopped `aiq run` blocks its issue for the owner, but the
//! claim stays live, so the owner's answer is refused (`NOT_CLAIMANT`).
//! Each tick (so also the first one after a restart), the dashboard's
//! answer and its link repair release such orphaned claims.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events;
use rusqlite::params;
use serde_json::{Value, json};

/// Issue states in which no claim should remain (as `ait check` counts them).
const CLOSED: &str = "dropped,done,released";

/// Releases each claim one of aiq's sessions holds on a closed issue, live
/// or with its lease run out. One row per claim released.
pub fn sweep(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let prefix = cfg.get("session_prefix", "aiq-");
    let v = ait.call(&["list", "--state", CLOSED, "--all", "--limit", "100000"])?;
    let mut rows = Vec::new();
    for i in v["issues"].as_array().into_iter().flatten() {
        let (Some(id), Some(session)) = (i["id"].as_str(), i["claim"]["session"].as_str()) else {
            continue;
        };
        if session.starts_with(&prefix) {
            rows.push(release(
                ait,
                repo,
                id,
                session,
                i["state"].as_str().unwrap_or(""),
            )?);
        }
    }
    Ok(rows)
}

/// After aiq or the owner dropped `id`: releases the claim if one of aiq's
/// sessions holds it.
pub fn release_dropped(ait: &Ait, repo: &Repo, cfg: &Config, id: &str) -> Result<()> {
    let show = ait.show(id)?;
    let prefix = cfg.get("session_prefix", "aiq-");
    if let Some(session) = show["claim"]["session"].as_str()
        && session.starts_with(&prefix)
    {
        release(
            ait,
            repo,
            id,
            session,
            show["issue"]["state"].as_str().unwrap_or(""),
        )?;
    }
    Ok(())
}

/// States that wait for the owner: a claim kept there blocks their answer.
const OWNERS: &str = "blocked,decision";

/// Live claims one of aiq's agent sessions holds on an issue waiting for
/// the owner, while no job of aiq's runs (or waits to be collected) as that
/// session: (issue, session, state).
pub fn orphans(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<(String, String, String)>> {
    let v = ait.call(&["list", "--state", OWNERS, "--claimed", "--limit", "100000"])?;
    let open = open_sessions(repo)?;
    let mut out = Vec::new();
    for i in v["issues"].as_array().into_iter().flatten() {
        let (Some(id), Some(session)) = (i["id"].as_str(), i["claim"]["session"].as_str()) else {
            continue;
        };
        if crate::guard::is_agent(cfg, session) && !open.iter().any(|s| s == session) {
            let state = i["state"].as_str().unwrap_or("").to_string();
            out.push((id.to_string(), session.to_string(), state));
        }
    }
    Ok(out)
}

/// Releases every orphaned claim (see [`orphans`]). One row per claim.
pub fn sweep_orphans(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for (id, session, state) in orphans(ait, repo, cfg)? {
        rows.push(orphan(ait, repo, &id, &session, &state)?);
    }
    Ok(rows)
}

/// Before the owner writes to `id`: releases an orphaned claim on it.
pub fn free_for_owner(ait: &Ait, repo: &Repo, cfg: &Config, id: &str) -> Result<()> {
    // Not from aiq serve's memory: a tick may have just blocked it.
    let show = ait.fresh(&["show", id])?;
    let (Some(session), state) = (
        show["claim"]["session"].as_str(),
        show["issue"]["state"].as_str().unwrap_or(""),
    ) else {
        return Ok(());
    };
    if show["claim"]["status"] == "live"
        && OWNERS.split(',').any(|s| s == state)
        && crate::guard::is_agent(cfg, session)
        && !open_sessions(repo)?.iter().any(|s| s == session)
    {
        orphan(ait, repo, id, session, state)?;
    }
    Ok(())
}

fn orphan(ait: &Ait, repo: &Repo, id: &str, session: &str, state: &str) -> Result<Value> {
    ait.as_session(session).call(&["release", id])?;
    events::append(
        repo,
        Some(id),
        "claim",
        "released",
        json!({"session": session, "state": state, "reason": "no worker holds it"}),
    )?;
    Ok(json!({"issue": id, "state": "released",
        "reason": format!("{session} held it with no worker running: released so the owner can answer")}))
}

/// The sessions of this project's jobs that run or wait to be collected.
fn open_sessions(repo: &Repo) -> Result<Vec<String>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT DISTINCT session FROM jobs WHERE project = ?1 AND session IS NOT NULL
             AND state IN ('starting', 'running', 'exited', 'paused')",
        )
        .db()?;
    let rows = st
        .query_map(params![repo.project], |r| r.get::<_, String>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows)
}

fn release(ait: &Ait, repo: &Repo, id: &str, session: &str, state: &str) -> Result<Value> {
    ait.as_session(session).call(&["release", id])?;
    events::append(
        repo,
        Some(id),
        "claim",
        "released",
        json!({"session": session, "state": state}),
    )?;
    Ok(json!({"issue": id, "state": "released",
        "reason": format!("{session} no longer holds it: it is {state}")}))
}

/// The link card's "Delegate fix attempt": the mismatches aiq can repair
/// from what both sides say, repaired; the rest left for the owner.
pub fn fix_link(repo: &Repo, cfg: &Config, ait: &Ait) -> Result<Value> {
    let mut fixed = Vec::new();
    let mut left = Vec::new();
    for m in crate::views::mismatches(repo, cfg, ait)? {
        let id = m["id"].as_str().unwrap_or("");
        match m["kind"].as_str().unwrap_or("") {
            // An aiq claim nothing works under: give the issue back.
            "claim" => {
                ait.call(&["release", id, "--force"])?;
                fixed.push(json!({"id": id, "text": "released the claim no job held"}));
            }
            // Waiting for the owner, held by a worker that is gone.
            "orphan" => {
                crate::claims::free_for_owner(ait, repo, cfg, id)?;
                fixed.push(json!({"id": id, "text": "released the claim its gone worker left"}));
            }
            // In review with its branch gone: there is nothing to review.
            "branch" => {
                ait.call(&[
                    "state",
                    id,
                    "ready",
                    "--reason",
                    "its task branch is gone: build it again",
                    "--force",
                ])?;
                fixed.push(json!({"id": id, "text": "sent back to ready: its branch is gone"}));
            }
            _ => left.push(m.clone()),
        }
    }
    events::append(
        repo,
        None,
        "link",
        "fixed",
        json!({"reason": format!("{} fixed, {} left for the owner", fixed.len(), left.len())}),
    )?;
    Ok(json!({"fixed": fixed, "left": left}))
}
