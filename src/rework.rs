//! Rework (design §11): a refused or held issue goes back to its builder.
//! Whether that resumes the builder's session or starts a fresh one is
//! chosen by what a resume would cost. Every build job, the first one too,
//! runs under a token ceiling (three times the project's median first
//! build).

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::launch::Resume;
use crate::measures::{Job, median};
use crate::worker::RESUME_MAX_CONTEXT;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Rework goes back to the builder's own session (§11): the issue was
/// refused or held since its last build, and that build ended within
/// `resume_hours`.
pub fn rework(ait: &Ait, repo: &Repo, cfg: &Config, id: &str) -> Result<Option<Resume>> {
    let c = db::open()?;
    let last: Option<(i64, Option<i64>, String, i64)> = c
        .query_row(
            "SELECT id, ended, data, attempt FROM jobs WHERE project = ?1 AND kind = 'build' AND issue = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo.project, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .db()?;
    let Some((job, ended, data, attempt)) = last else {
        return Ok(None);
    };
    let show = ait.show(id)?;
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    // It waited on another issue that is done now: back to its builder's
    // session however long the wait took.
    if let Some(why) = crate::waits::resume_reason(ait, &show) {
        return Ok(Some(Resume {
            engine_session: d["engine_session"].as_str().unwrap_or("").to_string(),
            attempt: attempt + 1,
            stops: 0,
            from: Some(job),
            why,
        }));
    }
    let hours = cfg.num("resume_hours")?;
    let age = now_i64() - ended.unwrap_or(0);
    if age > i64::try_from(hours * 3_600_000).unwrap_or(i64::MAX) {
        return Ok(None);
    }
    let Some(note) = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
        .rfind(|b| b.starts_with("finish refused") || b.starts_with("finish held"))
    else {
        return Ok(None);
    };
    Ok(Some(Resume {
        engine_session: d["engine_session"].as_str().unwrap_or("").to_string(),
        attempt: attempt + 1,
        stops: 0,
        from: Some(job),
        why: format!("your work was sent back: {note}"),
    }))
}

/// Resume the earlier session (`true`) or start a fresh one, and why.
pub fn choose_session(context: Option<i64>, after_ceiling: bool) -> (bool, String) {
    match context {
        _ if after_ceiling => (
            false,
            "the last run stopped at its token ceiling: a fresh session with a tight brief"
                .to_string(),
        ),
        Some(n) if n > RESUME_MAX_CONTEXT => (
            false,
            format!(
                "its session had {n} tokens of context (over {RESUME_MAX_CONTEXT}); a resume \
                 re-reads all of it on every request, a fresh session starts from the brief"
            ),
        ),
        Some(n) => (
            true,
            format!("its session had {n} tokens of context: resuming keeps what it learnt"),
        ),
        None => (
            true,
            "the earlier session's size is not known: resumed".to_string(),
        ),
    }
}

pub fn stopped_at_ceiling(job: i64) -> Result<bool> {
    let c = db::open()?;
    let why: Option<Option<String>> = c
        .query_row(
            "SELECT json_extract(data, '$.why') FROM jobs WHERE id = ?1",
            params![job],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    Ok(why.flatten().is_some_and(|w| crate::worker::at_ceiling(&w)))
}

/// Input tokens of the project's last 20 first builds that finished.
pub fn first_builds(project: &str) -> Result<Vec<i64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT tokens_in FROM jobs WHERE project = ?1 AND kind = 'build' AND attempt = 1
             AND code = 0 AND tokens_in > 0 ORDER BY id DESC LIMIT 20",
        )
        .db()?;
    st.query_map(params![project], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()
}

/// Until a project has three first builds to measure, a build may read
/// this many tokens.
pub const REWORK_CEILING_DEFAULT: i64 = 5_000_000;

/// A build job's ceiling: three times the median first build's input
/// (at least a million tokens), so a rework that reads far more than a
/// whole first build is stopped. APP-6-10's last rework read 29.7M where
/// a first build reads about 1.1M.
/// Also where it comes from, as a stop reason says it.
pub fn ceiling(first_builds: Vec<i64>) -> (i64, String) {
    let default = || {
        (
            REWORK_CEILING_DEFAULT,
            format!(
                "the {REWORK_CEILING_DEFAULT} default until three first builds of this project finish"
            ),
        )
    };
    if first_builds.len() < 3 {
        return default();
    }
    match crate::measures::median(first_builds) {
        Some(m) if 3 * m >= 1_000_000 => (
            3 * m,
            format!("three times this project's median first build of {m}"),
        ),
        Some(m) => (
            1_000_000,
            format!("the 1000000 floor (this project's median first build is {m})"),
        ),
        None => default(),
    }
}

/// Build tokens by attempt (1 is the first build; 2, 3 and "4+" are
/// rework): jobs, total and median tokens, and for rework how many resumed
/// the earlier session and how many stopped at the token ceiling. It shows
/// whether rework got cheaper.
pub fn build_attempts(all: &[Job]) -> Vec<Value> {
    let mut by: BTreeMap<i64, Vec<&Job>> = BTreeMap::new();
    for j in all.iter().filter(|j| j.kind == "build" && j.tokens > 0) {
        by.entry(j.attempt.clamp(1, 4)).or_default().push(j);
    }
    by.into_iter()
        .map(|(a, js)| {
            let tokens: Vec<i64> = js.iter().map(|j| j.tokens).collect();
            json!({
                "attempt": if a >= 4 { json!("4+") } else { json!(a) },
                "jobs": js.len(),
                "tokens": tokens.iter().sum::<i64>(),
                "median": median(tokens),
                "resumed": js.iter().filter(|j| j.data["resumed_session"] == true).count(),
                "at_ceiling": js.iter().filter(|j| j.data["why"].as_str()
                    .is_some_and(crate::worker::at_ceiling)).count(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_session_is_not_resumed() {
        // OPS-100-66's job 86 resumed a 443k session: 3.6M tokens to run
        // seven test commands.
        let (resume, why) = choose_session(Some(443_257), false);
        assert!(!resume);
        assert!(why.contains("443257 tokens of context"), "{why}");
        assert!(choose_session(Some(69_310), false).0);
        assert!(choose_session(None, false).0);
        // After a stop at the ceiling, never the same session again.
        assert!(!choose_session(Some(10_000), true).0);
    }

    #[test]
    fn the_ceiling_is_three_first_builds() {
        // A tenant's first builds, 2026-12-01/02 (tokens in).
        let firsts = vec![
            286_105, 11_280_690, 6_844_094, 7_294_462, 1_549_335, 461_861, 580_364, 6_849_097,
            513_284, 589_650,
        ];
        // median() takes the upper of the middle pair: 1,549,335.
        assert_eq!(ceiling(firsts).0, 4_648_005);
        assert_eq!(ceiling(vec![100, 200]).0, REWORK_CEILING_DEFAULT);
        assert_eq!(ceiling(vec![100, 200, 300]).0, 1_000_000);
        assert!(
            ceiling(vec![100, 200, 300])
                .1
                .starts_with("the 1000000 floor")
        );
        assert!(
            ceiling(vec![1])
                .1
                .contains("default until three first builds")
        );
        assert!(
            ceiling(vec![1_000_000, 2_000_000, 3_000_000])
                .1
                .contains("median first build of 2000000")
        );
    }

    fn build(attempt: i64, tokens: i64, data: Value) -> Job {
        Job {
            id: 0,
            kind: "build".into(),
            issue: None,
            started: 0,
            ended: None,
            code: Some(0),
            tokens,
            attempt,
            data,
            own_cost: None,
        }
    }

    #[test]
    fn stats_split_first_builds_from_rework_by_attempt() {
        let all = vec![
            build(1, 1_000, json!({})),
            build(1, 3_000, json!({})),
            build(2, 9_000, json!({"resumed_session": true})),
            build(
                2,
                2_000,
                json!({"resumed_session": false,
                "why": format!("{}5000000 tokens read", crate::worker::CEILING)}),
            ),
            // Older aiq's wording still counts.
            build(
                5,
                7_000,
                json!({"resumed_session": true,
                "why": "stopped at the rework ceiling: 9000000 tokens read"}),
            ),
        ];
        let a = build_attempts(&all);
        assert_eq!(a.len(), 3);
        assert_eq!(a[0]["attempt"], 1);
        assert_eq!(a[0]["tokens"], 4_000);
        assert_eq!(a[1]["attempt"], 2);
        assert_eq!(a[1]["jobs"], 2);
        assert_eq!(a[1]["resumed"], 1);
        assert_eq!(a[1]["at_ceiling"], 1);
        assert_eq!(a[2]["attempt"], "4+");
        assert_eq!(a[2]["at_ceiling"], 1);
    }
}
