//! Evidence keys checked at submit when the project has no `test_keys`
//! command: a wrong key used to cost a review and a gate before the land
//! check found it. A cited `test:` key holds here when it names a test a
//! green gate of this project passed (the land check's own rules), or
//! when its test's name is written anywhere in the submitted tree (a new
//! test, or one the last gates did not run). With no green gate stored
//! yet, or `submit_key_check = off`, nothing is checked. The land check
//! stays.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::git;
use crate::proof::{self, TestMatch};
use serde_json::Value;

/// Letters and digits only, lower case.
fn squash(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The test's own name in a key: its last part after `.`, `:`, `/`, `\`
/// or `#`, arguments (`(..)` or `[..]`) left out.
pub fn name(key: &str) -> &str {
    let k = proof::method(key);
    let k = k.split('[').next().unwrap_or(k).trim();
    k.rsplit(['.', ':', '/', '\\', '#']).next().unwrap_or(k)
}

/// The words of a name that runners join or rewrite (`adds_tax` for
/// `adds tax`, a described name split over two calls): pieces of three
/// or more letters or digits, when there are two or more.
pub fn pieces(name: &str) -> Vec<String> {
    let v: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 3)
        .map(str::to_string)
        .collect();
    if v.len() >= 2 { v } else { Vec::new() }
}

/// The keys of `criteria` that neither `passed` nor `written` (is this
/// test name written in the tree?) account for.
pub fn unknown(
    criteria: &[Value],
    passed: &[String],
    written: &mut dyn FnMut(&str) -> Result<bool>,
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for k in proof::cited_tests(criteria) {
        if !matches!(proof::test_match(&k, passed), TestMatch::Missing)
            || !crate::testkeys::close(&k, passed).is_empty()
        {
            continue;
        }
        let n = name(&k);
        if squash(n).len() < 3 || written(n)? {
            continue;
        }
        out.push(k);
    }
    Ok(out)
}

/// Is this test name written in the tree at `tip`: word for word, or all
/// its words in one file? A name too short to look for counts as written.
pub fn written(repo: &Repo, tip: &str, n: &str) -> Result<bool> {
    if squash(n).len() < 3
        || git::run(&repo.root, &["grep", "-q", "-i", "-F", "-e", n, tip, "--"])?.ok
    {
        return Ok(true);
    }
    let words = pieces(n);
    if words.is_empty() {
        return Ok(false);
    }
    let mut args = vec!["grep", "-q", "-i", "-F", "--all-match"];
    for w in &words {
        args.extend(["-e", w.as_str()]);
    }
    args.extend([tip, "--"]);
    Ok(git::run(&repo.root, &args)?.ok)
}

/// The refusal for keys nothing accounts for, or `None`.
pub fn refusal(repo: &Repo, cfg: &Config, criteria: &[Value], tip: &str) -> Result<Option<String>> {
    if crate::listkeys::command(cfg).is_some()
        || cfg.get("submit_key_check", "on") == "off"
        || proof::cited_tests(criteria).is_empty()
    {
        return Ok(None);
    }
    let Some(passed) = last_green(repo)? else {
        return Ok(None);
    };
    let bad = unknown(criteria, &passed, &mut |n| written(repo, tip, n))?;
    if bad.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "the evidence cites {}, which no gate of this project passed and this change does not \
         add; cite each test by the name the gate's passed list writes",
        bad.iter()
            .map(|k| format!("`test:{k}`"))
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

/// The passed list of this project's newest green gate that has one.
pub fn last_green(repo: &Repo) -> Result<Option<Vec<String>>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT passed_keys FROM gates WHERE project = ?1 AND result = 'green'
             ORDER BY finished DESC LIMIT 20",
        )
        .db()?;
    let rows: Vec<String> = st
        .query_map(rusqlite::params![repo.project], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let Some(keys) = rows.iter().find(|k| !crate::passed::is_empty(k)) else {
        return Ok(None);
    };
    Ok(Some(crate::passed::decode(&c, &repo.project, keys)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_key_holds_when_a_gate_passed_it_or_the_change_adds_it() {
        let crit = |e: &str| vec![json!({"n": 1, "evidence": e})];
        let passed = vec!["CartTests.AddsTax".to_string()];
        let mut tree = |n: &str| Ok("public void RemovesTax() {".contains(n));
        let mut no = |c: &str| unknown(&crit(c), &passed, &mut tree).unwrap();
        assert!(no("test:CartTests.AddsTax").is_empty());
        assert!(no("test:CartTests.RemovesTax").is_empty());
        assert_eq!(no("test:CartTests.Rounds"), ["CartTests.Rounds"]);
        assert_eq!(name("Cart.Tests:Adds_Tax(1, 2)"), "Adds_Tax");
        assert_eq!(name("tests/cart.py::test_adds[1-2]"), "test_adds");
        assert_eq!(pieces("adds_tax"), ["adds", "tax"]);
        assert_eq!(pieces("Cart adds tax"), ["Cart", "adds", "tax"]);
        assert!(pieces("AddsTax").is_empty());
    }
}
