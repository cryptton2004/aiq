//! What happened to an issue after its gate went green, written down once.
//!
//! The incident (2026-12-04): a batch went green and nothing more was
//! recorded. Its members were left out of every later pass with rows only
//! `aiq run`'s console saw, and the owner landed the merge by hand 49
//! minutes later. Since then:
//!
//! - every outcome of a gated member (waiting, queued with its verdict,
//!   error, parked) is an `integrate` event, written in one transaction with
//!   its signature, so an unchanged state on later passes stays quiet and a
//!   changed one is written;
//! - a member of a green gate is tracked (`green:<id>`) until it is
//!   published, held, refused or done; an error after a green gate counts as
//!   a try, and past `publish_retries` the issue is parked: left out of
//!   integration and shown on Waits on me until `aiq unpark <id>`;
//! - a green member with no outcome after two completed integration passes
//!   is an error of its own (the watchdog);
//! - a green record belongs to the candidate it was made for (members, main
//!   and tree): a later gate of the member, or main moving on, retires it,
//!   so the watchdog never fires on a green that can no longer publish.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::now_i64;
use crate::output::Output;
use rusqlite::params;
use serde_json::{Value, json};

const PASSES: &str = "integration_passes";

/// Writes `kind`/`to` with `data` for `id` unless the last outcome written
/// for it had the same signature. Returns whether it was written.
pub fn record(repo: &Repo, id: &str, kind: &str, to: &str, sig: &str, data: Value) -> Result<bool> {
    let c = db::open()?;
    let key = format!("outcome:{id}");
    db::write(&c, |c| {
        if db::kv_get(c, &repo.project, &key)?.as_deref() == Some(sig) {
            return Ok(false);
        }
        c.execute(
            "INSERT INTO events(at_ms, project, issue, kind, to_state, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now_i64(), repo.project, id, kind, to, data.to_string()],
        )
        .db()?;
        db::kv_set(c, &repo.project, &key, sig)?;
        Ok(true)
    })
}

/// Records the outcome a row of integration says for a member of a gate:
/// `waiting`, `queued` (with its verdict), `error` or `parked`. Other
/// states have their own events. An error after a green gate is a try.
pub fn row(repo: &Repo, cfg: &Config, r: &Value) -> Result<()> {
    let Some(id) = r["issue"].as_str() else {
        return Ok(());
    };
    let state = r["state"].as_str().unwrap_or("");
    if !matches!(state, "waiting" | "queued" | "error" | "held") {
        return Ok(());
    }
    // A later pass only repeats that the merge still waits in the queue;
    // the wait was written with its verdict when it was queued.
    if state == "queued" && !r["held"].is_object() {
        return note_outcome(repo, id);
    }
    let reason = r["reason"].as_str().unwrap_or("");
    let mut data = json!({"reason": reason});
    if let Some(h) = r.get("held").filter(|h| h.is_object()) {
        data["verdict"] = h.clone();
    }
    if let Some(n) = r["next"].as_str() {
        data["next"] = json!(n);
    }
    if let Some(m) = r["merge"].as_str() {
        data["merge"] = json!(m);
    }
    let sig = format!(
        "{state}|{reason}|{}",
        data["verdict"]["state"].as_str().unwrap_or("")
    );
    let kind = if state == "queued" {
        "publish"
    } else {
        "integrate"
    };
    record(repo, id, kind, state, &sig, data)?;
    note_outcome(repo, id)?;
    if state == "error" {
        tried(repo, cfg, id, reason)?;
    }
    Ok(())
}

/// The members of a green gate: each is tracked until its merge lands or
/// it is held, refused or done. `cand` names the candidate stably (members,
/// base and tree; a rebuilt merge of the same tree keeps it); `main` is the
/// main sha it was gated on.
pub fn green(repo: &Repo, ids: &[String], cand: &str, merge: &str, main: &str) -> Result<()> {
    let c = db::open()?;
    let pass = passes(&c, &repo.project)?;
    db::write(&c, |c| {
        for id in ids {
            let key = format!("green:{id}");
            let old = db::kv_get(c, &repo.project, &key)?
                .and_then(|v| serde_json::from_str::<Value>(&v).ok());
            // The same candidate again keeps its tries; a new one starts over.
            let tries = old
                .as_ref()
                .filter(|o| o["cand"] == cand)
                .and_then(|o| o["tries"].as_u64())
                .unwrap_or(0);
            let v = json!({"cand": cand, "merge": merge, "main": main, "pass": pass,
                "tries": tries, "seen": false, "at": now_i64()});
            db::kv_set(c, &repo.project, &key, &v.to_string())?;
        }
        Ok(())
    })
}

/// The member left the green state: published, held, refused or done.
pub fn settled(repo: &Repo, id: &str) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "DELETE FROM kv WHERE project = ?1 AND key IN (?2, ?3)",
        params![repo.project, format!("green:{id}"), format!("outcome:{id}")],
    )
    .db()?;
    Ok(())
}

/// A gate of candidate `cand` ran for `ids`: an older green record of
/// another candidate no longer says anything about them, so it goes. Only
/// `green:<id>` goes; the last outcome's signature stays, so nothing is
/// said twice.
pub fn retire(repo: &Repo, ids: &[String], cand: &str) -> Result<()> {
    let c = db::open()?;
    db::write(&c, |c| {
        for id in ids {
            let key = format!("green:{id}");
            let old = db::kv_get(c, &repo.project, &key)?
                .and_then(|v| serde_json::from_str::<Value>(&v).ok());
            if old.is_some_and(|o| o["cand"] != cand) {
                delete_green(c, &repo.project, id)?;
            }
        }
        Ok(())
    })
}

fn delete_green(c: &rusqlite::Connection, project: &str, id: &str) -> Result<()> {
    c.execute(
        "DELETE FROM kv WHERE project = ?1 AND key = ?2",
        params![project, format!("green:{id}")],
    )
    .db()?;
    Ok(())
}

/// The main sha a green record was gated on (records written before it
/// was stored carry it in their candidate, `members|main|tree`).
fn green_main(g: &Value) -> Option<String> {
    g["main"]
        .as_str()
        .map(str::to_string)
        .or_else(|| g["cand"].as_str()?.split('|').nth(1).map(str::to_string))
        .filter(|m| !m.is_empty())
}

/// Whether `id` is a member of a green gate that has not landed yet.
pub fn is_green(repo: &Repo, id: &str) -> Result<bool> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, &format!("green:{id}"))?.is_some())
}

fn note_outcome(repo: &Repo, id: &str) -> Result<()> {
    let c = db::open()?;
    let key = format!("green:{id}");
    if let Some(mut v) =
        db::kv_get(&c, &repo.project, &key)?.and_then(|v| serde_json::from_str::<Value>(&v).ok())
    {
        v["seen"] = json!(true);
        db::kv_set(&c, &repo.project, &key, &v.to_string())?;
    }
    Ok(())
}

/// One more failed try to publish a green member; past `publish_retries`
/// it is parked.
fn tried(repo: &Repo, cfg: &Config, id: &str, why: &str) -> Result<()> {
    let c = db::open()?;
    let key = format!("green:{id}");
    let Some(mut v) =
        db::kv_get(&c, &repo.project, &key)?.and_then(|v| serde_json::from_str::<Value>(&v).ok())
    else {
        return Ok(());
    };
    let tries = v["tries"].as_u64().unwrap_or(0) + 1;
    v["tries"] = json!(tries);
    db::kv_set(&c, &repo.project, &key, &v.to_string())?;
    let max = cfg.num("publish_retries")?;
    if tries > max {
        let reason =
            format!("its gate went green but it did not publish after {tries} tries; last: {why}");
        db::kv_set(&c, &repo.project, &format!("parked:{id}"), &reason)?;
        record(
            repo,
            id,
            "integrate",
            "parked",
            &format!("parked|{tries}"),
            json!({"reason": reason, "merge": v["merge"], "tries": tries,
                "next": format!("aiq unpark {id}")}),
        )?;
    }
    Ok(())
}

/// Why `id` is parked, if it is.
pub fn parked(repo: &Repo, id: &str) -> Result<Option<String>> {
    let c = db::open()?;
    db::kv_get(&c, &repo.project, &format!("parked:{id}"))
}

/// Every parked issue of the project with its reason.
pub fn all_parked(project: &str) -> Result<Vec<(String, String)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT key, value FROM kv WHERE project = ?1 AND key LIKE 'parked:%' ORDER BY key",
        )
        .db()?;
    let rows = st
        .query_map(params![project], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows
        .into_iter()
        .map(|(k, v)| (k.trim_start_matches("parked:").to_string(), v))
        .collect())
}

/// `aiq unpark <ID>`: the owner lets a parked issue be integrated again,
/// with its tries back at zero.
pub fn unpark(repo: &Repo, id: &str) -> Result<Value> {
    let c = db::open()?;
    let Some(why) = db::kv_get(&c, &repo.project, &format!("parked:{id}"))? else {
        return Err(
            AiqError::new("NOTHING_TO_DO", format!("{id} is not parked")).next("aiq status"),
        );
    };
    c.execute(
        "DELETE FROM kv WHERE project = ?1 AND key IN (?2, ?3, ?4)",
        params![
            repo.project,
            format!("parked:{id}"),
            format!("green:{id}"),
            format!("outcome:{id}")
        ],
    )
    .db()?;
    crate::events::append(
        repo,
        Some(id),
        "owner",
        "unparked",
        json!({"reason": format!("let {id} be integrated again (it was parked: {why})")}),
    )?;
    Ok(json!({"issue": id, "parked": false}))
}

pub fn cmd_unpark(repo: &Repo, id: &str) -> Result<Output> {
    let v = unpark(repo, id)?;
    Ok(Output::new(
        v,
        format!("{id} is integrated again on the next tick\nNEXT: aiq tick"),
    ))
}

fn passes(c: &rusqlite::Connection, project: &str) -> Result<u64> {
    Ok(db::kv_get(c, project, PASSES)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// After a completed integration pass: counts it, retires every green
/// record of a main that has moved on (it can never publish), and makes a
/// green member on the current main with no outcome for two passes an
/// error (a try) of its own.
pub fn watchdog(repo: &Repo, cfg: &Config) -> Result<()> {
    let main = crate::publish::main_sha(repo, cfg)?;
    let c = db::open()?;
    let n = passes(&c, &repo.project)? + 1;
    db::kv_set(&c, &repo.project, PASSES, &n.to_string())?;
    let mut st = c
        .prepare("SELECT key, value FROM kv WHERE project = ?1 AND key LIKE 'green:%'")
        .db()?;
    let greens = st
        .query_map(params![repo.project], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    drop(st);
    for (k, v) in greens {
        let id = k.trim_start_matches("green:");
        let Ok(g) = serde_json::from_str::<Value>(&v) else {
            continue;
        };
        if green_main(&g).is_some_and(|m| m != main) {
            delete_green(&c, &repo.project, id)?;
            continue;
        }
        if g["seen"] == true || n.saturating_sub(g["pass"].as_u64().unwrap_or(n)) < 2 {
            continue;
        }
        let r = json!({"issue": id, "state": "error",
            "reason": "its gate went green two integration passes ago and nothing has happened to it since",
            "merge": g["merge"]});
        row(repo, cfg, &r)?;
    }
    Ok(())
}

/// Parked issues for the aiq errors tile: how many, and the newest reason.
pub fn tile_part(project: &str) -> Result<(i64, Option<String>)> {
    let p = all_parked(project)?;
    let n = i64::try_from(p.len()).unwrap_or(0);
    Ok((n, p.last().map(|(id, why)| format!("{id} parked: {why}"))))
}
