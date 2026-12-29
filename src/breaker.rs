//! The breaker (design §13, §14.3): while it is open no new build starts in
//! the project; reviews, evidence, integration and publishes go on. It
//! opens on main red, on `breaker_failures` failed jobs within
//! `breaker_window` minutes, on a plan usage or rate limit, or on too much
//! ceremony: more than `ceremony_max` wasted jobs per publish over 24 h
//! (once at least `ceremony_min_jobs` jobs ran). A job is wasted when its
//! ticket was refused again for the same cause after it; a ticket that is
//! reworked once and lands is not churn. Jobs aiq or the engine caused
//! (a job the engine refused over the account, a job under a minute, an evidence job, a job a
//! restart interrupted, aiq's own engine errors: `crate::aiq_errors`)
//! never count, toward the failures nor the ceremony. It closes by itself when the cause
//! clears, or on `aiq resume`, which starts every window afresh; the reason
//! says what would close it.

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
        return Ok(Some(
            format!(
                "main is red (fix: {})",
                r["bug"].as_str().unwrap_or("pending")
            ) + "; it closes when main is green again",
        ));
    }
    let now = now_i64();
    let since = reset(repo)?;
    let c = db::open()?;
    let window = cfg.num("breaker_window")? as i64 * MINUTE;
    let failures = cfg.num("breaker_failures")? as i64;
    let from = (now - window).max(since);
    let ends: Vec<i64> = c
        .prepare(&format!(
            "SELECT ended FROM jobs WHERE project = ?1 AND ended >= ?2
                 AND code IS NOT NULL AND code != 0 AND {} AND {} ORDER BY ended",
            crate::aiq_errors::NOT_AIQ_ERROR,
            crate::account::NOT_REFUSED
        ))
        .db()?
        .query_map(params![repo.project, from], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let failed = ends.len() as i64;
    if failures > 0 && failed >= failures {
        // It closes once enough of these failures leave the window.
        let k = (failed - failures) as usize;
        return Ok(Some(format!(
            "{failed} jobs failed in the last {} min (breaker_failures = {failures}); it closes at {} \
             unless another job fails",
            window / MINUTE,
            crate::holds::clock(ends.get(k).copied().unwrap_or(now) + window)
        )));
    }
    let limited: i64 = c
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND ended >= ?2 AND {} AND {}
                 AND COALESCE(json_extract(data, '$.digest.plan_usage.resetsAt') * 1000, ?3 + 1) > ?3",
                crate::holds::LIMITED_SQL,
                // Those have the account's hold, tested every 5 minutes.
                crate::account::NOT_REFUSED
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
    let wasted = wasted(&c, &repo.project, day)?;
    let publishes = publishes(&c, &repo.project, day)?;
    let max = cfg.num("ceremony_max")? as i64;
    let min = cfg.num("ceremony_min_jobs")? as i64;
    let w = wasted.len() as i64;
    if max > 0 && counted_jobs(&c, &repo.project, day)? >= min && w > max * publishes.max(1) {
        return Ok(Some(format!(
            "ceremony: {w} wasted jobs (on tickets refused again for the same cause) for {publishes} \
             publishes in 24 h (ceremony_max = {max}); most: {}; {}",
            top_issues(&wasted).join(", "),
            closes_when(&wasted, publishes, max)
        )));
    }
    Ok(None)
}

/// What closes an open ceremony breaker: enough publishes to carry the
/// waste, or enough of the wasted jobs leaving the 24 h window.
fn closes_when(wasted: &[Wasted], publishes: i64, max: i64) -> String {
    let w = wasted.len() as i64;
    let need = (w + max - 1) / max.max(1);
    let more = (need - publishes).max(1);
    let mut s = format!(
        "it closes when {more} more ticket{} publish{}",
        if more == 1 { "" } else { "s" },
        if more == 1 { "es" } else { "" }
    );
    let k = (w - max * publishes.max(1)).max(1) as usize;
    let mut by_age: Vec<&Wasted> = wasted.iter().collect();
    by_age.sort_by_key(|x| x.started);
    if let Some(j) = by_age.get(k - 1) {
        s.push_str(&format!(
            ", or at {} when job {} ages out",
            crate::holds::clock(j.started + 24 * 60 * MINUTE),
            j.job
        ));
    }
    s
}

/// A job spent on a ticket that did not move forward: it ran between two
/// refusals of the ticket for the same cause (for a red gate, the same
/// failure).
#[derive(Debug, Clone, PartialEq)]
pub struct Wasted {
    pub job: i64,
    pub issue: String,
    pub started: i64,
}

/// The jobs that count at all: every engine job except one aiq or the
/// engine caused rather than the work: a job that failed on a plan usage
/// or rate limit, or within a minute (it did no work: the 2026-12-02 stall
/// counted four limit deaths as churn); an evidence job (it re-points
/// proof aiq mismatched); a job interrupted before it ended (a runner
/// restart or the owner's Stop).
fn counted() -> String {
    format!(
        "kind NOT IN ('gate', 'evidence') AND {} AND {}
         AND NOT (state = 'interrupted' AND code IS NULL)
         AND NOT (code IS NOT NULL AND code != 0
           AND ({} OR (ended IS NOT NULL AND ended - started < 60000)))",
        crate::aiq_errors::NOT_AIQ_ERROR,
        crate::account::NOT_REFUSED,
        crate::holds::LIMITED_SQL
    )
}

fn counted_jobs(c: &rusqlite::Connection, project: &str, from: i64) -> Result<i64> {
    c.query_row(
        &format!(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND started >= ?2 AND {}",
            counted()
        ),
        params![project, from],
        |r| r.get(0),
    )
    .db()
}

fn publishes(c: &rusqlite::Connection, project: &str, from: i64) -> Result<i64> {
    c.query_row(
        "SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'publish'
         AND to_state = 'published' AND at_ms >= ?2",
        params![project, from],
        |r| r.get(0),
    )
    .db()
}

/// A refusal: when, its cause and (for a red gate) its failure.
type Refusal<'a> = (i64, &'a str, Option<String>);

/// The wasted jobs started since `from` (see [`Wasted`]). A review job
/// counts for the ticket it reviews.
pub fn wasted(c: &rusqlite::Connection, project: &str, from: i64) -> Result<Vec<Wasted>> {
    let mut st = c
        .prepare(
            "SELECT at_ms, issue, json_extract(data, '$.cause'), json_extract(data, '$.reason')
             FROM events WHERE project = ?1 AND kind = 'integrate' AND to_state = 'refused'
             AND issue IS NOT NULL AND at_ms >= ?2 ORDER BY seq",
        )
        .db()?;
    let refusals = st
        .query_map(params![project, from - 7 * 24 * 60 * MINUTE], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut by: std::collections::BTreeMap<&str, Vec<Refusal>> = std::collections::BTreeMap::new();
    for (at, issue, cause, reason) in &refusals {
        // A red gate repeats when it fails the same way; a review only when
        // it upholds an earlier finding (new findings are not a loop).
        let sig = match cause.as_str() {
            "gate-red" => crate::repeat::red_signature(reason),
            "review" if reason.contains(crate::review_history::STILL_HOLD) => Some("held".into()),
            "review" => Some(String::new()),
            _ => None,
        };
        by.entry(issue).or_default().push((*at, cause, sig));
    }
    let mut out = Vec::new();
    let mut jobs = c
        .prepare(&format!(
            "SELECT id, started FROM jobs WHERE project = ?1 AND started >= ?2 AND started < ?3
             AND COALESCE(json_extract(data, '$.parent'), issue) = ?4 AND {} ORDER BY id",
            counted()
        ))
        .db()?;
    for (issue, rs) in by {
        for pair in rs.windows(2) {
            let ((a, ca, sa), (b, cb, sb)) = (&pair[0], &pair[1]);
            let repeat = if *ca == "review" {
                sb.as_deref() == Some("held")
            } else {
                sa == sb
            };
            if ca != cb || !repeat || *b < from {
                continue;
            }
            let rows = jobs
                .query_map(params![project, (*a).max(from), b, issue], |r| {
                    Ok(Wasted {
                        job: r.get(0)?,
                        issue: issue.to_string(),
                        started: r.get(1)?,
                    })
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            out.extend(rows);
        }
    }
    Ok(out)
}

/// Wasted jobs and publishes since `from`.
pub fn ceremony(c: &rusqlite::Connection, project: &str, from: i64) -> Result<(i64, i64)> {
    Ok((
        wasted(c, project, from)?.len() as i64,
        publishes(c, project, from)?,
    ))
}

fn top_issues(wasted: &[Wasted]) -> Vec<String> {
    let mut n: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    for w in wasted {
        *n.entry(&w.issue).or_default() += 1;
    }
    let mut v: Vec<(&str, i64)> = n.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    v.into_iter()
        .take(3)
        .map(|(i, n)| format!("{i} ({n})"))
        .collect()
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

    fn db() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE jobs (id INTEGER PRIMARY KEY, project TEXT, kind TEXT, state TEXT NOT NULL DEFAULT 'ok',
               started INTEGER, ended INTEGER, code INTEGER, issue TEXT, data TEXT NOT NULL DEFAULT '{}');
             CREATE TABLE events (seq INTEGER PRIMARY KEY, project TEXT, issue TEXT, kind TEXT,
               to_state TEXT, at_ms INTEGER, data TEXT NOT NULL DEFAULT '{}');",
        )
        .unwrap();
        c
    }

    fn job(
        c: &rusqlite::Connection,
        kind: &str,
        issue: &str,
        at: i64,
        state: &str,
        code: i64,
        data: &str,
    ) {
        c.execute(
            "INSERT INTO jobs(project, kind, state, started, ended, code, issue, data)
             VALUES ('p', ?1, ?2, ?3, ?3 + 600000, ?4, ?5, ?6)",
            params![kind, state, at, code, issue, data],
        )
        .unwrap();
    }

    fn event(c: &rusqlite::Connection, kind: &str, to: &str, issue: &str, at: i64, data: &str) {
        c.execute(
            "INSERT INTO events(project, issue, kind, to_state, at_ms, data) VALUES ('p', ?1, ?2, ?3, ?4, ?5)",
            params![issue, kind, to, at, data],
        )
        .unwrap();
    }

    fn refused(c: &rusqlite::Connection, issue: &str, at: i64, cause: &str, reason: &str) {
        let d = json!({"cause": cause, "reason": reason, "to": "ready"}).to_string();
        event(c, "integrate", "refused", issue, at, &d);
    }

    #[test]
    fn a_normal_flow_of_seven_jobs_per_merge_wastes_nothing() {
        // Four tickets, each built, reviewed, gated, refined, refused once
        // and reworked, reviewed again, then published: 7 jobs a merge.
        let c = db();
        for (n, id) in ["A-1", "A-2", "A-3", "A-4"].iter().enumerate() {
            let t = n as i64 * 100 * MINUTE;
            job(&c, "build", id, t, "ok", 0, "{}");
            job(
                &c,
                "verify",
                "R-1",
                t + MINUTE,
                "ok",
                0,
                &json!({"parent": id}).to_string(),
            );
            job(&c, "refine", id, t + 2 * MINUTE, "ok", 0, "{}");
            job(&c, "gate", id, t + 3 * MINUTE, "ok", 1, "{}");
            refused(
                &c,
                id,
                t + 4 * MINUTE,
                "gate-red",
                "gate red at Build: CS1002",
            );
            job(&c, "build", id, t + 5 * MINUTE, "ok", 0, "{}");
            job(
                &c,
                "verify",
                "R-2",
                t + 6 * MINUTE,
                "ok",
                0,
                &json!({"parent": id}).to_string(),
            );
            job(&c, "refine", id, t + 7 * MINUTE, "ok", 0, "{}");
            job(&c, "gate", id, t + 8 * MINUTE, "ok", 0, "{}");
            event(&c, "publish", "published", id, t + 9 * MINUTE, "{}");
        }
        assert_eq!(counted_jobs(&c, "p", 0).unwrap(), 24);
        assert_eq!(ceremony(&c, "p", 0).unwrap(), (0, 4));
    }

    #[test]
    fn repeated_same_cause_refusals_are_waste() {
        let c = db();
        // B-1: refused by review twice; the rework and its review between
        // the two refusals went nowhere.
        job(&c, "build", "B-1", 0, "ok", 0, "{}");
        refused(&c, "B-1", 10 * MINUTE, "review", "a finding");
        job(&c, "build", "B-1", 11 * MINUTE, "ok", 0, "{}");
        job(
            &c,
            "verify",
            "R-9",
            30 * MINUTE,
            "ok",
            0,
            r#"{"parent":"B-1"}"#,
        );
        refused(
            &c,
            "B-1",
            40 * MINUTE,
            "review",
            "the same finding; earlier findings still hold: R1.1",
        );
        // C-1: two red gates, a different failure each time: progress.
        refused(
            &c,
            "C-1",
            10 * MINUTE,
            "gate-red",
            "gate red at Build (Release): CS1002",
        );
        job(&c, "build", "C-1", 12 * MINUTE, "ok", 0, "{}");
        refused(
            &c,
            "C-1",
            50 * MINUTE,
            "gate-red",
            "gate red at Browser door tests: 2 failed",
        );
        // D-1: the same failing step twice (line numbers differ): waste.
        refused(
            &c,
            "D-1",
            10 * MINUTE,
            "gate-red",
            "gate red at Unit tests: 1 failed: X.Y line 12",
        );
        job(&c, "build", "D-1", 12 * MINUTE, "ok", 0, "{}");
        refused(
            &c,
            "D-1",
            50 * MINUTE,
            "gate-red",
            "gate red at Unit tests: 1 failed: X.Y line 40",
        );
        // F-1: a second failed review with only new findings: progress.
        refused(&c, "F-1", 10 * MINUTE, "review", "a finding");
        job(&c, "build", "F-1", 12 * MINUTE, "ok", 0, "{}");
        refused(&c, "F-1", 50 * MINUTE, "review", "another finding");
        let w: Vec<(i64, String)> = wasted(&c, "p", 0)
            .unwrap()
            .into_iter()
            .map(|w| (w.job, w.issue))
            .collect();
        assert_eq!(w, [(2, "B-1".into()), (3, "B-1".into()), (5, "D-1".into())]);
    }

    #[test]
    fn jobs_aiq_or_the_engine_caused_are_not_counted() {
        // Between two same-cause refusals of E-1: a limit death, a job
        // that died at once, an evidence job, a job a restart interrupted
        // and an aiq error. Only the one real rework counts.
        let c = db();
        refused(&c, "E-1", 0, "review", "x");
        let limit =
            r#"{"engine_result":{"result":"You've hit your 5-hour limit · resets 10:30pm"}}"#;
        job(&c, "build", "E-1", MINUTE, "failed", 1, limit);
        c.execute(
            "INSERT INTO jobs(project, kind, state, started, ended, code, issue)
             VALUES ('p', 'build', 'failed', 120000, 125000, 1, 'E-1')",
            [],
        )
        .unwrap();
        job(&c, "evidence", "E-1", 3 * MINUTE, "ok", 0, "{}");
        c.execute(
            "INSERT INTO jobs(project, kind, state, started, issue) VALUES ('p', 'build', 'interrupted', 240000, 'E-1')",
            [],
        )
        .unwrap();
        job(&c, "build", "E-1", 5 * MINUTE, "ok", 0, "{}");
        // aiq's own error (WEB-105-21's resumes, 2026-12-04), even one
        // that ran past a minute.
        let lost = r#"{"aiq_error":"the engine could not find the session"}"#;
        job(&c, "build", "E-1", 6 * MINUTE, "interrupted", 1, lost);
        refused(
            &c,
            "E-1",
            30 * MINUTE,
            "review",
            "x again; earlier findings still hold: R1.1",
        );
        let w = wasted(&c, "p", 0).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].job, 5);
        assert_eq!(counted_jobs(&c, "p", 0).unwrap(), 1);
    }

    #[test]
    fn an_open_breaker_says_what_would_close_it() {
        let w: Vec<Wasted> = (1..=8)
            .map(|n| Wasted {
                job: n,
                issue: "B-1".into(),
                started: n * 10 * MINUTE,
            })
            .collect();
        // 8 wasted, 1 publish, max 6: one more publish carries it, or the
        // two oldest leave the window (job 2 at 00:20 + 24 h).
        assert_eq!(
            closes_when(&w, 1, 6),
            "it closes when 1 more ticket publishes, or at 00:20 UTC when job 2 ages out"
        );
        assert_eq!(top_issues(&w), ["B-1 (8)"]);
        assert!(closes_when(&w, 0, 3).starts_with("it closes when 3 more tickets publish"));
    }
}
