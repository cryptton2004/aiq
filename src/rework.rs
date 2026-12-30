//! Rework (design §11): a refused or held issue goes back to its builder.
//! Whether that resumes the builder's session or starts a fresh one is
//! chosen by what a resume would cost.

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

/// Rework of an issue that was refused or held: back to the builder's own
/// session (§11) when its last build ended within `resume_hours`, else a
/// fresh one. Either way the refusal reaches the brief: a fresh builder
/// that never saw it repeats the refused work. An issue first built by
/// hand has no aiq session, and gets its refusal too.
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
    let show = ait.show(id)?;
    let Some((job, ended, data, attempt)) = last else {
        return Ok(sent_back(&show).map(|why| Resume {
            engine_session: String::new(),
            attempt: 2,
            stops: 0,
            from: None,
            why,
            minutes: None,
        }));
    };
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    // It waited on another issue that is done now: back to its builder's
    // session however long the wait took.
    if let Some(why) = crate::waits::resume_reason(ait, repo, cfg, &show) {
        return Ok(Some(Resume {
            engine_session: d["engine_session"].as_str().unwrap_or("").to_string(),
            attempt: attempt + 1,
            stops: 0,
            from: Some(job),
            why,
            minutes: None,
        }));
    }
    let hours = cfg.num("resume_hours")?;
    let age = now_i64() - ended.unwrap_or(0);
    let recent = age <= i64::try_from(hours * 3_600_000).unwrap_or(i64::MAX);
    let session = d["engine_session"].as_str().filter(|_| recent);
    Ok(sent_back(&show).map(|why| Resume {
        engine_session: session.unwrap_or("").to_string(),
        attempt: attempt + 1,
        stops: 0,
        from: Some(job),
        why,
        minutes: None,
    }))
}

fn is_sent_back(note: &str) -> bool {
    note.starts_with("finish refused") || note.starts_with("finish held")
}

/// Why the issue came back: its newest refusal or hold note, unless work was
/// submitted after it (that work answered it).
fn sent_back(show: &Value) -> Option<String> {
    show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
        .rfind(|b| is_sent_back(b) || crate::proof::submission(b).is_some())
        .filter(|b| is_sent_back(b))
        .map(|note| format!("your work was sent back: {note}"))
}

/// Every test that failed in the red gate that `sent` (the refusal in the
/// brief) is about, one per line (the refusal's text names five): empty
/// when five or fewer. aiq records a refusal right after its note, so an
/// older record is another refusal's, whatever its text: then empty too.
pub fn failed_tests(repo: &Repo, id: &str, show: &Value, sent: &str) -> Result<String> {
    /// Names a brief lists before it only counts the rest.
    const MOST: usize = 100;
    let noted = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|n| {
            n["body"]
                .as_str()
                .is_some_and(|b| is_sent_back(b) && sent.contains(b))
        })
        .and_then(|n| n["at_ms"].as_i64());
    let Some(noted) = noted else {
        return Ok(String::new());
    };
    let c = db::open()?;
    let list: Option<String> = c
        .query_row(
            "SELECT json_extract(data, '$.failed') FROM events WHERE project = ?1 AND issue = ?2
             AND kind = 'integrate' AND to_state = 'refused'
             AND at_ms >= ?3 AND instr(?4, '[gate-red]: ' || json_extract(data, '$.reason')) > 0
             ORDER BY seq LIMIT 1",
            params![repo.project, id, noted, sent],
            |r| r.get(0),
        )
        .optional()
        .db()?
        .flatten();
    let failed: Vec<String> = list
        .and_then(|l| serde_json::from_str(&l).ok())
        .unwrap_or_default();
    if failed.len() <= 5 {
        return Ok(String::new());
    }
    let mut t: String = failed
        .iter()
        .take(MOST)
        .map(|f| format!("- {f}\n"))
        .collect();
    if failed.len() > MOST {
        t.push_str(&format!("- and {} more\n", failed.len() - MOST));
    }
    Ok(t)
}

/// Resume the earlier session (`true`) or start a fresh one, and why.
pub fn choose_session(context: Option<i64>, on_tokens: bool) -> (bool, String) {
    match context {
        _ if on_tokens => (
            false,
            "the last run stopped at a token limit: a fresh session with a tight brief".to_string(),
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

/// A reason that sends the work back (a refusal or a hold), as opposed to
/// a stop of the run doing it.
pub fn is_work(why: &str) -> bool {
    let why = crate::aiq_errors::own(why);
    why.contains("finish refused") || why.contains("finish held")
}

/// What a new run is sent back for: its own reason when that is a refusal
/// or a hold, else what the run it continues was sent back for.
pub fn work_of(why: &str, from: Option<i64>) -> Result<Option<String>> {
    if is_work(why) {
        return Ok(Some(why.to_string()));
    }
    let Some(job) = from else {
        return Ok(None);
    };
    let c = db::open()?;
    let w: Option<Option<String>> = c
        .query_row(
            "SELECT json_extract(data, '$.work_why') FROM jobs WHERE id = ?1",
            params![job],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    Ok(w.flatten())
}

/// Whether the run `job` ended because it had read too much, or stood still.
pub fn stopped_on_tokens(job: i64) -> Result<bool> {
    let c = db::open()?;
    let why: Option<Option<String>> = c
        .query_row(
            "SELECT json_extract(data, '$.why') FROM jobs WHERE id = ?1",
            params![job],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    Ok(why.flatten().is_some_and(|w| {
        crate::meter::limits::at_ceiling(&w) || crate::meter::limits::is_stuck(&w)
    }))
}

/// Build tokens by attempt (1 is the first build; 2, 3 and "4+" are
/// rework): jobs, total and median tokens, and for rework how many resumed
/// the earlier session and how many stopped at a token limit. It shows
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
                    .is_some_and(crate::meter::limits::at_ceiling)).count(),
                "stuck": js.iter().filter(|j| j.data["why"].as_str()
                    .is_some_and(crate::meter::limits::is_stuck)).count(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_counts_until_work_is_submitted_after_it() {
        let show = |notes: &[&str]| json!({"notes": notes.iter().map(|b| json!({"body": b})).collect::<Vec<_>>()});
        let why = |n: &[&str]| sent_back(&show(n));
        let red = "finish refused [gate-red]: T";
        let first = format!("submitted {}", "a".repeat(40));
        let second = format!("submitted {}", "b".repeat(40));
        assert!(
            why(&[&first, red, "submitted logs to the maintainer"])
                .is_some_and(|w| w.ends_with(red))
        );
        assert_eq!(why(&[&first, red, &second]), None);
        assert!(why(&[red, &second, "finish held: X"]).is_some_and(|w| w.ends_with("X")));
    }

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
                "why": format!("{}5000000 tokens read", crate::meter::limits::CEILING)}),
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
