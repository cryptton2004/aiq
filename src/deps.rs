//! What a build waits for before it starts, so no start is spent on work
//! that cannot go on: ait's `needs` blockers (rework and delegations skip
//! `ait next`, which applies them) and a parent's unfinished children (ait
//! closes a parent after them; review children do not count). Two plain
//! give-backs in a row go to the owner instead of a third start.

use crate::ait::Ait;
use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::events;
use rusqlite::params;
use serde_json::{Value, json};

/// Why `show`'s issue may not start yet, if anything holds it. Reads only.
pub fn unmet(ait: &Ait, show: &Value) -> Result<Option<String>> {
    for b in show["blockers"].as_array().into_iter().flatten() {
        if b["code"] == "NEEDS" {
            let what = b["message"].as_str().unwrap_or("needs another issue first");
            return Ok(Some(format!("{what} (ait)")));
        }
    }
    Ok(children(ait, show))
}

/// A parent's children that are not done, released or dropped, review
/// children aside; a child ait cannot show counts as unfinished.
pub fn children(ait: &Ait, show: &Value) -> Option<String> {
    let mut open: Vec<String> = Vec::new();
    for c in show["links"]["children"].as_array().into_iter().flatten() {
        let state = c["state"].as_str().unwrap_or("");
        let Some(id) = c["id"].as_str() else {
            continue;
        };
        if matches!(state, "done" | "released" | "dropped") {
            continue;
        }
        if ait.show(id).is_ok_and(|s| s["issue"]["type"] == "review") {
            continue;
        }
        open.push(format!("{id} ({state})"));
    }
    (!open.is_empty()).then(|| {
        format!(
            "waits for its children to be done first: {}",
            open.join(", ")
        )
    })
}

/// After a worker gave `id` back (job `job`, started at `started` ms from
/// `start_tip`; `clean`: it exited with 0): a give-back with no `question:`, `wait:` or `answer:` note
/// since the start and no new commit, right after another such one of the
/// same issue, blocks the issue for the owner. Returns that row.
#[allow(clippy::too_many_arguments)]
pub fn gave_back(
    ait: &Ait,
    repo: &Repo,
    id: &str,
    job: i64,
    started: i64,
    start_tip: &str,
    tip: Option<&str>,
    clean: bool,
    show: &Value,
) -> Result<Option<Value>> {
    let said = show["notes"].as_array().into_iter().flatten().any(|n| {
        n["at_ms"].as_i64().unwrap_or(0) >= started
            && n["body"].as_str().is_some_and(|b| {
                b.starts_with("question:") || b.starts_with("wait:") || b.starts_with("answer:")
            })
    });
    // Released by the worker itself, which then exited cleanly: not a
    // lease that ran out or a worker stopped at its limit.
    let free = clean && show["issue"]["state"] == "ready" && show["claim"]["status"] != "live";
    let committed = tip.is_some_and(|t| t != start_tip);
    let c = db::open()?;
    let key = format!("gave_back:{id}");
    if said || !free || committed {
        db::kv_set(&c, &repo.project, &key, "")?;
        return Ok(None);
    }
    let prev = db::kv_get(&c, &repo.project, &key)?.and_then(|v| v.parse::<i64>().ok());
    // In a row: no other build of the issue between the two.
    let between = match prev {
        Some(p) => c
            .query_row(
                "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = 'build'
                 AND issue = ?2 AND id > ?3 AND id < ?4",
                params![repo.project, id, p, job],
                |r| r.get::<_, i64>(0),
            )
            .db()?,
        None => 1,
    };
    db::kv_set(&c, &repo.project, &key, &job.to_string())?;
    if prev.is_none() || between > 0 {
        return Ok(None);
    }
    let why = "its builder gave it back twice in a row without a question, a wait or a \
               commit, so it is not started again";
    ait.state(id, "blocked", &format!("{why} wake: owner"))?;
    db::kv_set(&c, &repo.project, &key, "")?;
    events::append(
        repo,
        Some(id),
        "build",
        "gave-back",
        json!({"job": job, "reason": why}),
    )?;
    Ok(Some(
        json!({"issue": id, "job": job, "state": "blocked", "reason": why}),
    ))
}
