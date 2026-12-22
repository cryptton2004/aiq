//! One bug per flaky test that keeps turning gates red. The retry rules
//! keep such reds from the changes, but nothing fixed the test, and every
//! red still cost a gate. Counted from the real gate runs of the last
//! [`DAYS`]; the bug is built like any other, so nobody is asked.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use rusqlite::params;
use serde_json::{Map, Value, json};

/// A bug the owner dropped stays the answer: `finished` is false for it, so
/// its test gets no second one.
///
/// kv key: `{test: {"bug", "at"}}`, the last bug raised for each test.
const KEY: &str = "flaky_bugs";
const DAYS: i64 = 7;
const OPEN: &str = "idea,planned,ready,blocked,decision,in_review";

/// After a red gate that failed `failed` and was not main's: each of them
/// that is known flaky (failed, then passed on one tree) and has failed
/// `flaky_bug_reds` gates of separate changes gets its open bug raised to
/// P1, or a new one. An error is logged and ends only its own test.
pub fn after_red(ait: &Ait, repo: &Repo, cfg: &Config, failed: &[String]) -> Result<()> {
    let most = cfg.num("flaky_bug_reds")? as usize;
    if most == 0 || failed.is_empty() {
        return Ok(());
    }
    let known = crate::measures::flaky_tests(&repo.project)?;
    for test in failed.iter().filter(|t| known.contains(t)) {
        crate::isolate::step(repo, "flaky-bug", || {
            one(ait, repo, cfg, test, most).map(|()| Vec::new())
        })?;
    }
    Ok(())
}

fn one(ait: &Ait, repo: &Repo, cfg: &Config, test: &str, most: usize) -> Result<()> {
    let c = db::open()?;
    let mut kept: Map<String, Value> = db::kv_get(&c, &repo.project, KEY)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    let mut from = now_i64() - DAYS * 86_400_000;
    if let Some(last) = kept.get(test) {
        let issue = ait.show(last["bug"].as_str().unwrap_or(""))?["issue"].clone();
        if !crate::ait::finished(&issue) {
            return Ok(());
        }
        // Only reds after its bug closed say it is still flaky.
        let closed = ["done_at", "updated_at"]
            .iter()
            .find_map(|k| crate::stalls::iso_ms(issue[*k].as_str()?));
        from = from.max(closed.unwrap_or(0));
    }
    let n = separate(&reds(repo, test, from)?);
    if n < most {
        return Ok(());
    }
    let (bug, to) = match named(ait, test)? {
        // Someone has it: looked at again after a later red.
        Some(i) if !i["claim"].is_null() => return Ok(()),
        Some(i) => {
            let id = i["id"].as_str().unwrap_or("").to_string();
            if matches!(i["priority"].as_str(), Some("P0" | "P1")) {
                (id, None)
            } else {
                ait.call(&["edit", &id, "--priority", "P1"])?;
                (id, Some("raised"))
            }
        }
        None => (file(ait, cfg, test, n)?, Some("filed")),
    };
    kept.insert(test.to_string(), json!({"bug": bug, "at": now_i64()}));
    db::kv_set(&c, &repo.project, KEY, &Value::Object(kept).to_string())?;
    let Some(to) = to else { return Ok(()) };
    if to == "filed" {
        ait.note(&bug, "origin: aiq flaky-test")?;
    }
    events::append(
        repo,
        Some(&bug),
        "flaky-bug",
        to,
        json!({"test": test, "reds": n, "days": DAYS}),
    )
}

/// How many of `runs` (each its issues) share no issue with one counted
/// before, the smallest first (a batch must not hide its members' own
/// reds): a change gated again is one change, and a gate of main none.
fn separate(runs: &[Vec<String>]) -> usize {
    let mut seen: Vec<&String> = Vec::new();
    let mut n = 0;
    let mut runs: Vec<&Vec<String>> = runs.iter().collect();
    runs.sort_by_key(|r| r.len());
    for run in runs {
        if !run.is_empty() && !run.iter().any(|i| seen.contains(&i)) {
            n += 1;
            seen.extend(run);
        }
    }
    n
}

/// The real gates since `from` that failed `test` and did not blame the
/// change or the machine for it: a red, or a rerun that passed it.
fn reds(repo: &Repo, test: &str, from: i64) -> Result<Vec<Vec<String>>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT json_extract(data, '$.members') FROM events WHERE project = ?1
             AND kind = 'gate' AND to_state IN ('red', 'green') AND at_ms > ?2
             AND ((to_state = 'red'
                   AND json_extract(data, '$.class') IN ('flake', 'broken', 'suspect')
                   AND EXISTS (SELECT 1 FROM json_each(events.data, '$.failed') WHERE value = ?3))
                  OR EXISTS (SELECT 1 FROM json_each(events.data, '$.rerun.cleared')
                             WHERE value = ?3))",
        )
        .db()?;
    let rows: Vec<Option<String>> = st
        .query_map(params![repo.project, from, test], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    Ok(rows
        .into_iter()
        .flatten()
        .filter_map(|m| serde_json::from_str::<Vec<String>>(&m).ok())
        .collect())
}

/// The open bug whose title names `test`. A mention in a bug's text is not
/// enough: that bug may be about something else.
fn named(ait: &Ait, test: &str) -> Result<Option<Value>> {
    let v = ait.call(&["list", "--type", "bug", "--state", OPEN, "--limit", "1000"])?;
    Ok(v["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| names(i["title"].as_str().unwrap_or(""), test))
        .cloned())
}

/// Whether `text` holds `test` as a whole name, not inside a longer one.
fn names(text: &str, test: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(test).any(|(i, m)| {
        !text[..i].chars().next_back().is_some_and(part)
            && !text[i + m.len()..].chars().next().is_some_and(part)
    })
}

fn file(ait: &Ait, cfg: &Config, test: &str, n: usize) -> Result<String> {
    let bug = ait.call(&[
        "add",
        &cfg.get("bug_prefix", "BUG"),
        &format!("Flaky test: {}", crate::output::line(test, 160)),
        "--type",
        "bug",
        "--priority",
        "P1",
        "--body",
        &format!(
            "{test} has failed and then passed on the same code. It turned the gates of {n} \
             separate changes red in the last {DAYS} days. Find why its result varies and fix that, \
             in the test or in the code it runs. Removing, skipping or loosening the test is not \
             a fix."
        ),
        "--criteria",
        &format!("{test} passes, and what made its result vary is fixed"),
        "--state",
        "ready",
    ])?;
    Ok(bug["issue"]["id"].as_str().unwrap_or("").to_string())
}

#[cfg(test)]
mod tests {
    use super::{names, separate};

    #[test]
    fn only_separate_changes_count() {
        let runs = |l: &[&[&str]]| -> Vec<Vec<String>> {
            l.iter()
                .map(|r| r.iter().map(|i| i.to_string()).collect())
                .collect()
        };
        assert_eq!(separate(&runs(&[&["A"], &["A"], &["B"]])), 2);
        assert_eq!(separate(&runs(&[&["A"], &[], &["B", "C"], &["C"]])), 2);
        assert_eq!(separate(&runs(&[&["A"], &["B"], &["C"]])), 3);
        // The batch first, then its members alone, in any order.
        assert_eq!(separate(&runs(&[&["A", "B"], &["A"], &["B"], &["C"]])), 3);
    }

    #[test]
    fn a_bug_names_a_test_only_by_its_whole_name() {
        assert!(names("Flaky: Door.Works", "Door.Works"));
        assert!(names("`Shop.Door.Works` varies", "Door.Works"));
        assert!(!names("Door.WorksTwice varies", "Door.Works"));
        assert!(!names("BackDoor.Works varies", "Door.Works"));
    }
}
