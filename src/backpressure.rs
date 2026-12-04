//! A full review lane is back-pressure (PenAndPaperPOC, 2026-12-04: ait's
//! `wip.in_review` sat at 8/8 while four builders kept producing; aiq
//! retried each finished build's move to review once a minute, 105
//! `WIP_LIMIT` errors in two hours, and relaunched builds that failed at
//! once).
//!
//! While ait's review lane is at its limit, no new build or rework starts,
//! and a finished build is held: one `build held` event, no note, no
//! relaunch, until a place in review frees up. `review_lane_hold = off`
//! turns this off.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events;
use rusqlite::params;
use serde_json::{Value, json};

/// Why no more work may go into review, when ait's `wip.in_review` is at
/// its limit (an ait without `overview` reports no limit: never full).
pub fn review_lane_full(ait: &Ait, cfg: &Config) -> Result<Option<String>> {
    if cfg.get("review_lane_hold", "on") == "off" || !crate::overview::has(ait, "overview") {
        return Ok(None);
    }
    let ov = ait.call(&["overview", "--limit", "1"])?;
    Ok(full(&ov["wip"]["in_review"]))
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
