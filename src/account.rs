//! The engine refuses the account (sign-in, billing or a usage limit): no
//! issue is charged. The worker classifies the job once ([`classify`],
//! `data.refused_by`); a build pauses in place ([`pause`]), any other kind is
//! put back ([`sweep`]); and that machine starts no engine job ([`hold`]) but
//! one now and then as the test, until one is answered ([`settle`]).

use crate::ait::Ait;
use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::Path;

/// SQL that holds for a job the engine did not refuse over the account.
pub const NOT_REFUSED: &str = "json_extract(data, '$.refused_by') IS NULL";

/// The hold (kv, project `*`): `{by, said, engine, since, at, next}`. An
/// agent's own hold has `:<machine>` after the key.
const KEY: &str = "account_hold";
/// When the last hold was lifted (kv, same suffix).
const LIFTED: &str = "account_lifted";

/// How often one job may start as the test while a hold stands.
fn every_ms() -> i64 {
    5 * i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000)
}

/// What the engine refused about the account (`signin`, `billing` or
/// `limit`) when that is why this job failed. Claude Code names the
/// category on its last message; the words that lead the engine's own
/// error are for engines and versions that do not. Words anywhere else
/// never count: an issue may be about signing in.
pub fn classify(code: Option<i64>, log: &str, data: &Value) -> Option<&'static str> {
    if crate::holds::limit_hit(code, data) {
        return Some("limit");
    }
    let result = &data["engine_result"];
    if code.is_none_or(|c| c == 0) || result["is_error"] != true {
        return None;
    }
    let last = log
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .find(|v| v["type"] == "assistant" && !v["parent_tool_use_id"].is_string());
    match last.as_ref().and_then(|v| v["error"].as_str()) {
        Some("authentication_failed" | "oauth_org_not_allowed" | "account_on_hold") => {
            return Some("signin");
        }
        Some("billing_error") => return Some("billing"),
        Some("unknown") | None => {}
        Some(_) => return None,
    }
    let said = result["result"].as_str().unwrap_or("").trim_start();
    let said = said.to_lowercase();
    let leads = |words: &[&str]| words.iter().any(|w| said.starts_with(w));
    if leads(&[
        "failed to authenticate",
        "not logged in",
        "login expired",
        "login reached its time limit",
        "invalid api key",
        "oauth token revoked",
        "oauth token has expired",
        "api error: 401",
        "unexpected status 401",
    ]) {
        Some("signin")
    } else if leads(&["credit balance is too low"]) {
        Some("billing")
    } else {
        None
    }
}

fn key(base: &str, machine: &str) -> String {
    if machine.is_empty() {
        base.to_string()
    } else {
        format!("{base}:{machine}")
    }
}

fn read(c: &Connection, machine: &str) -> Result<Option<Value>> {
    Ok(db::kv_get(c, "*", &key(KEY, machine))?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .filter(Value::is_object))
}

/// Records that the engine refused job `job` (`by`, in its words `said`):
/// its machine is held from now. A job older than the last lift says
/// nothing new; a limit whose reset is known has its own hold.
pub fn refused(job: i64, by: &str, said: &str) -> Result<()> {
    if by == "limit" && crate::holds::usage_hold()?.is_some() {
        return Ok(());
    }
    let c = db::open()?;
    let (started, engine, machine) = facts(&c, job)?;
    let now = now_i64();
    db::write(&c, |c| {
        let lifted = db::kv_get(c, "*", &key(LIFTED, &machine))?
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        if started < lifted {
            return Ok(());
        }
        let since = read(c, &machine)?
            .and_then(|h| h["since"].as_i64())
            .unwrap_or(now);
        let h = json!({"by": by, "said": crate::output::line(said, 200), "engine": engine,
            "since": since, "at": now, "next": now + every_ms()});
        db::kv_set(c, "*", &key(KEY, &machine), &h.to_string())
    })
}

/// When job `job` started, its engine, and the agent it ran on ("" here).
fn facts(c: &Connection, job: i64) -> Result<(i64, String, String)> {
    c.query_row(
        "SELECT started, COALESCE(json_extract(data, '$.engine'), ''),
         COALESCE(json_extract(data, '$.machine'), '') FROM jobs WHERE id = ?1",
        params![job],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .db()
}

fn held(h: &Value, now: i64) -> bool {
    now < h["next"].as_i64().unwrap_or(0)
}

/// What the hold says, as status, the idle row and Needs you show it.
fn text(h: &Value, machine: &str) -> String {
    let engine = h["engine"].as_str().unwrap_or("the engine");
    let place = if machine.is_empty() {
        "this PC".to_string()
    } else {
        format!("the agent {machine}")
    };
    let said = h["said"].as_str().unwrap_or("");
    let (what, next) = match h["by"].as_str() {
        Some("signin") => (
            "is signed out",
            match engine {
                "claude" => "run `claude auth login` in your own terminal there".to_string(),
                "codex" => "run `codex login` in your own terminal there".to_string(),
                e => format!("sign in to {e} again there"),
            },
        ),
        Some("billing") => (
            "is refused over its billing",
            "fix the account's credit or plan".to_string(),
        ),
        _ => ("is over a limit", "nothing, unless it lasts".to_string()),
    };
    format!(
        "{engine} {what} on {place} (it said: {said}), so no job starts there and no issue is \
         charged. NEXT: {next}; aiq tries one job every 5 minutes and goes on by itself (aiq \
         resume tries at once)"
    )
}

/// Why no engine job may start on this PC, in any project. `None` too when
/// a test is due ([`test_due`]): the next job to start is that test.
pub fn hold() -> Result<Option<String>> {
    hold_on("")
}

/// The same for the agent `machine` ("" is this PC).
pub fn hold_on(machine: &str) -> Result<Option<String>> {
    let c = db::open()?;
    Ok(read(&c, machine)?
        .filter(|h| held(h, now_i64()))
        .map(|h| text(&h, machine)))
}

/// Whether a hold stands here and one job may start to test it.
pub fn test_due() -> Result<bool> {
    let c = db::open()?;
    Ok(read(&c, "")?.is_some_and(|h| !held(&h, now_i64())))
}

/// Job `job` starts: under a hold on its engine it is the test, and the
/// next one waits its turn.
pub fn tried(job: i64) -> Result<()> {
    let c = db::open()?;
    let (_, engine, machine) = facts(&c, job)?;
    db::write(&c, |c| {
        let Some(mut h) = read(c, &machine)?.filter(|h| h["engine"] == engine.as_str()) else {
            return Ok(());
        };
        h["next"] = json!(now_i64() + every_ms());
        db::kv_set(c, "*", &key(KEY, &machine), &h.to_string())
    })
}

/// `aiq resume`: the next job tests every hold at once.
pub fn test_now() -> Result<()> {
    let c = db::open()?;
    for (machine, mut h) in all(&c)? {
        h["next"] = json!(0);
        db::kv_set(&c, "*", &key(KEY, &machine), &h.to_string())?;
    }
    Ok(())
}

/// Every hold that stands: the machine ("" is this PC) and its record.
fn all(c: &Connection) -> Result<Vec<(String, Value)>> {
    let mut st = c
        .prepare(
            "SELECT key, value FROM kv WHERE project = '*'
             AND (key = ?1 OR substr(key, 1, length(?1) + 1) = ?1 || ':') ORDER BY key",
        )
        .db()?;
    let rows = st
        .query_map(params![KEY], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows
        .into_iter()
        .filter_map(|(k, v)| {
            let h = serde_json::from_str::<Value>(&v)
                .ok()
                .filter(Value::is_object)?;
            let machine = k.split_once(':').map_or("", |(_, m)| m).to_string();
            Some((machine, h))
        })
        .collect())
}

/// The holds only the owner can end, as Needs-you items; a limit ends by
/// itself.
pub fn alarms(c: &Connection) -> Result<Vec<String>> {
    Ok(all(c)?
        .iter()
        .filter(|(_, h)| h["by"] != "limit")
        .map(|(m, h)| text(h, m))
        .collect())
}

/// Lifts each hold whose engine answered a job started after its last
/// refusal: a real model reply, or a job that ended well.
fn settle(repo: &Repo) -> Result<()> {
    let c = db::open()?;
    for (machine, h) in all(&c)? {
        let mut st = c
            .prepare(&format!(
                "SELECT id, COALESCE(json_extract(data, '$.log'), ''), COALESCE(code, 1) FROM jobs
                 WHERE started > ?1 AND kind != 'gate' AND {NOT_REFUSED}
                 AND json_extract(data, '$.engine') = ?2
                 AND COALESCE(json_extract(data, '$.machine'), '') = ?3"
            ))
            .db()?;
        let jobs = st
            .query_map(
                params![
                    h["at"].as_i64().unwrap_or(0),
                    h["engine"].as_str().unwrap_or(""),
                    machine
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        let answered = jobs.iter().find(|(_, log, code)| {
            *code == 0
                || crate::faults::first_turn(&std::fs::read_to_string(log).unwrap_or_default())
        });
        let Some((job, _, _)) = answered else {
            if unused(&c, &h)? {
                db::kv_set(&c, "*", &key(KEY, &machine), "")?;
            }
            continue;
        };
        db::write(&c, |c| {
            db::kv_set(c, "*", &key(LIFTED, &machine), &now_i64().to_string())?;
            db::kv_set(c, "*", &key(KEY, &machine), "")
        })?;
        events::append(
            repo,
            None,
            "account",
            "answered",
            json!({"job": job, "engine": h["engine"], "machine": machine, "by": h["by"],
                "since": h["since"]}),
        )?;
    }
    Ok(())
}

/// Whether no job tests the hold any more: its test was due for an hour
/// while jobs of other engines started, so nothing here uses that engine.
fn unused(c: &Connection, h: &Value) -> Result<bool> {
    let from = h["next"]
        .as_i64()
        .unwrap_or(0)
        .max(h["at"].as_i64().unwrap_or(0))
        + 12 * every_ms();
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM jobs WHERE started > ?1 AND kind != 'gate'
         AND json_extract(data, '$.engine') != ?2)",
        params![from, h["engine"].as_str().unwrap_or("")],
        |r| r.get(0),
    )
    .db()
}

/// Lifts the holds that are over, then puts back every job but a build
/// that the engine refused (state `refused`), whatever its kind: its claim
/// is given up, its scratch folder or half-made merge removed, and it ends
/// as interrupted, so the next tick that may starts it afresh. Run before
/// the claim sweeps and the collectors.
pub fn sweep(ait: &Ait, repo: &Repo) -> Result<Vec<Value>> {
    settle(repo)?;
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, kind, COALESCE(issue, ''), COALESCE(session, ''), data FROM jobs
             WHERE project = ?1 AND state = 'refused' ORDER BY id",
        )
        .db()?;
    type Row = (i64, String, String, String, String);
    let jobs: Vec<Row> = st
        .query_map(params![repo.project], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut rows = Vec::new();
    for (job, kind, issue, session, data) in jobs {
        let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        match put_back(ait, repo, &c, (job, &kind, &issue, &session), &d) {
            Ok(row) => rows.push(row),
            // One job's error is that job's (crate::isolate).
            Err(e) => rows.push(crate::isolate::failed(ait, repo, &kind, job, &issue, &e)?),
        }
    }
    Ok(rows)
}

fn put_back(
    ait: &Ait,
    repo: &Repo,
    c: &Connection,
    (job, kind, issue, session): (i64, &str, &str, &str),
    d: &Value,
) -> Result<Value> {
    let dir = Path::new(d["dir"].as_str().unwrap_or(""));
    if d["prepare"]["scratch"] == true {
        crate::review::remove_worktree(repo, dir);
    } else if kind == "refine" {
        let _ = crate::git::run(dir, &["merge", "--abort"]);
    }
    if !issue.is_empty() && !session.is_empty() {
        let claim = ait.show(issue)?["claim"].clone();
        if claim["status"] == "live" && claim["session"] == session {
            let g = claim["generation"].to_string();
            ait.as_session(session)
                .call(&["release", issue, "--gen", &g])?;
        }
    }
    // A retrospective's clock started with the job: wound back to before it.
    if kind == "retro"
        && let Some(since) = d["since"].as_i64()
    {
        db::kv_set(c, &repo.project, crate::retro::LAST, &since.to_string())?;
    }
    c.execute(
        "UPDATE jobs SET state = 'interrupted', ended = COALESCE(ended, ?1) WHERE id = ?2",
        params![now_i64(), job],
    )
    .db()?;
    let on = (!issue.is_empty()).then_some(issue);
    let by = &d["refused_by"];
    events::append(repo, on, kind, "refused", json!({"job": job, "by": by}))?;
    Ok(
        json!({"issue": on, "kind": kind, "job": job, "state": "put_back",
        "reason": format!("the engine refused the account ({}), not this work; it starts again \
            once the engine answers", by.as_str().unwrap_or(""))}),
    )
}

/// A build the engine refused over the account (`by`) did no wrong: paused,
/// not charged a stop, and resumed in its session. After a usage limit once
/// it resets (in 30 minutes when the engine named no reset); else as soon
/// as the hold lets it.
pub fn pause(repo: &Repo, job: i64, issue: &str, by: &str, data: &Value) -> Result<Value> {
    let limit = by == "limit";
    let minute = i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000);
    let until = if limit {
        crate::holds::rejected_until(&data["digest"]["plan_usage"])
            .map(|(t, _)| t + minute)
            .filter(|t| *t > now_i64())
            .unwrap_or_else(|| now_i64() + 30 * minute)
    } else {
        now_i64()
    };
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET state = 'paused', data = json_set(data, '$.resume_after', ?1, '$.paused_for', ?2) WHERE id = ?3",
        params![until, if limit { "limit" } else { "account" }, job],
    )
    .db()?;
    let reason = if limit {
        format!(
            "the engine's usage limit stopped it; it resumes after {}",
            crate::holds::clock(until)
        )
    } else {
        format!("the engine refused the account ({by}); it resumes once the engine answers")
    };
    events::append(
        repo,
        Some(issue),
        "build",
        "paused",
        json!({"job": job, "reason": reason}),
    )?;
    Ok(json!({"issue": issue, "job": job, "state": "paused", "reason": reason}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAID: &str = "Failed to authenticate: this login reached its time limit and cannot be \
                        renewed. Run `claude auth login` to sign in again";

    fn failed(said: &str) -> Value {
        json!({"engine_result": {"result": said, "is_error": true}})
    }

    fn message(error: &str) -> String {
        json!({"type": "assistant", "error": error, "message": {"model": "<synthetic>"}})
            .to_string()
    }

    #[test]
    fn the_engines_own_category_says_what_it_refused() {
        let by = |e: &str| classify(Some(1), &message(e), &failed("whatever it says"));
        assert_eq!(by("authentication_failed"), Some("signin"));
        assert_eq!(by("account_on_hold"), Some("signin"));
        assert_eq!(by("billing_error"), Some("billing"));
        assert_eq!(by("server_error"), None);
        // Another category wins over words that look like a sign-in's.
        let other = message("invalid_request");
        assert_eq!(classify(Some(1), &other, &failed(SAID)), None);
    }

    #[test]
    fn without_a_category_the_leading_words_count() {
        assert_eq!(classify(Some(1), "", &failed(SAID)), Some("signin"));
        let codex = "Not logged in. Run codex login";
        assert_eq!(classify(Some(1), "", &failed(codex)), Some("signin"));
        let credit = "Credit balance is too low";
        assert_eq!(classify(Some(1), "", &failed(credit)), Some("billing"));
        let limit = failed("You've hit your 5-hour limit");
        assert_eq!(classify(Some(1), "", &limit), Some("limit"));
    }

    #[test]
    fn work_about_signing_in_is_never_a_refusal() {
        // A job that ended well, whatever it says.
        let done = json!({"engine_result": {"result": SAID, "is_error": false}});
        assert_eq!(classify(Some(0), "", &done), None);
        // A failure that only talks about it.
        let talk = failed("The sign-in test failed to authenticate the user: 401");
        assert_eq!(classify(Some(1), "", &talk), None);
        // A subagent's refusal is not the job's.
        let sub = json!({"type": "assistant", "error": "authentication_failed",
            "parent_tool_use_id": "t1", "message": {}});
        let bad = failed("the build broke");
        assert_eq!(classify(Some(1), &sub.to_string(), &bad), None);
        // Stopped by the watchdog: it has its own reason.
        assert_eq!(classify(None, "", &failed(SAID)), None);
    }

    #[test]
    fn the_hold_says_what_to_do_and_a_limit_asks_nothing() {
        let h = json!({"by": "signin", "said": "x", "engine": "claude"});
        assert!(text(&h, "").contains("NEXT: run `claude auth login`"));
        assert!(text(&h, "attic").contains("on the agent attic"));
        let h = json!({"by": "limit", "said": "x", "engine": "claude"});
        assert!(!text(&h, "").contains("auth login"));
    }
}
