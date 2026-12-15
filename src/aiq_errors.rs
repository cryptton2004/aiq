//! aiq's own engine errors: a job whose engine failed before its first
//! turn, because of how aiq started it, not because of the work.
//!
//! The night of 2026-12-04 is the incident: a build that
//! came back to ready was started with the resume command and a new
//! session id, so the engine answered "No conversation found with session
//! ID" in 0 ms, 0 turns. 18 of 29 failed builds were this; each counted
//! toward the breaker (open about 1.5 hours) and two of them blocked the
//! issue on the owner.
//!
//! Such a job is recorded with `data.aiq_error` (why). It never counts
//! toward the breaker, never charges the issue a stop, and shows on the
//! dashboard as an aiq error. A build that hit one goes on at once in a
//! fresh session on the same branch (dispatch); a fresh session that hits
//! one too waits `aiq_error_pause_minutes` before the next try. Past
//! `fault_retries` of them the issue is parked ([`crate::faults`]).

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::launch::{Resume, launch};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

/// SQL that holds for a job that was not one of aiq's own errors.
pub const NOT_AIQ_ERROR: &str = "json_extract(data, '$.aiq_error') IS NULL";

/// Why a job that ended this way is aiq's own error, if it is: the engine
/// exited non-zero before its first turn (no model request at all), or
/// could not find the session it was told to resume. A usage-limit death
/// is not one (it has its own pause). `data` is the job's record as the
/// worker writes it (`engine_result`, `digest`).
pub fn classify(code: Option<i32>, log: &Path, data: &Value) -> Option<String> {
    let c = code.filter(|c| *c != 0)?;
    if crate::holds::limit_hit(Some(i64::from(c)), data) {
        return None;
    }
    let text = std::fs::read_to_string(log).unwrap_or_default();
    if let Some(line) = text
        .lines()
        .find(|l| l.contains("No conversation found"))
        .map(|l| crate::output::line(l.trim(), 160))
    {
        let said = serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|v| v["errors"][0].as_str().map(str::to_string))
            .unwrap_or(line);
        return Some(format!(
            "the engine could not find the session aiq told it to resume ({said})"
        ));
    }
    let turns = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v["type"] == "assistant" && v["message"]["usage"].is_object())
        .count();
    let result = &data["digest"]["result"];
    let no_turns = result["turns"].as_i64().is_none_or(|n| n == 0);
    (turns == 0 && no_turns).then(|| {
        format!("the engine exited with code {c} before its first turn (no model request)")
    })
}

/// A build job that hit one of aiq's own errors.
pub struct Failed<'a> {
    pub job: i64,
    pub issue: &'a str,
    pub attempt: i64,
    /// Stops charged so far; an aiq error adds none.
    pub stops: i64,
    pub lane: i64,
    pub data: &'a Value,
}

/// After a build job hit aiq's own error (`why`): it goes on at once in a
/// fresh session on the same branch; when that fresh session hit one too,
/// it waits `aiq_error_pause_minutes` (paused, not blocked) and tries again.
pub fn after(ait: &Ait, repo: &Repo, cfg: &Config, f: &Failed, why: &str) -> Result<Value> {
    events::append(
        repo,
        Some(f.issue),
        "build",
        "aiq-error",
        json!({"job": f.job, "reason": why}),
    )?;
    // Capped: past `fault_retries` such faults the issue is parked, not
    // retried for ever.
    let n = crate::faults::count(repo, "build", f.issue)?;
    if n > cfg.num("fault_retries")? as i64 {
        let c = db::open()?;
        c.execute(
            "UPDATE jobs SET state = 'interrupted', ended = COALESCE(ended, ?1) WHERE id = ?2",
            params![now_i64(), f.job],
        )
        .db()?;
        let reason = crate::faults::parked_reason("build", n, why);
        ait.as_session(&format!(
            "{}build-{}",
            cfg.get("session_prefix", "aiq-"),
            f.issue
        ))
        .state(f.issue, "blocked", &reason)?;
        return Ok(json!({"issue": f.issue, "job": f.job, "state": "parked", "reason": reason}));
    }
    if f.data["fresh_retry"] != true {
        return fresh(ait, repo, cfg, f);
    }
    let minutes = cfg.num("aiq_error_pause_minutes")?;
    let until =
        now_i64() + i64::try_from(minutes * crate::worker::minute_ms()).unwrap_or(i64::MAX / 2);
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET state = 'paused', data = json_set(data, '$.resume_after', ?1,
         '$.paused_for', 'aiq_error') WHERE id = ?2",
        params![until, f.job],
    )
    .db()?;
    let reason = format!(
        "aiq could not start the engine twice ({why}); not charged to the work, it tries a fresh \
         session again at {}",
        crate::holds::clock(until)
    );
    events::append(
        repo,
        Some(f.issue),
        "build",
        "paused",
        json!({"job": f.job, "reason": reason}),
    )?;
    Ok(json!({"issue": f.issue, "job": f.job, "state": "paused", "reason": reason}))
}

/// Starts the build again in a fresh session on the same branch, with the
/// brief the failed job had (the reason it was sent back, review findings
/// included, and the issue's notes). Not a stop: the issue is not charged.
pub fn fresh(ait: &Ait, repo: &Repo, cfg: &Config, f: &Failed) -> Result<Value> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET state = 'interrupted', ended = COALESCE(ended, ?1) WHERE id = ?2",
        params![now_i64(), f.job],
    )
    .db()?;
    let head = "aiq could not resume or start your earlier session, so this is a fresh \
                session on the same branch";
    let why = match f.data["resume_why"].as_str().filter(|w| !w.is_empty()) {
        Some(w) => format!("{head}. Before that: {w}"),
        None => format!("{head}; carry on from the branch"),
    };
    let resume = Resume {
        engine_session: String::new(),
        attempt: f.attempt + 1,
        stops: f.stops,
        from: Some(f.job),
        why,
        minutes: None,
    };
    let mut r = launch(ait, repo, cfg, f.issue, f.lane, Some(&resume))?;
    if let Some(job) = r["job"].as_i64() {
        c.execute(
            "UPDATE jobs SET data = json_set(data, '$.fresh_retry', json('true')) WHERE id = ?1",
            params![job],
        )
        .db()?;
    }
    r["state"] = json!("resumed");
    r["reason"] = json!(resume.why);
    Ok(r)
}

/// aiq's own errors since `from`: how many, and the newest one's reason.
pub fn since(project: &str, from: i64) -> Result<(i64, Option<String>)> {
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND ended >= ?2
             AND json_extract(data, '$.aiq_error') IS NOT NULL",
            params![project, from],
            |r| r.get(0),
        )
        .db()?;
    let last: Option<String> = c
        .query_row(
            "SELECT json_extract(data, '$.aiq_error') FROM jobs WHERE project = ?1 AND ended >= ?2
             AND json_extract(data, '$.aiq_error') IS NOT NULL ORDER BY ended DESC LIMIT 1",
            params![project, from],
            |r| r.get(0),
        )
        .ok();
    Ok((n, last))
}

/// The dashboard tile for aiq's own errors over the last 24 hours, and the
/// issues parked because a green gate of theirs did not publish.
pub fn tile(project: &str, now: i64) -> Result<Value> {
    let (n, last) = since(project, now - 24 * 3_600_000)?;
    let (parked, why) = crate::outcome::tile_part(project)?;
    let note = match (why, last) {
        (Some(p), _) => format!("{parked} parked; {}", crate::output::line(&p, 80)),
        (None, Some(l)) => format!(
            "not charged to the work; last: {}",
            crate::output::line(&l, 80)
        ),
        (None, None) => "engine jobs aiq failed to start; none".to_string(),
    };
    let value = if parked > 0 {
        format!("{n} in 24 h, {parked} parked")
    } else {
        format!("{n} in 24 h")
    };
    Ok(json!({
        "label": "aiq errors",
        "value": value,
        "note": note,
        "tone": if parked > 0 { "bad" } else if n > 0 { "warn" } else { "plain" },
    }))
}

/// How an engine that ended itself (`code`) ended, with the text of its
/// last result when that result is an error (`is_error`): "Prompt is too
/// long", an API error, a usage limit. Without it a review stopped as
/// "the engine exited with code 1" and the owner had to open its log
/// (2026-12-15).
pub fn said(code: Option<i32>, why: String, result: &Value) -> String {
    let text = result["result"].as_str().map(str::trim).unwrap_or("");
    if code.is_none() || result["is_error"] != true || text.is_empty() {
        return why;
    }
    let mut cut: String = text.chars().take(200).collect();
    if cut.len() < text.len() {
        cut.push_str("...");
    }
    format!("{why}{ENGINE_SAID}{cut}")
}

/// How the engine's own words start in a reason. What comes after is the
/// engine's text, not aiq's: a reason is classified by [`own`] only.
pub const ENGINE_SAID: &str = "; engine said: ";

/// The part of `reason` aiq wrote, without the engine's words: what a
/// reason is classified by, so engine text such as "finish refused" or
/// "protected path" never sends work down a wrong path.
pub fn own(reason: &str) -> &str {
    reason.split(ENGINE_SAID).next().unwrap_or(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(name: &str, lines: &[&str]) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-errors-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("engine.log");
        std::fs::write(&p, lines.join("\n")).unwrap();
        p
    }

    #[test]
    fn a_lost_session_and_a_zero_turn_exit_are_aiq_errors() {
        // WEB-105-21's job 420, as the engine logged it (shortened).
        let lost = log(
            "lost",
            &[
                "No conversation found with session ID: 33df7c3d-f3d4",
                r#"{"type":"result","subtype":"error_during_execution","duration_ms":0,"is_error":true,"num_turns":0,"errors":["No conversation found with session ID: 33df7c3d-f3d4"]}"#,
            ],
        );
        let d = json!({"digest": {"result": {"subtype": "error_during_execution", "turns": 0}}});
        let why = classify(Some(1), &lost, &d).unwrap();
        assert!(why.contains("No conversation found"), "{why}");
        assert!(classify(Some(0), &lost, &d).is_none());
        assert!(classify(None, &lost, &d).is_none());

        let early = log("early", &[r#"{"type":"system","subtype":"init"}"#]);
        let why = classify(Some(2), &early, &json!({})).unwrap();
        assert!(why.contains("before its first turn"), "{why}");

        // Work was done (a model request): the work's failure, not aiq's.
        let worked = log(
            "worked",
            &[r#"{"type":"assistant","message":{"usage":{"input_tokens":5,"output_tokens":1}}}"#],
        );
        assert!(classify(Some(1), &worked, &json!({})).is_none());
        // A usage-limit death has its own pause.
        let limited = json!({"engine_result": {"result": "You've hit your 5-hour limit"}});
        assert!(classify(Some(1), &early, &limited).is_none());
        for p in [lost, early, worked] {
            let _ = std::fs::remove_dir_all(p.parent().unwrap());
        }
    }

    #[test]
    fn an_engine_errors_text_goes_into_its_reason() {
        let r = json!({"is_error": true, "result": "Prompt is too long · the request is \
            ~1047508 tokens (limit 1000000)"});
        let why = said(Some(1), "the engine exited with code 1".into(), &r);
        assert!(
            why.starts_with("the engine exited with code 1; engine said: Prompt is too long"),
            "{why}"
        );
        let long = json!({"is_error": true, "result": "x".repeat(500)});
        assert_eq!(
            said(Some(1), "w".into(), &long).len(),
            "w".len() + ENGINE_SAID.len() + 200 + 3
        );
        // What the engine says never classifies the reason.
        let r = json!({"is_error": true, "result": "finish refused: protected path x"});
        let why = said(Some(1), "the engine exited with code 1".into(), &r);
        assert_eq!(own(&why), "the engine exited with code 1");
        assert!(!crate::rework::is_work(&why));
        assert_eq!(
            crate::triage::cause(&format!("review stopped twice: {why} wake: owner")),
            Some("review")
        );
        // Not an error, or a run the watchdog stopped: as before.
        let ok = json!({"is_error": false, "result": "done"});
        assert_eq!(said(Some(0), "w".into(), &ok), "w");
        assert_eq!(said(None, "w".into(), &r), "w");
    }
}
