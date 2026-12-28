//! The gate canary (design §16, item 26): on a schedule, aiq runs the
//! project's gate on a commit known to fail it (`canary_commit`). A gate
//! that passes it can no longer be trusted to catch anything, so that
//! raises an alarm the owner sees in `aiq status` until a later canary run
//! fails as it should. No model is called.
//!
//! It runs at most every `canary_hours` (default 24), after integration in
//! a tick, in the gate worktree, under the gate lock.

use crate::config::{Config, Repo};
use crate::db;
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::reconcile::short;
use crate::{gate, git, queue};
use serde_json::{Value, json};

const LAST: &str = "canary_last";
const ALARM: &str = "canary_alarm";

/// Runs the canary if one is configured and due. `None` when it did not run.
pub fn maybe(repo: &Repo, cfg: &Config) -> Result<Option<Value>> {
    let Some(want) = cfg.values.get("canary_commit") else {
        return Ok(None);
    };
    let hours = cfg.num("canary_hours")?;
    let c = db::open()?;
    let last = db::kv_get(&c, &repo.project, LAST)?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let every = i64::try_from(hours.saturating_mul(3_600_000)).unwrap_or(i64::MAX);
    if now_i64() - last < every {
        return Ok(None);
    }
    let Some(commit) = git::commit(&repo.root, want)? else {
        return Err(AiqError::config(format!(
            "canary_commit '{want}' is not a commit in this repository"
        ))
        .next("point canary_commit at a commit (or tag) the gate must fail"));
    };
    // No room for a gate on this PC now: the canary runs another time.
    // The canary has no job row: its starting mark, kept for its whole
    // run, lets builds and other gates see it.
    let crate::gatemem::Room::Go(mut starting) = crate::gatemem::hold(repo, cfg)? else {
        return Ok(None);
    };
    let _gate = queue::file_lock(
        repo,
        "gate.lock",
        "another aiq is integrating in this repository",
    )?;
    let wt = gate::worktree(repo, cfg)?;
    let dir = gate::run_dir(repo, "canary")?;
    gate::checkout(&wt, &commit)?;
    let env = [
        ("GATE_CITED_TESTS", String::new()),
        ("AIQ_CANARY", "1".to_string()),
    ];
    starting.started(repo, false)?;
    let Some(ran) = gate::run(repo, cfg, "gate", &wt, &dir, &env, &mut |_| Ok(()))? else {
        return Ok(None);
    };
    let log = ran.log.to_string_lossy().to_string();
    db::kv_set(&c, &repo.project, LAST, &now_i64().to_string())?;
    let passed = ran.code == Some(0);
    events::append(
        repo,
        None,
        "canary",
        if passed { "passed" } else { "failed" },
        json!({"commit": commit, "code": ran.code, "seconds": ran.seconds, "log": log}),
    )?;
    if passed {
        let msg = format!(
            "the gate passed the canary commit {}, which it must fail: it may be catching nothing (log {log})",
            short(&commit)
        );
        let parts = json!({"headline": "The gate passed a commit it must fail",
            "happened": format!("The gate passed the canary commit {}, a commit known to fail it.", short(&commit)),
            "cause": "The gate may be catching nothing: its tests may be skipped, missing or always passing.",
            "next": "Read the gate log, fix the gate, and the alarm clears on the next canary run that fails.",
            "log": log});
        raise(&c, &repo.project, ALARM, &msg, &parts)?;
        return Ok(Some(
            json!({"state": "alarm", "commit": commit, "reason": msg}),
        ));
    }
    raise(&c, &repo.project, ALARM, "", &Value::Null)?;
    Ok(Some(
        json!({"state": "ok", "commit": commit, "code": ran.code}),
    ))
}

/// Sets a standing alarm: its message (empty clears it) and, for the
/// dashboard, the same alarm split into a headline, what happened, the
/// likely cause and the next step (key `<key>_parts`).
pub fn raise(
    c: &rusqlite::Connection,
    project: &str,
    key: &str,
    msg: &str,
    parts: &Value,
) -> Result<()> {
    db::kv_set(c, project, key, msg)?;
    let parts = if msg.is_empty() || parts.is_null() {
        String::new()
    } else {
        parts.to_string()
    };
    db::kv_set(c, project, &format!("{key}_parts"), &parts)
}

/// A standing alarm's parts (see `raise`), if it was raised with them.
pub fn parts(repo: &Repo, kind: &str) -> Result<Option<Value>> {
    let key = match kind {
        "canary" => ALARM,
        "boot" => "boot_alarm",
        _ => return Ok(None),
    };
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, &format!("{key}_parts"))?
        .and_then(|p| serde_json::from_str::<Value>(&p).ok())
        .filter(Value::is_object))
}

/// Standing alarms the owner must see (kind, message): the canary's and
/// the start-up cost's (`boot_budget`), a config `aiq run` cannot read, and
/// an engine that refuses the account.
pub fn standing(repo: &Repo) -> Result<Vec<(&'static str, String)>> {
    let c = db::open()?;
    let mut out = Vec::new();
    for (kind, key) in [
        ("canary", ALARM),
        ("boot", "boot_alarm"),
        ("config", crate::tick::CONFIG_ALARM),
        ("gate", crate::redgate::ALARM),
    ] {
        if let Some(m) = db::kv_get(&c, &repo.project, key)?.filter(|m| !m.is_empty()) {
            out.push((kind, m));
        }
    }
    out.extend(
        crate::account::alarms(&c)?
            .into_iter()
            .map(|m| ("account", m)),
    );
    // Flaky tests no longer wait on the owner (issue #51): confirmed ones
    // show on the Gate page, and a notice older aiq raised is not read.
    Ok(out)
}
/// The brief's tokens counted at most one per two bytes: briefs heavy in
/// paths and identifiers come to about that (prose to about four), so the
/// brief is never undercounted. Job 236's 28 KB rebuild brief cost about
/// 13,000 tokens where four bytes a token said 7,000.
pub const BRIEF_BYTES_PER_TOKEN: u64 = 2;

/// A first request's start-up: its tokens less its brief's, counted at
/// most (`BRIEF_BYTES_PER_TOKEN`); and that brief count.
pub fn start_up(first_request: u64, brief_bytes: u64) -> (u64, u64) {
    let brief = brief_bytes / BRIEF_BYTES_PER_TOKEN;
    (first_request.saturating_sub(brief), brief)
}

/// Start-up tokens (before the brief) over `boot_budget` raise a Needs-you
/// item (§16, item 3); a later job under it clears the item. A long brief,
/// such as a rebuild's, never trips it on its own. Only builds that
/// started a fresh session are measured (a resume replays its history),
/// and reviews never are (their brief carries the diff).
pub fn boot_cost(repo: &Repo, cfg: &Config, job: i64, issue: &str, data: &Value) -> Result<()> {
    let Some(boot) = data["boot_tokens"].as_u64() else {
        return Ok(());
    };
    if data["resumed_session"] == true {
        return Ok(());
    }
    let budget = cfg.num("boot_budget")?;
    if budget == 0 {
        return Ok(());
    }
    let c = db::open()?;
    let bytes = data["brief"]
        .as_str()
        .and_then(|p| std::fs::metadata(p).ok())
        .map_or(0, |m| m.len());
    let (first, (boot, brief)) = (boot, start_up(boot, bytes));
    if boot > budget {
        let msg = format!(
            "job {} ({}) started a fresh session with {boot} tokens before its brief, over boot_budget {budget} \
             ({first} in all; its brief counts for at most {brief}): something the engine loads before the brief grew, \
             such as its built-in tools, skills, MCP servers, the rules file or the pack. \
             NEXT: run aiq boot-cost in your own terminal to see which command grew, \
             then trim its tools or raise boot_budget",
            job, issue
        );
        let parts = json!({
            "headline": format!("Job {} ({}) started over its start-up budget", job, issue),
            "happened": format!("It started a fresh session with {boot} tokens before its brief ({first} in all, its brief at most {brief}); boot_budget is {budget}."),
            "cause": "Something the engine loads before the brief grew: its built-in tools, skills, MCP servers, the rules file or the pack.",
            "next": "Run aiq boot-cost in your own terminal to see which command grew, then trim its tools or raise boot_budget.",
            "tokens": boot});
        crate::canary::raise(&c, &repo.project, "boot_alarm", &msg, &parts)?;
        events::append(
            repo,
            Some(issue),
            "boot",
            "over",
            json!({"job": job, "tokens": boot}),
        )?;
    } else {
        crate::canary::raise(&c, &repo.project, "boot_alarm", "", &Value::Null)?;
    }
    Ok(())
}

/// `aiq boot-cost` measured the build command's start-up at `tokens`: a
/// standing boot alarm is cleared when that is within `boot_budget`, so a
/// fix the owner measured does not wait for the next fresh build.
pub fn measured_boot(repo: &Repo, cfg: &Config, tokens: u64) -> Result<bool> {
    let c = db::open()?;
    let standing = db::kv_get(&c, &repo.project, "boot_alarm")?.is_some_and(|m| !m.is_empty());
    let budget = cfg.num("boot_budget")?;
    if !standing || (budget > 0 && tokens > budget) {
        return Ok(false);
    }
    raise(&c, &repo.project, "boot_alarm", "", &Value::Null)?;
    events::append(
        repo,
        None,
        "boot",
        "cleared",
        json!({"reason": format!("aiq boot-cost measured {tokens} start-up tokens, within boot_budget {budget}")}),
    )?;
    Ok(true)
}

/// The start-up tokens a standing boot alarm was raised for: from its
/// parts, or from an older alarm's text (`... with N tokens ...`).
pub fn alarm_tokens(msg: &str, parts: Option<&Value>) -> Option<u64> {
    if let Some(t) = parts.and_then(|p| p["tokens"].as_u64()) {
        return Some(t);
    }
    let rest = msg.split_once(" session with ")?.1;
    rest.split_whitespace().next()?.parse().ok()
}

/// A standing boot alarm is checked again against the config as it is now:
/// once `boot_budget` covers the tokens it was raised for (the owner raised
/// the budget), it is cleared, so status shows no stale Needs-you item.
pub fn recheck_boot(repo: &Repo, cfg: &Config) -> Result<()> {
    let c = db::open()?;
    let Some(msg) = db::kv_get(&c, &repo.project, "boot_alarm")?.filter(|m| !m.is_empty()) else {
        return Ok(());
    };
    let budget = cfg.num("boot_budget")?;
    let tokens = alarm_tokens(&msg, parts(repo, "boot")?.as_ref());
    if budget == 0 || tokens.is_some_and(|t| t <= budget) {
        raise(&c, &repo.project, "boot_alarm", "", &Value::Null)?;
        events::append(
            repo,
            None,
            "boot",
            "cleared",
            json!({"reason": format!("boot_budget is now {budget}: the alarm no longer holds")}),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_brief_is_not_start_up() {
        // Job 236: a 28 KB rebuild brief on an unchanged ~16k base.
        let (start, brief) = start_up(29_123, 28_000);
        assert_eq!((start, brief), (15_123, 14_000));
        assert!(start <= 22_000);
        // A fresh build with a 3 KB brief whose base grew still shows it.
        assert_eq!(start_up(25_000, 3_000).0, 23_500);
        assert_eq!(start_up(100, 1_000).0, 0);
    }

    #[test]
    fn a_boot_alarm_knows_the_tokens_it_was_raised_for() {
        // The stale alarm of 2026-12-02: raised at budget 35000, the
        // config now says 40000.
        let msg = "job 45 (OPS-100-64) started a fresh session with 38062 tokens, over boot_budget 35000 (its brief is about 2486 of them)";
        assert_eq!(alarm_tokens(msg, None), Some(38062));
        assert_eq!(
            alarm_tokens(msg, Some(&json!({"tokens": 41000}))),
            Some(41000)
        );
        assert_eq!(alarm_tokens("something else", None), None);
    }
}
