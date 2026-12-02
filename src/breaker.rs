//! The breaker (design §13, §14.3): while it is open no new build starts in
//! the project; reviews, evidence, integration and publishes go on. It
//! opens on main red, on `breaker_failures` failed jobs within
//! `breaker_window` minutes, on a plan usage or rate limit, or on too much
//! ceremony (more than `ceremony_max` jobs per publish over 24 h, once at
//! least `ceremony_min_jobs` jobs ran; a job that died on a usage limit, or
//! within a minute, did no work and is not counted). It closes by itself when the cause
//! clears, or on `aiq resume`, which starts every window afresh.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use rusqlite::params;
use serde_json::json;

const MINUTE: i64 = 60_000;

fn reset(repo: &Repo) -> Result<i64> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, "breaker_reset")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// `aiq resume` closes the breaker: what happened before no longer counts.
pub fn close(repo: &Repo) -> Result<()> {
    let c = db::open()?;
    db::kv_set(&c, &repo.project, "breaker_reset", &now_i64().to_string())
}

/// Why the breaker is open, if it is. Reads only.
pub fn open(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    if let Some(r) = crate::mainred::current(repo)? {
        return Ok(Some(format!(
            "main is red (fix: {})",
            r["bug"].as_str().unwrap_or("pending")
        )));
    }
    let now = now_i64();
    let since = reset(repo)?;
    let c = db::open()?;
    let window = cfg.number("breaker_window", 30)? as i64 * MINUTE;
    let failures = cfg.number("breaker_failures", 3)? as i64;
    let from = (now - window).max(since);
    let failed: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND ended >= ?2
             AND code IS NOT NULL AND code != 0",
            params![repo.project, from],
            |r| r.get(0),
        )
        .db()?;
    if failures > 0 && failed >= failures {
        return Ok(Some(format!(
            "{failed} jobs failed in the last {} min (breaker_failures = {failures})",
            window / MINUTE
        )));
    }
    let limited: i64 = c
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND ended >= ?2 AND {}
                 AND COALESCE(json_extract(data, '$.digest.plan_usage.resetsAt') * 1000, ?3 + 1) > ?3",
                crate::holds::LIMITED_SQL
            ),
            // A limit whose reset the engine named holds until that reset
            // (`holds::usage_hold`), not for a whole window after it.
            params![repo.project, from, now],
            |r| r.get(0),
        )
        .db()?;
    if limited > 0 {
        return Ok(Some(
            "the engine reported a plan usage or rate limit".to_string(),
        ));
    }
    let day = (now - 24 * 60 * MINUTE).max(since);
    let (jobs, publishes) = ceremony(&c, &repo.project, day)?;
    let max = cfg.number("ceremony_max", 6)? as i64;
    let min = cfg.number("ceremony_min_jobs", 12)? as i64;
    if max > 0 && jobs >= min && jobs > max * publishes.max(1) {
        return Ok(Some(format!(
            "ceremony: {jobs} jobs for {publishes} publishes in 24 h (ceremony_max = {max}); most jobs: {}",
            top_issues(&c, &repo.project, day)?.join(", ")
        )));
    }
    Ok(None)
}

/// The jobs ceremony counts: every engine job except one that failed on a
/// plan usage or rate limit, or that failed within a minute (it did no
/// work: the 2026-12-02 stall counted four such limit deaths as churn and
/// held every build overnight).
fn counted() -> String {
    format!(
        "kind != 'gate' AND NOT (code IS NOT NULL AND code != 0
           AND ({} OR (ended IS NOT NULL AND ended - started < 60000)))",
        crate::holds::LIMITED_SQL
    )
}

/// Jobs and publishes since `from`.
pub fn ceremony(c: &rusqlite::Connection, project: &str, from: i64) -> Result<(i64, i64)> {
    let jobs: i64 = c
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND started >= ?2 AND {}",
                counted()
            ),
            params![project, from],
            |r| r.get(0),
        )
        .db()?;
    let pubs: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'publish'
             AND to_state = 'published' AND at_ms >= ?2",
            params![project, from],
            |r| r.get(0),
        )
        .db()?;
    Ok((jobs, pubs))
}

fn top_issues(c: &rusqlite::Connection, project: &str, from: i64) -> Result<Vec<String>> {
    let mut st = c
        .prepare(&format!(
            "SELECT issue, COUNT(*) n FROM jobs WHERE project = ?1 AND started >= ?2
             AND issue IS NOT NULL AND {} GROUP BY issue ORDER BY n DESC LIMIT 3",
            counted()
        ))
        .db()?;
    st.query_map(params![project, from], |r| {
        Ok(format!(
            "{} ({})",
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?
        ))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// The breaker as dispatch sees it: `open`, with an event each time it
/// opens or closes.
pub fn check(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    let why = open(repo, cfg)?;
    let c = db::open()?;
    let was = db::kv_get(&c, &repo.project, "breaker")?.unwrap_or_default();
    let now = why.clone().unwrap_or_default();
    if was != now {
        db::kv_set(&c, &repo.project, "breaker", &now)?;
        events::append(
            repo,
            None,
            "breaker",
            if why.is_some() { "open" } else { "closed" },
            json!({"reason": if now.is_empty() { was } else { now }}),
        )?;
    }
    Ok(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_that_died_on_the_usage_limit_are_not_ceremony() {
        // The 24 h before the 2026-12-02 stall: 11 jobs that worked, and
        // 4 that died at once on the five-hour limit (55, 56, 58, 59).
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE jobs (id INTEGER PRIMARY KEY, project TEXT, kind TEXT, started INTEGER,
               ended INTEGER, code INTEGER, issue TEXT, data TEXT NOT NULL DEFAULT '{}');
             CREATE TABLE events (project TEXT, kind TEXT, to_state TEXT, at_ms INTEGER);",
        )
        .unwrap();
        let add = |kind: &str, code: i64, secs: i64, data: &str| {
            c.execute(
                "INSERT INTO jobs(project, kind, started, ended, code, issue, data)
                 VALUES ('p', ?1, 1000, 1000 + ?2 * 1000, ?3, 'A-1', ?4)",
                params![kind, secs, code, data],
            )
            .unwrap();
        };
        for _ in 0..8 {
            add("build", 0, 600, "{}");
        }
        for _ in 0..3 {
            add("verify", 0, 200, "{}");
        }
        add("gate", 1, 300, "{}");
        let limit =
            r#"{"engine_result":{"result":"You've hit your 5-hour limit · resets 10:30pm"}}"#;
        for _ in 0..4 {
            add("build", 1, 3, limit);
        }
        c.execute(
            "INSERT INTO events VALUES ('p', 'publish', 'published', 2000), ('p', 'publish', 'published', 3000)",
            [],
        )
        .unwrap();
        // 11 jobs for 2 publishes: under 6 per publish, so the breaker
        // stays closed (it counted 15 and held every build overnight).
        assert_eq!(ceremony(&c, "p", 0).unwrap(), (11, 2));
        // A job that failed after real work still counts.
        add("build", 1, 900, "{}");
        assert_eq!(ceremony(&c, "p", 0).unwrap(), (12, 2));
    }
}
