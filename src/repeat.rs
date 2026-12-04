//! A red gate that repeats. Each charged red keeps its full list of failing
//! tests and the commit it gated with its refusal, so the next red is "the
//! same failure" when it fails one of those tests again
//! ([`crate::proof::same_red`]), not only when its first error line reads
//! the same: one issue went red on the same test seven times (2026-12-04)
//! with a different count and first line each time. When the repeat sends
//! the issue to the owner, the reason says which tests failed again, on
//! which commits, and what main did meanwhile, labelled as context.

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::git;
use crate::proof;
use rusqlite::params;
use serde_json::Value;
use std::collections::HashMap;

/// What makes two red gates "the same failure": the text after
/// `gate red at ` (the failing step, its first error and any failing
/// tests) up to `; main is unchanged`, with digits taken out (line counts
/// and positions move). `None` for a red that named no step.
pub fn red_signature(body: &str) -> Option<String> {
    let rest = body.split_once("gate red at ")?.1;
    let rest = rest.split("; main is unchanged").next().unwrap_or(rest);
    let s: String = rest.chars().filter(|c| !c.is_ascii_digit()).collect();
    Some(s.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The tests a red gate's text names (`2 failed: A, B (exit 1)`), for
/// refusals older than the full list aiq keeps with each refusal. At most
/// five names were written, so this is a lower bound.
pub fn red_tests(msg: &str) -> Vec<String> {
    let head = msg.split("; main is unchanged").next().unwrap_or(msg);
    let Some(i) = head.rfind(" failed: ") else {
        return Vec::new();
    };
    let count = head[..i].rsplit([' ', ';', ':']).next().unwrap_or("");
    if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return Vec::new();
    }
    let names = &head[i + " failed: ".len()..];
    // The list ends at ` (exit 1)` or ` (stopped after N minutes)`.
    let end = ["(exit ", "(stopped after "]
        .iter()
        .filter_map(|e| names.rfind(e))
        .max()
        .unwrap_or(names.len());
    let names = names[..end].trim_end();
    let names =
        names.rsplit_once(" and ").map_or(
            names,
            |(n, more)| {
                if more.ends_with(" more") { n } else { names }
            },
        );
    names
        .split(", ")
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect()
}

/// Are two red gates "the same failure"? When either named failing tests,
/// only when they share one: the builder fixed nothing those tests check.
/// When neither did, when the failing step and its first error match
/// ([`red_signature`]).
pub fn same_red(a: &str, a_tests: &[String], b: &str, b_tests: &[String]) -> bool {
    if !a_tests.is_empty() || !b_tests.is_empty() {
        return a_tests.iter().any(|t| b_tests.contains(t));
    }
    red_signature(a) == red_signature(b)
}

/// A refusal note's own text: `finish refused [<cause>]: <msg>` without
/// the prefix and any ` wake: owner` at its end.
pub fn refusal_msg(body: &str) -> &str {
    let rest = body
        .strip_prefix("finish refused [")
        .and_then(|r| r.split_once("]: "))
        .map_or(body, |(_, m)| m);
    rest.strip_suffix(" wake: owner").unwrap_or(rest)
}

/// A charged red gate of one issue: its failing tests and the commit gated.
pub struct Red<'a> {
    pub failed: &'a [String],
    pub tip: &'a str,
    pub main: &'a str,
}

/// The issue's earlier gate-red refusals, by their text: the full list of
/// failing tests and the commit each gated.
pub fn earlier(repo: &Repo, issue: &str) -> Result<HashMap<String, (Vec<String>, String)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT data FROM events WHERE project = ?1 AND issue = ?2 AND kind = 'integrate'
             AND to_state = 'refused' AND json_extract(data, '$.cause') = 'gate-red'
             AND json_extract(data, '$.failed') IS NOT NULL ORDER BY seq",
        )
        .db()?;
    let rows = st
        .query_map(params![repo.project, issue], |r| r.get::<_, String>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut out = HashMap::new();
    for row in rows {
        let d: Value = serde_json::from_str(&row).unwrap_or(Value::Null);
        let Some(reason) = d["reason"].as_str() else {
            continue;
        };
        let failed = d["failed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str().map(str::to_string))
            .collect();
        let tip = d["tip"].as_str().unwrap_or("").to_string();
        out.insert(reason.to_string(), (failed, tip));
    }
    Ok(out)
}

/// What the owner reads when the same red sends an issue to them: the
/// tests that failed again, the commits that were gated, and main's
/// commits since the branch left it (context, not a diagnosis).
pub fn block_text(
    repo: &Repo,
    notes: &[Value],
    msg: &str,
    red: &Red,
    known: &HashMap<String, (Vec<String>, String)>,
) -> Result<String> {
    let tests_of = |m: &str| {
        known
            .get(m)
            .map_or_else(|| red_tests(m), |(f, _)| f.clone())
    };
    let mut again: Vec<String> = Vec::new();
    let mut tips: Vec<String> = Vec::new();
    for (cause, body) in proof::counted(notes) {
        let m = refusal_msg(body);
        if cause != "gate-red" || !same_red(msg, red.failed, m, &tests_of(m)) {
            continue;
        }
        for t in tests_of(m) {
            if red.failed.contains(&t) && !again.contains(&t) {
                again.push(t);
            }
        }
        if let Some((_, tip)) = known.get(m)
            && !tip.is_empty()
            && !tips.contains(tip)
        {
            tips.push(tip.clone());
        }
    }
    if !tips.iter().any(|t| t == red.tip) {
        tips.push(red.tip.to_string());
    }
    let short = |s: &String| s.chars().take(10).collect::<String>();
    let mut out = String::from("; the same failure again");
    if !again.is_empty() {
        let more = again.len().saturating_sub(8);
        let mut names = again.into_iter().take(8).collect::<Vec<_>>().join(", ");
        if more > 0 {
            names.push_str(&format!(" and {more} more"));
        }
        out.push_str(&format!(": {names} failed again"));
    }
    out.push_str(&format!(
        "; commits gated: {}",
        tips.iter().map(short).collect::<Vec<_>>().join(", ")
    ));
    let log = main_since(repo, red.tip, red.main)?;
    if !log.is_empty() {
        out.push_str(&format!("; context, main since the branch base: {log}"));
    }
    Ok(out)
}

/// Main's commits since the branch's base, newest first, at most five, as
/// `<sha> <subject>` joined by ` | `. Empty when git cannot say.
fn main_since(repo: &Repo, tip: &str, main: &str) -> Result<String> {
    let base = git::run(&repo.root, &["merge-base", tip, main])?;
    if !base.ok {
        return Ok(String::new());
    }
    let range = format!("{}..{main}", base.out());
    let log = git::run(
        &repo.root,
        &["log", "--no-merges", "-n", "6", "--format=%h %s", &range],
    )?;
    if !log.ok {
        return Ok(String::new());
    }
    let text = log.out();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut out = lines
        .iter()
        .take(5)
        .copied()
        .collect::<Vec<_>>()
        .join(" | ");
    if lines.len() > 5 {
        out.push_str(" | ...");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_repeat_red_is_one_that_fails_a_test_that_failed_before() {
        let n = |b: &str| json!({"kind": "note", "body": b});
        // FW-102-01 (2026-12-04): the same test red seven times, each with
        // a different count and first line; the step text alone never
        // matched, so the owner never heard.
        let first = "gate red at Tests: Assert.Equal() Failure; 3 failed: Game.Fog.Reveals, Game.Ui.Opens, Game.Map.Loads (exit 1); main is unchanged; the gate's log is a";
        let again = "gate red at Tests: Expected 2 but was 3; 1 failed: Game.Fog.Reveals (exit 1); main is unchanged; the gate's log is b";
        let other = "gate red at Tests: Expected 2 but was 3; 1 failed: Game.Ui.Closes (exit 1); main is unchanged; the gate's log is c";
        assert_eq!(
            red_tests(first),
            ["Game.Fog.Reveals", "Game.Ui.Opens", "Game.Map.Loads"]
        );
        assert_eq!(
            red_tests("gate red: 7 failed: A, B, C, D, E and 2 more (exit 1)"),
            ["A", "B", "C", "D", "E"]
        );
        assert!(red_tests("gate red at Build: error: 2 failed: (exit 1)").is_empty());
        let notes = [n(&format!("finish refused [gate-red]: {first}"))];
        assert_eq!(
            crate::proof::rework_state(&notes, "gate-red", again, &red_tests, 2, 3),
            ("blocked", true)
        );
        assert_eq!(
            crate::proof::rework_state(&notes, "gate-red", other, &red_tests, 2, 3),
            ("ready", false)
        );
        // A step with no tests against one with tests: two failures.
        let size = "gate red at Size gate: SIZE GATE: grew (exit 1); main is unchanged";
        assert_eq!(
            crate::proof::rework_state(&notes, "gate-red", size, &red_tests, 2, 3),
            ("ready", false)
        );
        // The full list kept with a refusal wins over the five names its
        // text could hold.
        let full = |m: &str| {
            if m.ends_with("log is a") {
                vec!["X".to_string(), "Game.Ui.Closes".to_string()]
            } else {
                red_tests(m)
            }
        };
        assert_eq!(
            crate::proof::rework_state(&notes, "gate-red", other, &full, 2, 3),
            ("blocked", true)
        );
        assert_eq!(
            refusal_msg("finish refused [gate-red]: gate red (exit 1) wake: owner"),
            "gate red (exit 1)"
        );
    }
}
