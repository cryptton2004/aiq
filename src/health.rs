//! The health of the commands a project gives aiq (`test_keys`, `pregate`).
//! One that fails the same way on several issues, or keeps running out of
//! time, is the command's problem: aiq pauses it, says so on Waits on me,
//! and tries it again later. A success by an unrelated issue ends the pause
//! but not the alarm; one by an issue it had failed on ends both.

use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::events::now_i64;
use crate::holds::clock;
use crate::waits_text::fact;
use serde_json::{Value, json};

/// The commands watched, by their config key.
const WATCHED: &[&str] = &["test_keys", "pregate"];
/// Issues one same error must have hit.
const ISSUES: usize = 3;
/// Runs out of time among the last `RECENT` runs.
const SLOW: usize = 3;
const RECENT: usize = 5;
/// The first pause and the longest one; each failed try doubles it.
const PAUSE_MINUTES: i64 = 15;
const PAUSE_MOST: i64 = 60;
/// An alarm nothing failed under for this long is over.
const FORGET_MINUTES: i64 = 24 * 60;

/// How one run of a command ended.
pub enum Ran<'a> {
    Ok,
    /// Its last error line, or what aiq saw.
    Failed(&'a str),
    TimedOut,
}

fn key(name: &str) -> String {
    format!("command_health:{name}")
}

fn minute() -> i64 {
    i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000)
}

/// The record of `name`, when it is of this command line and not too old.
fn record(c: &rusqlite::Connection, project: &str, name: &str, line: &str) -> Result<Value> {
    Ok(db::kv_get(c, project, &key(name))?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .filter(|v| {
            v["line"] == line
                && now_i64() - v["last"].as_i64().unwrap_or(0) < FORGET_MINUTES * minute()
        })
        .unwrap_or_else(|| json!({"line": line})))
}

/// The record after one more run, at `now`, with a minute of `minute` ms.
fn next(mut r: Value, issue: &str, ran: &Ran, now: i64, minute: i64) -> Value {
    let runs = r["runs"].as_array().cloned().unwrap_or_default();
    let error = match ran {
        Ran::Ok => String::new(),
        Ran::Failed(e) => (*e).to_string(),
        Ran::TimedOut => "it ran out of time".to_string(),
    };
    let sign = crate::redgate::signature(std::slice::from_ref(&error));
    let slow = matches!(ran, Ran::TimedOut);
    if matches!(ran, Ran::Ok) {
        let had = runs
            .iter()
            .any(|x| x["issue"] == issue && x["sign"] != "" && x["slow"] != true);
        if had {
            return json!({"line": r["line"], "last": now});
        }
        r["until"] = json!(0);
        r["pauses"] = json!(0);
        // An alarm lives from its last failure on.
        if r["alarm"] != true {
            r["last"] = json!(now);
        }
    }
    // One entry per issue and way of failing, newest last; a run that ended
    // well or ran out of time always counts on its own.
    let each = slow || matches!(ran, Ran::Ok);
    let mut runs: Vec<Value> = runs
        .into_iter()
        .filter(|x| each || x["slow"] == true || x["issue"] != issue || x["sign"] != sign.as_str())
        .collect();
    runs.push(json!({"issue": issue, "sign": sign, "slow": slow}));
    let extra = runs.len().saturating_sub(RECENT * 4);
    runs.drain(..extra);
    let same = runs
        .iter()
        .filter(|x| x["sign"] == sign.as_str() && x["slow"] != true)
        .count();
    let recent = runs.iter().rev().take(RECENT);
    let late: Vec<&Value> = recent
        .filter(|x| x["slow"] == true)
        .map(|x| &x["issue"])
        .collect();
    // One issue's own hanging test is that issue's.
    let several = late.iter().any(|i| *i != late[0]);
    let late = late.len();
    r["runs"] = json!(runs);
    if matches!(ran, Ran::Ok) {
        // Runs in time again: what was only slow is over.
        if r["slow"] == true && late < SLOW {
            return json!({"line": r["line"], "runs": r["runs"], "last": now});
        }
        return r;
    }
    r["last"] = json!(now);
    r["count"] = json!(r["count"].as_i64().unwrap_or(0) + 1);
    if r["first"].is_null() {
        r["first"] = json!(now);
    }
    if (slow && late >= SLOW && several) || (!slow && same >= ISSUES) {
        let n = r["pauses"].as_i64().unwrap_or(0);
        let wait = (PAUSE_MINUTES << n.clamp(0, 4)).min(PAUSE_MOST);
        r["until"] = json!(now + wait * minute);
        r["pauses"] = json!(n + 1);
        r["slow"] = json!(slow);
        r["error"] = json!(error);
        r["alarm"] = json!(true);
    }
    r
}

/// Records how `name` ended for `issue`.
pub fn note(project: &str, name: &str, line: &str, issue: &str, ran: &Ran) -> Result<()> {
    let c = db::open()?;
    db::write(&c, |c| {
        let r = next(
            record(c, project, name, line)?,
            issue,
            ran,
            now_i64(),
            minute(),
        );
        db::kv_set(c, project, &key(name), &r.to_string())
    })
}

/// Why `name` is not run now, if aiq paused it.
pub fn paused(project: &str, name: &str, line: &str) -> Result<Option<String>> {
    let r = record(&*db::open()?, project, name, line)?;
    let until = r["until"].as_i64().unwrap_or(0);
    Ok((until > now_i64()).then(|| {
        format!(
            "`{name}` keeps failing ({}), so aiq tries it again at {}",
            r["error"].as_str().unwrap_or(""),
            clock(until)
        )
    }))
}

/// The commands that keep failing now: name, error, failures and since when.
pub fn standing(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut out = Vec::new();
    for name in WATCHED {
        let Some(line) = cfg.values.get(*name) else {
            continue;
        };
        let r = record(&c, &repo.project, name, line)?;
        if r["alarm"] == true {
            let first = r["first"].as_i64().unwrap_or(0);
            let since = format!("{} {}", crate::views_gate::date(first), clock(first));
            let error = r["error"].as_str().unwrap_or("");
            let n = &r["count"];
            let text = format!(
                "The project's `{name}` command keeps failing: {error} ({n} times since {since})"
            );
            out.push(
                json!({"command": name, "error": error, "count": n, "since": since,
                "paused_until": r["until"].as_i64().filter(|u| *u > now_i64()).map(clock),
                "reason": text}),
            );
        }
    }
    Ok(out)
}

/// The Waits on me items for them.
pub fn items(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    Ok(standing(repo, cfg)?
        .iter()
        .map(|s| {
            let ask = s["reason"].as_str().unwrap_or("");
            let name = s["command"].as_str().unwrap_or("");
            json!({"kind": "Broken command", "tone": "bad", "id": "", "title": name,
                "since": s["since"], "ask": ask,
                "headline": format!("The project's `{name}` command keeps failing"),
                "facts": [fact("What happened", ask), fact("Next step",
                    "Fix the command in the project, or remove its setting.")],
                "change": "Work goes on without it and the gate decides; aiq tries it again by itself, and the item clears once it works.",
                "why": "The command fails for several issues, so the changes are not the cause.",
                "options": [{"label": "Open the settings", "link": "#settings"}],
                "cmd": "aiq status"})
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: i64 = 60_000;

    fn run(steps: &[(&str, Ran)]) -> Value {
        steps
            .iter()
            .zip(0i64..)
            .fold(json!({"line": "x"}), |r, ((i, ran), t)| {
                next(r, i, ran, t * M, M)
            })
    }

    #[test]
    fn the_same_error_on_three_issues_pauses_and_one_issue_alone_does_not() {
        use Ran::Failed as F;
        let one = run(&[("A", F("no sdk")), ("A", F("no sdk")), ("A", F("no sdk"))]);
        assert!(one["alarm"].is_null(), "{one}");
        let mixed = run(&[("A", F("no sdk")), ("B", F("disk")), ("C", F("net"))]);
        assert!(mixed["alarm"].is_null(), "{mixed}");
        let r = run(&[("A", F("no sdk")), ("B", F("no sdk")), ("C", F("no sdk"))]);
        assert_eq!(r["until"], 2 * M + 15 * M);
        // The try after the pause fails too: twice as long, at most an hour.
        let r = next(r, "D", &F("no sdk"), 20 * M, M);
        assert_eq!(r["until"], 50 * M);
        let r = next(r, "D", &F("no sdk"), 60 * M, M);
        let r = next(r, "D", &F("no sdk"), 130 * M, M);
        assert_eq!(r["until"], 190 * M);
        // An unrelated issue passes: tried again at once, still said.
        let r = next(r, "E", &Ran::Ok, 200 * M, M);
        assert_eq!((&r["until"], &r["alarm"]), (&json!(0), &json!(true)));
        // One it had failed on passes: over.
        let r = next(r, "B", &Ran::Ok, 201 * M, M);
        assert!(r["alarm"].is_null(), "{r}");
    }

    #[test]
    fn three_of_the_last_five_out_of_time_pause_until_it_is_fast_again() {
        use Ran::{Ok, TimedOut as T};
        let r = run(&[("A", T), ("B", Ok), ("A", T)]);
        assert!(r["alarm"].is_null(), "{r}");
        // One issue that hangs is no reason to stop checking the others.
        let one = run(&[("A", T), ("A", T), ("A", T), ("A", T)]);
        assert!(one["alarm"].is_null(), "{one}");
        // Runs in time push old late ones out, also of one issue.
        let old = run(&[
            ("A", T),
            ("B", T),
            ("C", Ok),
            ("C", Ok),
            ("C", Ok),
            ("C", Ok),
            ("A", T),
        ]);
        assert!(old["alarm"].is_null(), "{old}");
        let r = next(r, "C", &T, 3 * M, M);
        assert_eq!(r["until"], 18 * M);
        let r = next(r, "D", &Ok, 20 * M, M);
        assert_eq!(r["until"], 0);
        let r = next(next(r, "E", &Ok, 21 * M, M), "F", &Ok, 22 * M, M);
        assert!(r["alarm"].is_null(), "{r}");
    }
}
