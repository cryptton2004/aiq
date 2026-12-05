//! A gate stopped at its time limit. On a busy PC gates ran 40 to 60
//! minutes, and one was stopped at its limit and charged to the branch
//! (2026-12-05), though nothing in it had failed. So a gate stopped at
//! `gate_timeout_minutes` with no failing step or test named is gated once
//! more, alone, and not charged. The same merged tree running out of time
//! again under the same limit is slow by itself: that red is the branch's.
//!
//! The count is its own (kv `timeout:<id>`, the tree and the limit), apart
//! from the environment's: any other red of the issue in between resets
//! it, and so does a new tree (a rework, or main moving).

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::events;
use rusqlite::params;
use serde_json::{Value, json};

fn key(id: &str) -> String {
    format!("timeout:{id}")
}

/// What the charge says when the same tree ran out of time twice.
pub fn twice(msg: &str) -> String {
    format!("the gate ran out of time twice on the same commit: {msg}")
}

/// A later timeout of `id` is a first one again.
pub fn reset(c: &rusqlite::Connection, project: &str, id: &str) -> Result<()> {
    if db::kv_get(c, project, &key(id))?.is_some_and(|v| !v.is_empty()) {
        db::kv_set(c, project, &key(id), "")?;
    }
    Ok(())
}

/// The first timeout of `tree` under `limit`: the issue's row (gated again,
/// not charged). `None` for the second: the caller charges it, with
/// [`twice`] as its reason.
pub fn retry(
    c: &rusqlite::Connection,
    repo: &Repo,
    id: &str,
    tree: &str,
    msg: &str,
    limit: u64,
) -> Result<Option<Value>> {
    let was: Value = db::kv_get(c, &repo.project, &key(id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    if was["tree"] == tree && was["limit"] == limit {
        db::kv_set(c, &repo.project, &key(id), "")?;
        return Ok(None);
    }
    // The count and the dropped cache move together: a crash between them
    // must not count one run twice.
    db::write(c, |c| {
        db::kv_set(
            c,
            &repo.project,
            &key(id),
            &json!({"tree": tree, "limit": limit}).to_string(),
        )?;
        // The cached red would come back at once: the next gate runs afresh.
        c.execute(
            "DELETE FROM gates WHERE project = ?1 AND tree = ?2",
            params![repo.project, tree],
        )
        .db()?;
        Ok(())
    })?;
    let why = format!(
        "the gate ran out of time ({limit} minutes) with nothing named as failing, so it is gated once more, alone, before it is charged"
    );
    events::append(
        repo,
        Some(id),
        "integrate",
        "waiting",
        json!({"cause": "gate-timeout", "class": "timeout", "reason": format!("{why}: {msg}")}),
    )?;
    Ok(Some(json!({"issue": id, "state": "waiting", "gated": true,
        "cause": "gate-timeout", "reason": format!("{why}; not charged: {msg}")})))
}
