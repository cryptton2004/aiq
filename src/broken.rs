//! A test that fails most gates is the gate's problem, not the change's.
//! One project's test failed 11 of 14 gates in a day, on 5 issues; aiq
//! knew it as flaky, gave each issue one free retry, then charged the
//! second red, so every change went back to rework and nothing landed
//! (2026-12-16).
//!
//! The record is the project's real gate runs (`gate` events `green` and
//! `red`, never a cached replay, never a run with no issue): the run being
//! judged plus the newest `broken_test_window - 1` before it. A test is
//! **broken** when it failed in at least `broken_test_fails` of them, on at
//! least two runs that share no issue (one submission failing again and
//! again is its own). It stays broken until fewer than `broken_test_fails`
//! of the window failed it. A red whose every failed test is broken, and
//! whose failure names no file the change touched, is class `broken`: not
//! charged, gated again later. Each broken test is one Waits on me item.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use crate::redgate::Class;
use rusqlite::params;
use serde_json::{Map, Value, json};

/// kv key: `{test: {"since", "fails", "runs"}}`, the tests now broken.
const KEY: &str = "broken_tests";
/// The name a holdout failure gets when it names no test.
const HOLDOUT: &str = "holdout";

/// One real gate run: its issues and the tests it failed.
pub type Run = (Vec<String>, Vec<String>);

/// `(window, fails)`, or `None` when the rule is off.
fn settings(cfg: &Config) -> Result<Option<(usize, usize)>> {
    let fails = cfg.num("broken_test_fails")? as usize;
    let window = cfg.num("broken_test_window")? as usize;
    if fails == 0 {
        return Ok(None);
    }
    if fails > window {
        return Err(AiqError::config(format!(
            "broken_test_fails = {fails} is above broken_test_window = {window}"
        )));
    }
    Ok(Some((window, fails)))
}

/// The project's newest real gate runs with issues, newest first, each
/// with its tree.
fn runs(project: &str, n: usize) -> Result<Vec<(String, Run)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT data FROM events WHERE project = ?1 AND kind = 'gate'
             AND to_state IN ('green', 'red') ORDER BY seq DESC LIMIT ?2",
        )
        .db()?;
    let rows: Vec<String> = st
        .query_map(params![project, (n * 4) as i64], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let list = |v: &Value, k: &str| -> Vec<String> {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    Ok(rows
        .iter()
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        // A green run of some tests may not have run the one asked about.
        .filter(|v| v["scope"] != "affected" || v["code"] != 0)
        .map(|v| {
            let tree = v["tree"].as_str().unwrap_or("").to_string();
            (tree, (list(&v, "members"), list(&v, "failed")))
        })
        .filter(|(_, (m, _))| !m.is_empty())
        .take(n)
        .collect())
}

/// How many of `window` failed `test`, and whether two of those runs share
/// no issue.
pub fn count(window: &[Run], test: &str) -> (usize, bool) {
    let failing: Vec<&Vec<String>> = window
        .iter()
        .filter(|(_, f)| f.iter().any(|t| t == test))
        .map(|(m, _)| m)
        .collect();
    let apart = failing.iter().enumerate().any(|(i, a)| {
        failing[i + 1..]
            .iter()
            .any(|b| !a.iter().any(|x| b.contains(x)))
    });
    (failing.len(), apart)
}

fn kept(project: &str) -> Result<Map<String, Value>> {
    let c = db::open()?;
    Ok(db::kv_get(&c, project, KEY)?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default())
}

/// The tests known to fail most gates, whatever they gate.
pub fn known(project: &str) -> Result<Vec<String>> {
    Ok(kept(project)?.into_iter().map(|(t, _)| t).collect())
}

fn keep(project: &str, m: &Map<String, Value>) -> Result<()> {
    let c = db::open()?;
    db::kv_set(&c, project, KEY, &Value::Object(m.clone()).to_string())
}

/// The class of a red that only broken tests failed (`failed`, on the run
/// of `t`), when `class` is still the branch's or a flake and the failure
/// names no file the change touched (`named`). A red read again from the
/// cache is already the newest run and is not counted twice. Newly broken
/// tests are recorded, each with one event `gate` `broken-test`.
pub fn class(
    repo: &Repo,
    cfg: &Config,
    t: &crate::jobs::Tree,
    failed: &[String],
    named: bool,
    class: &Class,
) -> Result<Option<Class>> {
    let Some((n, k)) = settings(cfg)? else {
        return Ok(None);
    };
    let tests: Vec<&String> = failed.iter().filter(|t| *t != HOLDOUT).collect();
    if named
        || tests.is_empty()
        || tests.len() < failed.len()
        || !matches!(class, Class::Branch | Class::Flake(..))
    {
        return Ok(None);
    }
    let before = runs(&repo.project, n)?;
    let replay = before.first().is_some_and(|(tree, _)| tree == t.tree);
    let mut window: Vec<Run> = Vec::new();
    if !replay {
        window.push((t.members.to_vec(), failed.to_vec()));
    }
    window.extend(before.into_iter().map(|(_, r)| r));
    window.truncate(n);
    let mut known = kept(&repo.project)?;
    let mut new = Vec::new();
    for test in &tests {
        let (fails, apart) = count(&window, test);
        let broken = fails >= k && (apart || known.contains_key(test.as_str()));
        if !broken {
            return Ok(None);
        }
        if !known.contains_key(test.as_str()) {
            new.push((test.to_string(), fails));
        }
    }
    for (test, fails) in new {
        known.insert(
            test.clone(),
            json!({"since": events::now_i64(), "fails": fails, "runs": window.len()}),
        );
        events::append(
            repo,
            None,
            "gate",
            "broken-test",
            json!({"test": test, "fails": fails, "runs": window.len()}),
        )?;
    }
    keep(&repo.project, &known)?;
    Ok(Some(Class::Broken(tests.into_iter().cloned().collect())))
}

/// After a green gate: a broken test that fewer than `broken_test_fails`
/// of the window failed is no longer broken (event `gate`
/// `broken-test-cleared`).
pub fn refresh(repo: &Repo, cfg: &Config) -> Result<()> {
    let mut known = kept(&repo.project)?;
    if known.is_empty() {
        return Ok(());
    }
    let (n, k) = settings(cfg)?.unwrap_or((0, 1));
    let window: Vec<Run> = runs(&repo.project, n)?
        .into_iter()
        .map(|(_, r)| r)
        .collect();
    let gone: Vec<String> = known
        .keys()
        .filter(|t| count(&window, t).0 < k)
        .cloned()
        .collect();
    for t in &gone {
        known.remove(t);
        events::append(
            repo,
            None,
            "gate",
            "broken-test-cleared",
            json!({"test": t}),
        )?;
    }
    if !gone.is_empty() {
        keep(&repo.project, &known)?;
    }
    Ok(())
}

/// The broken tests, for Waits on me: `(test, how often it failed)`.
pub fn listed(repo: &Repo, cfg: &Config) -> Result<Vec<(String, String)>> {
    let n = settings(cfg)?.map_or(0, |(n, _)| n);
    let window: Vec<Run> = runs(&repo.project, n)?
        .into_iter()
        .map(|(_, r)| r)
        .collect();
    Ok(kept(&repo.project)?
        .keys()
        .map(|t| {
            let (fails, _) = count(&window, t);
            (
                t.clone(),
                format!("it failed {fails} of the last {} gates", window.len()),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(m: &[&str], f: &[&str]) -> Run {
        (
            m.iter().map(|s| s.to_string()).collect(),
            f.iter().map(|s| s.to_string()).collect(),
        )
    }

    #[test]
    fn a_test_is_counted_per_run_and_apart_only_across_issues() {
        let w = [
            run(&["A"], &["Door.Works"]),
            run(&["A"], &["Door.Works"]),
            run(&["B", "C"], &[]),
            run(&["A", "B"], &["Door.Works", "Cart.Adds"]),
        ];
        // Three failing runs, all sharing A: one submission's, not apart.
        assert_eq!(count(&w, "Door.Works"), (3, false));
        let w = [run(&["A"], &["Door.Works"]), run(&["C"], &["Door.Works"])];
        assert_eq!(count(&w, "Door.Works"), (2, true));
        assert_eq!(count(&w, "Cart.Adds"), (0, false));
    }
}
