//! Claims aiq's own sessions still hold on closed issues. ait clears a
//! claim on `done`, but not when an issue is dropped (by the owner, or by
//! aiq when a review asks for changes); `ait check --git` then reports
//! `CLAIM_ON_CLOSED` and a push refuses. aiq releases such a claim as the
//! session that holds it, when it drops the issue and on every tick.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::events;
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
