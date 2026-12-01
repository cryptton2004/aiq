//! The start-up cost alarm (design §16, item 3): a fresh build session
//! that starts with more tokens than `boot_budget` raises a standing alarm;
//! a later fresh build under it clears it. The alarm is judged again on
//! every tick against the budget as the config says now, so raising
//! `boot_budget` (or setting it to 0) clears an alarm the new budget
//! would not have raised.

use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::events;
use serde_json::{Value, json};

/// The start-up tokens of the job that raised the alarm (kv).
const TOKENS: &str = "boot_alarm_tokens";

/// Start-up tokens over `boot_budget` raise a Needs-you item (§16, item 3);
/// a later job under it clears the item. Only builds that started a fresh
/// session are measured (a resume replays its history), and reviews never
/// are (their brief carries the diff).
pub fn cost(repo: &Repo, cfg: &Config, job: i64, issue: &str, data: &Value) -> Result<()> {
    let Some(boot) = data["boot_tokens"].as_u64() else {
        return Ok(());
    };
    if data["resumed_session"] == true {
        return Ok(());
    }
    let budget = cfg.number("boot_budget", 0)?;
    if budget == 0 {
        return Ok(());
    }
    let c = db::open()?;
    if boot > budget {
        // About four characters a token: enough to tell a long brief apart.
        let brief = data["brief"]
            .as_str()
            .and_then(|p| std::fs::metadata(p).ok())
            .map_or(0, |m| m.len() / 4);
        let msg = format!(
            "job {} ({}) started a fresh session with {boot} tokens, over boot_budget {budget} \
             (its brief is about {brief} of them): something the engine loads before the brief grew, \
             such as its built-in tools, skills, MCP servers, the rules file or the pack. \
             NEXT: run aiq boot-cost in your own terminal to see which command grew, \
             then trim its tools or raise boot_budget",
            job, issue
        );
        let parts = json!({
            "headline": format!("Job {} ({}) started over its start-up budget", job, issue),
            "happened": format!("It started a fresh session with {boot} tokens; boot_budget is {budget}. Its brief is about {brief} of them."),
            "cause": "Something the engine loads before the brief grew: its built-in tools, skills, MCP servers, the rules file or the pack.",
            "next": "Run aiq boot-cost in your own terminal to see which command grew, then trim its tools or raise boot_budget."});
        crate::canary::raise(&c, &repo.project, "boot_alarm", &msg, &parts)?;
        db::kv_set(&c, &repo.project, TOKENS, &boot.to_string())?;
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

/// Clears the alarm when the budget as configured now no longer flags the
/// tokens that raised it. An alarm raised before aiq kept its tokens is
/// read from its message.
pub fn rejudge(repo: &Repo, cfg: &Config) -> Result<Option<Value>> {
    let c = db::open()?;
    let Some(msg) = db::kv_get(&c, &repo.project, "boot_alarm")?.filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    let tokens = db::kv_get(&c, &repo.project, TOKENS)?
        .and_then(|t| t.parse::<u64>().ok())
        .or_else(|| tokens_in(&msg));
    let budget = cfg.number("boot_budget", 0)?;
    let still = tokens.is_some_and(|t| budget > 0 && t > budget);
    if still || tokens.is_none() {
        return Ok(None);
    }
    crate::canary::raise(&c, &repo.project, "boot_alarm", "", &Value::Null)?;
    db::kv_set(&c, &repo.project, TOKENS, "")?;
    let reason = format!(
        "the start-up alarm ({} tokens) is under boot_budget {budget} now",
        tokens.unwrap_or(0)
    );
    events::append(repo, None, "boot", "cleared", json!({"reason": reason}))?;
    Ok(Some(json!({"state": "cleared", "reason": reason})))
}

/// `... started a fresh session with 38062 tokens ...`
fn tokens_in(msg: &str) -> Option<u64> {
    let (_, rest) = msg.split_once(" session with ")?;
    rest.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_tokens_from_an_old_alarm() {
        assert_eq!(
            super::tokens_in(
                "job 45 (FW-1) started a fresh session with 38062 tokens, over boot_budget 35000"
            ),
            Some(38062)
        );
        assert_eq!(super::tokens_in("something else"), None);
    }
}
