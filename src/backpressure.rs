//! A full review lane is back-pressure (2026-12-04: ait's
//! `wip.in_review` sat at 8/8 while four builders kept producing; aiq
//! retried each finished build's move to review once a minute, 105
//! `WIP_LIMIT` errors in two hours, and relaunched builds that failed at
//! once).
//!
//! While ait's review lane is at its limit, no new build or rework starts,
//! and a finished build is held: one `build held` event, no note, no
//! relaunch, until a place in review frees up. `review_lane_hold = off`
//! turns this off.
//!
//! A lane full only of work no gate can move (merges waiting in the publish
//! queue, issues held for the owner) is not gate pressure (2026-12-05: 8/8
//! in review, five green merges behind a held publish and two protected-path
//! holds; four slots stood idle for four hours with nine issues ready). New
//! builds then start, up to `workers` finished builds waiting for a place in
//! review, and the reason says what fills the lane.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

/// Why no more work may go into review, when ait's `wip.in_review` is at
/// its limit (an ait without `overview` reports no limit: never full).
pub fn review_lane_full(ait: &Ait, cfg: &Config) -> Result<Option<String>> {
    if !cfg.on("review_lane_hold") || !crate::overview::has(ait, "overview") {
        return Ok(None);
    }
    let ov = ait.call(&["overview", "--limit", "1"])?;
    Ok(full(&ov["wip"]["in_review"]))
}

/// Why no new build may start: the review lane is full and at least one of
/// the issues in it is one a gate can move, or `workers` finished builds
/// already wait for a place. A lane full only of queued or held work says
/// so in `Ok(Err(why))`: builds start, and the tick shows the reason.
pub fn start_hold(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
) -> Result<std::result::Result<Option<String>, String>> {
    let Some(full) = review_lane_full(ait, cfg)? else {
        return Ok(Ok(None));
    };
    let queued = crate::reconcile::queued_ids(repo, cfg)?;
    let c = db::open()?;
    let (mut q, mut h, mut gate) = (0, 0, 0);
    for i in ait.in_review()? {
        let id = i["id"].as_str().unwrap_or("");
        match occupant(&c, &repo.project, id, &queued)? {
            Occupant::Queued => q += 1,
            Occupant::Held => h += 1,
            Occupant::Gate => gate += 1,
        }
    }
    if gate > 0 {
        return Ok(Ok(Some(format!(
            "{full} ({gate} for a gate, {q} in the publish queue, {h} held)"
        ))));
    }
    let waiting = waiting_builds(&c, &repo.project)?;
    let workers = crate::project::capacity(repo, cfg)?["slots"]
        .as_u64()
        .unwrap_or(0);
    let why = format!(
        "ait's review lane is full, but only of work no gate can move ({q} in the publish \
         queue, {h} held for you or their evidence): builds go on and wait for a place \
         ({waiting} of {workers} waiting)"
    );
    if waiting >= workers {
        return Ok(Ok(Some(why)));
    }
    Ok(Err(why))
}

enum Occupant {
    Queued,
    Held,
    Gate,
}

/// What an issue in review waits for, by its last integration event: a
/// merge in the publish queue, a hold (protected path, proof), or a gate.
fn occupant(
    c: &rusqlite::Connection,
    project: &str,
    id: &str,
    queued: &[String],
) -> Result<Occupant> {
    if queued.iter().any(|q| q == id) {
        return Ok(Occupant::Queued);
    }
    let last: Option<(String, String)> = c
        .query_row(
            "SELECT kind, to_state FROM events WHERE project = ?1 AND issue = ?2 \
             AND kind IN ('integrate', 'gate', 'publish', 'build', 'verify', 'owner') \
             ORDER BY seq DESC LIMIT 1",
            params![project, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .db()?;
    Ok(match last.as_ref().map(|(k, t)| (k.as_str(), t.as_str())) {
        Some(("integrate", "held")) => Occupant::Held,
        Some(("publish", "queued")) => Occupant::Queued,
        _ => Occupant::Gate,
    })
}

/// Finished builds held for a place in review.
fn waiting_builds(c: &rusqlite::Connection, project: &str) -> Result<u64> {
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = 'build' \
             AND state = 'exited' AND json_extract(data, '$.review_hold') IS NOT NULL",
            params![project],
            |r| r.get(0),
        )
        .db()?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// The reason, from a `wip.in_review` entry (`used`, `limit`).
pub fn full(w: &Value) -> Option<String> {
    let (used, limit) = (w["used"].as_u64()?, w["limit"].as_u64()?);
    (limit > 0 && used >= limit).then(|| {
        format!(
            "ait's review lane is full ({used}/{limit} in review): gates are the bottleneck; \
             no new build starts until one moves on"
        )
    })
}

/// Holds a finished build job until review has room: the job stays
/// uncollected, and only its first hold is an event.
pub fn hold(
    repo: &Repo,
    job: i64,
    issue: &str,
    sha: &str,
    data: &Value,
    why: &str,
) -> Result<Value> {
    if data["review_hold"].is_null() {
        let c = db::open()?;
        c.execute(
            "UPDATE jobs SET data = json_set(data, '$.review_hold', ?1) WHERE id = ?2",
            params![why, job],
        )
        .db()?;
        events::append(
            repo,
            Some(issue),
            "build",
            "held",
            json!({"job": job, "sha": sha, "reason": why}),
        )?;
    }
    Ok(json!({"issue": issue, "job": job, "state": "held", "sha": sha, "reason": why}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lane_is_full_at_its_limit_only() {
        assert!(
            full(&json!({"used": 8, "limit": 8}))
                .unwrap()
                .contains("8/8")
        );
        assert!(full(&json!({"used": 7, "limit": 8})).is_none());
        assert!(full(&json!({"used": 3})).is_none());
        assert!(full(&Value::Null).is_none());
    }
}
