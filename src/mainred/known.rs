//! What aiq already knows about single tests on main. A green gate speaks
//! only for the tests on its passed list: a gate may skip what a change
//! does not touch, and a test it skipped is not known to pass.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::recheck::same_test;
use rusqlite::params;
use serde_json::Value;

/// The passed list of `tree`'s full green gate, `None` without one.
pub fn green(repo: &Repo, tree: &str) -> Result<Option<Vec<String>>> {
    let c = db::open()?;
    Ok(db::gate_get(&c, &repo.project, tree)?
        .filter(|g| g.result == "green")
        .map(|g| g.passed))
}

/// Whether that green says anything about `tests`: it ran one of them, or
/// there is nothing to compare (no test named, or a gate that lists none).
pub fn speaks_for(green: &[String], tests: &[String]) -> bool {
    green.is_empty()
        || tests.is_empty()
        || tests
            .iter()
            .any(|t| green.iter().any(|g| g == t || same_test(t, g)))
}

/// Whether one of `failed` is a test of the project's (a gate passed it
/// once) that `green` did not run and the change does not touch.
pub fn skipped(repo: &Repo, green: &[String], failed: &[String], paths: &[String]) -> Result<bool> {
    let c = db::open()?;
    for t in failed.iter().filter(|t| !super::touches(t, paths)) {
        let ever: bool = c
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM test_keys WHERE project = ?1 AND key = ?2)",
                params![repo.project, t],
                |r| r.get(0),
            )
            .db()?;
        if ever && !speaks_for(green, std::slice::from_ref(t)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The tests (or steps) known to fail on `main` (its tree `tree`): its own
/// red gate, a red main, a broken-environment hold, or its last answer.
pub fn failing(project: &str, main: &str, tree: &str) -> Result<Vec<String>> {
    let c = db::open()?;
    let mut out: Vec<String> = db::gate_get(&c, project, tree)?
        .filter(|g| g.result == "red")
        .map(|g| g.failed)
        .unwrap_or_default();
    for (key, field, of) in [
        (super::RED, "sha", main),
        (crate::envhold::KEY, "main", main),
        (super::probe::tried::KEY, "tree", tree),
    ] {
        let v: Value = db::kv_get(&c, project, key)?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or(Value::Null);
        if v[field] == of {
            let tests = v["tests"].as_array().into_iter().flatten();
            out.extend(tests.filter_map(|t| t.as_str().map(str::to_string)));
        }
    }
    Ok(out)
}

/// Whether `text` holds the name `t` whole, not as a piece of a longer one.
fn whole(text: &str, t: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(t).any(|(i, _)| {
        let mut after = text[i + t.len()..].chars();
        let next = after.next();
        !text[..i].ends_with(|c| part(c) || c == '.')
            && !next.is_some_and(part)
            && !(next == Some('.') && after.next().is_some_and(part))
    })
}

/// An open bug that names one of `tests`, so no second one is filed.
pub fn open_bug(ait: &Ait, cfg: &Config, tests: &[String]) -> Result<Option<String>> {
    /// Bugs whose text is read, newest first, when no title names a test.
    const READ: usize = 20;
    let most = crate::ait_snap::MOST.to_string();
    let rows = ait.call(&["list", "--type", "bug", "--limit", &most])?["issues"].take();
    let prefix = format!("{}-", cfg.get("bug_prefix", "BUG"));
    let bugs: Vec<Value> = rows
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| {
            matches!(
                b["state"].as_str(),
                Some("ready" | "in_progress" | "in_review")
            )
        })
        .cloned()
        .collect();
    // A key that is a step's error text, or one word, names no one test.
    let names = |text: &str| {
        tests
            .iter()
            .any(|t| t.contains('.') && !t.contains(' ') && whole(text, t))
    };
    let id = |b: &Value| b["id"].as_str().map(str::to_string);
    if let Some(b) = bugs
        .iter()
        .find(|b| names(b["title"].as_str().unwrap_or("")))
    {
        return Ok(id(b));
    }
    let ours = |b: &&Value| b["id"].as_str().is_some_and(|i| i.starts_with(&prefix));
    for b in bugs.iter().rev().filter(ours).take(READ) {
        let Some(i) = id(b) else { continue };
        if names(ait.show(&i)?["issue"]["body"].as_str().unwrap_or("")) {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bug_names_a_test_only_whole() {
        assert!(whole("Main is red: Door.Opens, Cart.Adds", "Door.Opens"));
        assert!(whole("Fix test:Door.Opens.", "Door.Opens"));
        for text in ["Door.OpensSlowly", "Front.Door.Opens", "Door.Opens.Twice"] {
            assert!(!whole(text, "Door.Opens"), "{text}");
        }
    }

    #[test]
    fn a_green_speaks_only_for_tests_it_ran() {
        let s = |l: &[&str]| -> Vec<String> { l.iter().map(|x| x.to_string()).collect() };
        let green = s(&["Cart.Adds", "Cart.Pays"]);
        assert!(speaks_for(&green, &s(&["Door.Opens", "Cart.Pays"])));
        assert!(!speaks_for(&green, &s(&["Door.Opens"])));
        // Nothing to compare: the colour alone counts, as ever.
        assert!(speaks_for(&green, &[]) && speaks_for(&[], &s(&["Door.Opens"])));
    }
}
