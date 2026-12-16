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
//!
//! A claim whose lease ran out while its job was gone (a review whose
//! verify job died with the machine out of memory, 2026-12-05) was never
//! released or taken again, and the review sat for a day: each tick
//! releases a stale claim of an aiq agent session that no job holds, on
//! any issue, so it is offered again (issue #50).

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
            let state = i["state"].as_str().unwrap_or("");
            // One claim's error is that claim's: the sweep goes on.
            rows.extend(crate::isolate::one(repo, "claims", id, || {
                // The list is the pass's (crate::ait_snap): only a claim
                // still held on a still-closed issue is released.
                let Some(g) = still(ait, id, session, |s| {
                    CLOSED.split(',').any(|c| s["issue"]["state"] == c)
                })?
                else {
                    return Ok(None);
                };
                release(ait, repo, id, session, state, &g).map(Some)
            })?);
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
            &show["claim"]["generation"].to_string(),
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
        rows.extend(crate::isolate::one(repo, "orphan-claims", &id, || {
            // Fenced as in `sweep`: the owner may have answered since.
            let Some(g) = still(ait, &id, &session, |s| {
                s["claim"]["status"] == "live"
                    && OWNERS.split(',').any(|o| s["issue"]["state"] == o)
            })?
            else {
                return Ok(None);
            };
            orphan(ait, repo, &id, &session, &state, Some(&g)).map(Some)
        })?);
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
        orphan(ait, repo, id, session, state, None)?;
    }
    Ok(())
}

fn orphan(
    ait: &Ait,
    repo: &Repo,
    id: &str,
    session: &str,
    state: &str,
    generation: Option<&str>,
) -> Result<Value> {
    match generation {
        Some(g) => ait.as_session(session).call(&["release", id, "--gen", g])?,
        None => ait.as_session(session).call(&["release", id])?,
    };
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

/// Releases each stale claim one of aiq's agent sessions holds while no job
/// of aiq's runs as that session, with a note naming the job that ended.
/// One row per claim.
pub fn sweep_stale(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let v = ait.call(&["list", "--stale", "--all", "--limit", "100000"])?;
    let mut rows = Vec::new();
    if v["issues"].as_array().is_none_or(|a| a.is_empty()) {
        return Ok(rows);
    }
    let open = open_sessions(repo)?;
    for (id, session, state) in stale_unheld(&v, &open, |s| crate::guard::is_agent(cfg, s)) {
        let (id, session) = (id.as_str(), session.as_str());
        // One claim's error is that claim's: the sweep goes on.
        rows.extend(crate::isolate::one(repo, "stale-claims", id, || {
        let job = last_job(repo, session)?;
        let reason = match job {
            Some(j) => {
                format!("{session}'s claim ran out after its job {j} ended without releasing it")
            }
            None => {
                format!("{session}'s claim ran out and aiq has no job recorded as that session")
            }
        };
        // Fenced: only the claim seen, still stale, by its generation; one
        // renewed or taken over since is left alone.
        let now = ait.fresh(&["show", id])?;
        let cl = &now["claim"];
        if cl["session"] != session || cl["status"] != "stale" {
            return Ok(None);
        }
        let g = cl["generation"].to_string();
        let me = ait.as_session(session);
        let _ = me.note(id, &format!("aiq released a stale claim: {reason}"));
        if me.call(&["release", id, "--gen", &g]).is_err() {
            return Ok(None);
        }
        events::append(
            repo,
            Some(id),
            "claim",
            "released",
            json!({"session": session, "state": state, "reason": reason, "stale": true, "job": job}),
        )?;
        Ok(Some(json!({"issue": id, "state": "released", "reason": format!("{reason}: released, so it is offered again")})))
        })?);
    }
    Ok(rows)
}

/// Of `ait list --stale` (`v`): (issue, session, state) of each stale claim
/// an agent session holds while no open job runs as it.
fn stale_unheld(
    v: &Value,
    open: &[String],
    agent: impl Fn(&str) -> bool,
) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for i in v["issues"].as_array().into_iter().flatten() {
        let (Some(id), Some(session)) = (i["id"].as_str(), i["claim"]["session"].as_str()) else {
            continue;
        };
        if i["claim"]["status"] == "stale" && agent(session) && !open.iter().any(|s| s == session) {
            let state = i["state"].as_str().unwrap_or("").to_string();
            out.push((id.to_string(), session.to_string(), state));
        }
    }
    out
}

/// The newest job this project ran as `session`.
fn last_job(repo: &Repo, session: &str) -> Result<Option<i64>> {
    let c = db::open()?;
    c.query_row(
        "SELECT MAX(id) FROM jobs WHERE project = ?1 AND session = ?2",
        params![repo.project, session],
        |r| r.get(0),
    )
    .db()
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

/// The claim's generation when `session` still holds `id` and `ok` holds
/// for ait's answer now (not a list from earlier in the pass).
fn still(
    ait: &Ait,
    id: &str,
    session: &str,
    ok: impl Fn(&Value) -> bool,
) -> Result<Option<String>> {
    let now = ait.fresh(&["show", id])?;
    if now["claim"]["session"] != session || !ok(&now) {
        return Ok(None);
    }
    Ok(Some(now["claim"]["generation"].to_string()))
}

fn release(
    ait: &Ait,
    repo: &Repo,
    id: &str,
    session: &str,
    state: &str,
    generation: &str,
) -> Result<Value> {
    ait.as_session(session)
        .call(&["release", id, "--gen", generation])?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stale_claim_no_job_holds_is_released() {
        let v = json!({"issues": [
            // A review whose verify job died (2026-12-05).
            {"id": "APP-1-01", "state": "ready",
             "claim": {"session": "aiq-verify-APP-1-01", "status": "stale"}},
            // Its job still runs (a long tool call): kept.
            {"id": "APP-1-02", "state": "ready",
             "claim": {"session": "aiq-build-APP-1-02", "status": "stale"}},
            // The owner's own session: never aiq's to release.
            {"id": "APP-1-03", "state": "ready",
             "claim": {"session": "owner", "status": "stale"}},
            {"id": "APP-1-04", "state": "ready",
             "claim": {"session": "aiq-build-APP-1-04", "status": "live"}},
        ]});
        let open = vec!["aiq-build-APP-1-02".to_string()];
        let got = stale_unheld(&v, &open, |s| s.starts_with("aiq-"));
        assert_eq!(
            got,
            vec![(
                "APP-1-01".to_string(),
                "aiq-verify-APP-1-01".to_string(),
                "ready".to_string()
            )]
        );
    }
}
