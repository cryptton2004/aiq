//! What a landing pass reads again between its rounds: minutes of gates lie
//! between them, and meanwhile a commit may wait to land, a member may be
//! submitted again, or a red may have pointed at one member.

use super::Member;
use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::integrate::{self, Prep};
use crate::reconcile;
use rusqlite::params;
use serde_json::{Value, json};
use std::rc::Rc;

/// How long what a member was read from is taken as current.
pub const STALE: std::time::Duration = std::time::Duration::from_secs(10);

/// Publishes what waits in aiq's own queue, so the next gate runs on the
/// main it will land on. Another drain at work is no error: it does the
/// same. `Some(why)`: what landed makes a full run on main due first.
pub fn drain(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    let done = match crate::queue::tick(repo, cfg) {
        Ok(v) => v,
        Err(e) if e.code == "BUSY" => return Ok(None),
        Err(e) => return Err(e),
    };
    let landed = done["results"]
        .as_array()
        .is_some_and(|a| a.iter().any(|r| r["state"] == "published"));
    if !landed {
        return Ok(None);
    }
    crate::memo::forget();
    crate::fullrun::barrier(repo, cfg)
}

/// Whether what `m` was read from still stands: the same submission and
/// tip, with its reviews done and nothing in ait against it.
fn stands(repo: &Repo, cfg: &Config, ait: &Ait, m: &Member) -> Result<bool> {
    Ok(integrate::authority(ait, repo, cfg, &m.id)?
        .is_ok_and(|a| a.sub == m.auth.sub && a.tip == m.auth.tip))
}

/// Before `m` is judged by a red: false when it does not stand any more;
/// what was submitted instead then goes first in `todo`.
pub fn judged(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    m: &Rc<Member>,
    todo: &mut Vec<Rc<Member>>,
    rows: &mut Vec<Value>,
) -> Result<bool> {
    let mut now = vec![m.clone()];
    members(ait, repo, cfg, &mut now, rows)?;
    if now.first().is_some_and(|n| Rc::ptr_eq(n, m)) {
        return Ok(true);
    }
    now.append(todo);
    *todo = now;
    Ok(false)
}

/// `todo` with every member that was submitted again (or left review) read
/// anew; one that may not be gated now leaves with its row.
pub fn members(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    todo: &mut Vec<Rc<Member>>,
    rows: &mut Vec<Value>,
) -> Result<()> {
    crate::memo::forget();
    let mut out = Vec::new();
    for m in todo.drain(..) {
        if stands(repo, cfg, ait, &m)? {
            out.push(m);
            continue;
        }
        let queued = reconcile::queued_ids(repo, cfg)?;
        match integrate::prepare(ait, repo, cfg, &m.id, &queued)? {
            Prep::Ready(m) => out.push(Rc::new(m)),
            Prep::Row(r) => rows.push(r),
        }
    }
    *todo = out;
    Ok(())
}

fn key(id: &str) -> String {
    format!("gate_alone:{id}")
}

/// `m` is gated alone, at this commit, until a gate is green with it: a
/// red pointed at it, but it could not be charged yet.
pub fn mark_alone(repo: &Repo, m: &Member) -> Result<()> {
    let c = db::open()?;
    let v = json!({"tip": m.auth.tip, "at": now_i64()});
    db::kv_set(&c, &repo.project, &key(&m.id), &v.to_string())
}

/// Whether `id`'s last gate of itself alone went red and was charged to
/// it, with no green gate (or cached green) of it since. Such an issue is
/// gated alone until it goes green: a batch red says nothing about any one
/// member, but a charged solo red does, and batching it again only takes
/// healthy members down with it (one issue rode in four red batches in one
/// morning, 2026-12-04).
pub fn red_alone(repo: &Repo, id: &str) -> Result<bool> {
    let c = db::open()?;
    let solo = json!([id]).to_string();
    let red: Option<i64> = c
        .query_row(
            "SELECT MAX(finished) FROM gate_runs
             WHERE project = ?1 AND members = ?2 AND result = 'red' AND charged = 1 AND void = 0",
            params![repo.project, solo],
            |r| r.get(0),
        )
        .db()?;
    let Some(at) = red else {
        return Ok(false);
    };
    Ok(!green_since(&c, repo, id, at)?)
}

/// Whether `m` goes into its gate alone: marked at this commit, or its own
/// charged red, with no green since; or a suspect red's retry, which must
/// confirm what it ran.
pub fn alone(repo: &Repo, m: &Member) -> Result<bool> {
    if red_alone(repo, &m.id)? || crate::flaky::pending(repo, &m.id)? {
        return Ok(true);
    }
    let c = db::open()?;
    let v: Value = db::kv_get(&c, &repo.project, &key(&m.id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    Ok(v["tip"] == m.auth.tip.as_str()
        && !green_since(&c, repo, &m.id, v["at"].as_i64().unwrap_or(0))?)
}

/// Whether a gate with `id` in it was green after `at`.
pub fn green_since(c: &rusqlite::Connection, repo: &Repo, id: &str, at: i64) -> Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE project = ?1 AND kind = 'gate'
         AND to_state IN ('green', 'cached') AND at_ms > ?2
         AND EXISTS (SELECT 1 FROM json_each(events.data, '$.members') WHERE value = ?3))",
        params![repo.project, at, id],
        |r| r.get(0),
    )
    .db()
}
