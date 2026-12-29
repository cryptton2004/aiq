//! The engine refuses the account (sign-in, billing, a usage limit): no
//! issue is charged. The worker names the cause (`data.refused_by`) and
//! holds that engine on its machine in the same write ([`record`]); every
//! engine run asks [`admit`] first, and under a hold only one test every 5
//! minutes gets in; the test's first answer lifts it. [`back`] puts the
//! refused jobs back.

pub mod back;

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// SQL that holds for a job the engine did not refuse over the account.
pub const NOT_REFUSED: &str = "json_extract(data, '$.refused_by') IS NULL";

/// `data.refused_by` of a job a hold kept from running at all.
pub const HELD: &str = "held";

/// A hold: kv, project `*`, `account_hold:<engine>:<machine>` ("" is this
/// PC): `{engine, machine, by, said, since, next, test}`. `test` is the job
/// let in to try the account; only its answer lifts the hold.
const KEY: &str = "account_hold:";

/// A hold nothing tested for this long after its test was due is dropped:
/// nothing uses that engine there. A later refusal sets it again.
const UNTESTED_MS: i64 = 24 * 3600 * 1000;

/// How often one job may start as the test while a hold stands.
fn every_ms() -> i64 {
    5 * i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000)
}

/// Why a job that ended this way counts as refused, if it does. A job the
/// owner stopped is the owner's, whatever the engine said last.
pub fn judge(
    held: bool,
    code: Option<i32>,
    why: &str,
    log: &std::path::Path,
    data: &Value,
) -> Option<&'static str> {
    if held {
        return Some(HELD);
    }
    if why.starts_with(crate::worker::OWNER_STOP) {
        return None;
    }
    let text = std::fs::read_to_string(log).unwrap_or_default();
    classify(code.map(i64::from), &text, data)
}

/// What the engine refused about the account (`signin`, `account`,
/// `billing` or `limit`) when that is why this job failed. Claude Code
/// names the category on its last message; the words that lead the engine's
/// own error are for engines and versions that do not. Words anywhere else
/// never count: an issue may be about signing in.
pub fn classify(code: Option<i64>, log: &str, data: &Value) -> Option<&'static str> {
    if crate::holds::limit_hit(code, data) {
        return Some("limit");
    }
    let result = &data["engine_result"];
    if code == Some(0) && result["is_error"] != true {
        return None;
    }
    let mut json = false;
    let mut last = Value::Null;
    for v in log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(Value::is_object)
    {
        json = true;
        if v["type"] == "assistant" && !v["parent_tool_use_id"].is_string() {
            last = v["error"].clone();
        }
    }
    match last.as_str() {
        Some("authentication_failed") => return Some("signin"),
        Some("oauth_org_not_allowed" | "account_on_hold") => return Some("account"),
        Some("billing_error") => return Some("billing"),
        Some("unknown") | None => {}
        Some(_) => return None,
    }
    // Stopped by the watchdog: it has its own reason.
    code?;
    if result["is_error"] == true {
        return by_words(result["result"].as_str().unwrap_or(""));
    }
    // An engine that failed before its first event says so in plain text.
    if json {
        return None;
    }
    log.lines().rev().take(5).find_map(by_words)
}

fn by_words(said: &str) -> Option<&'static str> {
    let said = said.trim_start().to_lowercase();
    let said = said.strip_prefix("error: ").unwrap_or(&said);
    let leads = |words: &[&str]| words.iter().any(|w| said.starts_with(w));
    if leads(&[
        "failed to authenticate",
        "not logged in",
        "login expired",
        "login reached its time limit",
        "oauth token revoked",
        "oauth token has expired",
        "api error: 401",
        "unexpected status 401",
        "exceeded retry limit, last status: 401",
        "your access token could not be refreshed",
    ]) {
        Some("signin")
    } else if leads(&["invalid api key"]) {
        Some("account")
    } else if leads(&["credit balance is too low"]) {
        Some("billing")
    } else {
        None
    }
}

fn key(engine: &str, machine: &str) -> String {
    format!("{KEY}{engine}:{machine}")
}

fn read(c: &Connection, engine: &str, machine: &str) -> Result<Option<Value>> {
    Ok(db::kv_get(c, "*", &key(engine, machine))?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .filter(Value::is_object))
}

fn save(c: &Connection, h: &Value) -> Result<()> {
    let s = |k: &str| h[k].as_str().unwrap_or("");
    db::kv_set(c, "*", &key(s("engine"), s("machine")), &h.to_string())
}

/// Every hold that stands.
fn all(c: &Connection) -> Result<Vec<Value>> {
    let mut st = c
        .prepare(
            "SELECT value FROM kv WHERE project = '*'
             AND substr(key, 1, length(?1)) = ?1 ORDER BY key",
        )
        .db()?;
    let rows = st
        .query_map(params![KEY], |r| r.get::<_, String>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows
        .iter()
        .filter_map(|v| serde_json::from_str::<Value>(v).ok())
        .filter(Value::is_object)
        .collect())
}

/// Job `job`'s engine, and the agent it runs on ("" here).
fn place(c: &Connection, job: i64) -> Result<(String, String)> {
    c.query_row(
        "SELECT COALESCE(json_extract(data, '$.engine'), ''),
         COALESCE(json_extract(data, '$.machine'), '') FROM jobs WHERE id = ?1",
        params![job],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .db()
}

/// The engine refused job `job` (`by`, in its words `said`): that engine is
/// held on that machine from now. Call it inside the write that ends the
/// job, so neither is ever kept without the other. A limit whose reset is
/// known has its own hold ([`crate::holds::usage_hold`]).
pub fn record(c: &Connection, job: i64, by: Option<&str>, said: &str) -> Result<()> {
    let Some(by) = by.filter(|b| *b != HELD) else {
        return Ok(());
    };
    if by == "limit" && crate::holds::usage_hold()?.is_some() {
        return Ok(());
    }
    let (engine, machine) = place(c, job)?;
    let now = now_i64();
    let since = read(c, &engine, &machine)?
        .and_then(|h| h["since"].as_i64())
        .unwrap_or(now);
    save(
        c,
        &json!({"engine": engine, "machine": machine, "by": by,
            "said": crate::output::line(said, 200), "since": since,
            "next": now + every_ms(), "test": null}),
    )
}

/// Whether the hold's next test is still ahead. A `next` further away than
/// one wait comes from a clock that was set back: due.
fn held(h: &Value, now: i64) -> bool {
    let next = h["next"].as_i64().unwrap_or(0);
    now < next && next - now <= every_ms()
}

/// Whether job `job` may run its engine now: `None`, or why not. Under a
/// hold that is due it becomes the test, in one write, so of any number of
/// jobs and projects asking at once exactly one gets in.
pub fn admit(job: i64) -> Result<Option<String>> {
    let c = db::open()?;
    let (engine, machine) = place(&c, job)?;
    if machine.is_empty()
        && let Some(why) = crate::holds::usage_hold_of(&engine)?
    {
        return Ok(Some(why));
    }
    let_in(&c, job, &engine, &machine)
}

fn let_in(c: &Connection, job: i64, engine: &str, machine: &str) -> Result<Option<String>> {
    db::write(c, |c| {
        let Some(mut h) = read(c, engine, machine)? else {
            return Ok(None);
        };
        if h["test"] == job {
            return Ok(None);
        }
        if held(&h, now_i64()) {
            return Ok(Some(text(&h)));
        }
        h["test"] = json!(job);
        h["next"] = json!(now_i64() + every_ms());
        save(c, &h)?;
        Ok(None)
    })
}

/// What the hold says, as status, the idle row and Needs you show it.
fn text(h: &Value) -> String {
    let engine = h["engine"].as_str().unwrap_or("the engine");
    let machine = h["machine"].as_str().unwrap_or("");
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
        Some("account") => (
            "refuses the account it is signed in with",
            "do what it said, or sign in with an account it accepts".to_string(),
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

fn on(machine: &str) -> Result<Vec<Value>> {
    let c = db::open()?;
    Ok(all(&c)?
        .into_iter()
        .filter(|h| h["machine"] == machine)
        .collect())
}

/// Why no engine job may start on this PC, in any project, whichever engine
/// is refused. `None` too when a test is due ([`test_due`]).
pub fn hold() -> Result<Option<String>> {
    hold_on("")
}

/// The same for the agent `machine` ("" is this PC).
pub fn hold_on(machine: &str) -> Result<Option<String>> {
    let now = now_i64();
    Ok(on(machine)?.iter().find(|h| held(h, now)).map(text))
}

/// Whether a hold stands on `machine` and one job may start to test it.
pub fn test_due(machine: &str) -> Result<bool> {
    let holds = on(machine)?;
    Ok(!holds.is_empty() && !holds.iter().any(|h| held(h, now_i64())))
}

/// `aiq resume`: the next job tests every hold at once.
pub fn test_now() -> Result<()> {
    let c = db::open()?;
    db::write(&c, |c| {
        for mut h in all(c)? {
            h["next"] = json!(now_i64());
            save(c, &h)?;
        }
        Ok(())
    })
}

/// The holds only the owner can end, as Needs-you items; a limit ends by
/// itself.
pub fn alarms(c: &Connection) -> Result<Vec<String>> {
    Ok(all(c)?
        .iter()
        .filter(|h| h["by"] != "limit")
        .map(text)
        .collect())
}

/// Lifts each hold whose test the engine answered: a real model reply, or
/// a job that ended well. Only the hold read here is lifted, never a newer
/// one written meanwhile.
fn settle(repo: &Repo) -> Result<()> {
    let c = db::open()?;
    for h in all(&c)? {
        let gone = |c: &Connection| -> Result<bool> {
            let s = |k: &str| h[k].as_str().unwrap_or("");
            let n = c
                .execute(
                    "DELETE FROM kv WHERE project = '*' AND key = ?1 AND value = ?2",
                    params![key(s("engine"), s("machine")), h.to_string()],
                )
                .db()?;
            Ok(n > 0)
        };
        let Some(job) = h["test"].as_i64().filter(|j| answered(&c, *j)) else {
            if now_i64() - h["next"].as_i64().unwrap_or(0) > UNTESTED_MS {
                gone(&c)?;
            }
            continue;
        };
        if gone(&c)? {
            events::append(
                repo,
                None,
                "account",
                "answered",
                json!({"job": job, "engine": h["engine"], "machine": h["machine"],
                    "by": h["by"], "since": h["since"]}),
            )?;
        }
    }
    Ok(())
}

fn answered(c: &Connection, job: i64) -> bool {
    c.query_row(
        &format!(
            "SELECT COALESCE(json_extract(data, '$.log'), ''), COALESCE(code, 1) FROM jobs
             WHERE id = ?1 AND {NOT_REFUSED}"
        ),
        params![job],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
    )
    .is_ok_and(|(log, code)| {
        code == 0 || crate::faults::first_turn(&std::fs::read_to_string(log).unwrap_or_default())
    })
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
        assert_eq!(by("account_on_hold"), Some("account"));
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
    fn a_refusal_without_a_result_or_with_exit_0_still_counts() {
        let log = message("authentication_failed");
        assert_eq!(classify(Some(1), &log, &json!({})), Some("signin"));
        assert_eq!(classify(None, &log, &json!({})), Some("signin"));
        assert_eq!(classify(Some(0), &log, &failed("x")), Some("signin"));
        // Codex: plain text before its first event, and a lost refresh token.
        let plain = "Reading prompt from stdin...\nNot logged in\n";
        assert_eq!(classify(Some(1), plain, &json!({})), Some("signin"));
        let lost = failed(
            "Your access token could not be refreshed because your refresh token was revoked.",
        );
        assert_eq!(classify(Some(1), "", &lost), Some("signin"));
        // Answered after that message: another failure.
        let later = format!(
            "{log}\n{}",
            json!({"type": "assistant", "message": {"model": "sonnet"}})
        );
        assert_eq!(classify(Some(1), &later, &failed("the build broke")), None);
        let odd = failed("You've hit your first failing assertion");
        assert_eq!(classify(Some(1), "", &odd), None);
    }

    #[test]
    fn of_many_jobs_asking_at_once_one_is_the_test() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("unit-tmp");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("admit-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let open = move || {
            let c = Connection::open(&file).unwrap();
            c.busy_timeout(std::time::Duration::from_secs(20)).unwrap();
            c
        };
        let c = open();
        c.execute_batch(
            "CREATE TABLE kv(project TEXT, key TEXT, value TEXT, PRIMARY KEY(project, key));",
        )
        .unwrap();
        let hold = |engine: &str| {
            json!({"engine": engine, "machine": "", "by": "signin", "said": "x",
                "since": 1, "next": 1, "test": null})
        };
        save(&c, &hold("claude")).unwrap();
        let asks: Vec<_> = (1..=8)
            .map(|job| {
                let open = open.clone();
                std::thread::spawn(move || let_in(&open(), job, "claude", "").unwrap())
            })
            .collect();
        let refused: Vec<Option<String>> = asks.into_iter().map(|t| t.join().unwrap()).collect();
        let test = refused.iter().position(Option::is_none).unwrap() as i64 + 1;
        assert_eq!(refused.iter().filter(|r| r.is_none()).count(), 1);
        // The test may ask again; an engine that is not held always may.
        assert_eq!(let_in(&c, test, "claude", "").unwrap(), None);
        assert_eq!(let_in(&c, 99, "codex", "").unwrap(), None);
        assert_eq!(let_in(&c, 99, "claude", "attic").unwrap(), None);
        // Another engine's hold is its own record.
        save(&c, &hold("codex")).unwrap();
        assert_eq!(all(&c).unwrap().len(), 2);
        assert_eq!(read(&c, "claude", "").unwrap().unwrap()["test"], test);
    }

    #[test]
    fn a_wait_longer_than_one_test_comes_from_a_changed_clock() {
        let now = 1_000_000_000;
        assert!(held(&json!({"next": now + every_ms()}), now));
        assert!(!held(&json!({"next": now}), now));
        assert!(!held(&json!({"next": now + every_ms() + 1}), now));
    }

    #[test]
    fn the_hold_says_what_to_do_and_a_limit_asks_nothing() {
        let mut h = json!({"by": "signin", "said": "x", "engine": "claude", "machine": ""});
        assert!(text(&h).contains("NEXT: run `claude auth login`"));
        h["machine"] = json!("attic");
        assert!(text(&h).contains("on the agent attic"));
        let h = json!({"by": "limit", "said": "x", "engine": "claude"});
        assert!(!text(&h).contains("auth login"));
    }
}
