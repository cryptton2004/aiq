//! Exact test names (design §3). When a project sets `test_keys`, the
//! command that prints its tests' names as its gate writes them, a `test:`
//! key must be one of those names, checked when the work is submitted and
//! again after the gate, with no guessing at what a builder meant.
//!
//! A key holds when it is, exactly: a listed name; a listed name without a
//! parameterised row's arguments (`C.M` for `C.M(1,"a")`); or a whole class
//! or namespace, the part of a listed name before one of its `.`. A key
//! that holds by none of these goes back to its builder with the names
//! like it, which are only shown, never applied.

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::{events, proc, proof, testkeys};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// The `test_keys` command, when the project sets one.
pub fn command(cfg: &Config) -> Option<&str> {
    cfg.values
        .get("test_keys")
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
}

/// Does `key` name tests in `names` exactly (a name, a name without its
/// row's arguments, or a whole class or namespace of one)?
pub fn holds(key: &str, names: &[String]) -> bool {
    !key.is_empty()
        && names.iter().any(|p| {
            p == key
                || proof::method(p) == key
                || p.strip_prefix(key).is_some_and(|r| r.starts_with('.'))
        })
}

/// The `test:` keys of the criteria that do not hold against `names`,
/// each as `criterion <n>: ...` with up to five names like it.
pub fn unheld(criteria: &[Value], names: &[String], what: &str) -> Vec<String> {
    let mut out = Vec::new();
    for c in criteria {
        for k in proof::keys(c["evidence"].as_str().unwrap_or(""), "test") {
            if holds(k, names) {
                continue;
            }
            let near = testkeys::near(k, names, 5);
            out.push(format!(
                "criterion {}: test:{k} is not a name {what}; {}",
                c["n"],
                if near.is_empty() {
                    "no name is like it".to_string()
                } else {
                    format!("names like it: {}", near.join(", "))
                }
            ));
        }
    }
    out
}

/// Why the criteria's `test:` keys do not hold against the names the
/// project's `test_keys` prints in `dir`, or `None`. Not this work's fault,
/// so never a refusal: no command set, no test cited, or a command that
/// failed, ran out of time or printed nothing (written as a
/// `test_keys failed` event; the gate decides as without the command).
pub fn refusal(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    criteria: &[Value],
    dir: &Path,
) -> Result<Option<String>> {
    let Some(line) = command(cfg) else {
        return Ok(None);
    };
    if proof::cited_tests(criteria).is_empty() {
        return Ok(None);
    }
    let run = crate::gate::run_dir(repo, &format!("{id}-testkeys"))?;
    let out = run.join("test_keys.txt");
    let minutes = cfg.num("gate_timeout_minutes")?;
    let limit = Duration::from_millis(minutes.saturating_mul(crate::worker::minute_ms()));
    let code = proc::split(line)
        .and_then(|w| proc::command(&w, dir))
        .and_then(|c| proc::run_stdout(c, &out, limit));
    let names: Vec<String> = std::fs::read_to_string(&out)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let failed = match &code {
        Err(e) => Some(e.message.clone()),
        Ok(None) => Some(format!("it ran longer than {minutes} minutes")),
        Ok(Some(c)) if *c != 0 => Some(format!("it exited with code {c}")),
        Ok(_) if names.is_empty() => Some("it printed no test names".to_string()),
        Ok(_) => None,
    };
    if let Some(why) = failed {
        events::append(
            repo,
            Some(id),
            "test_keys",
            "failed",
            json!({"why": why, "log": out.to_string_lossy()}),
        )?;
        return Ok(None);
    }
    let bad = unheld(criteria, &names, "`test_keys` printed");
    Ok((!bad.is_empty()).then(|| {
        format!(
            "{}. Copy each name exactly as `{line}` prints it, or cite a whole class",
            bad.join("; ")
        )
    }))
}

/// The criteria that cite a test and that a job's lines leave with none.
pub fn dropped_tests(crit: &[Value], lines: &[(u64, String)]) -> Vec<String> {
    lines
        .iter()
        .filter(|(n, ev)| {
            proof::keys(ev, "test").is_empty()
                && crit.iter().any(|c| {
                    c["n"].as_u64() == Some(*n)
                        && !proof::keys(c["evidence"].as_str().unwrap_or(""), "test").is_empty()
                })
        })
        .map(|(n, _)| n.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        [
            "CartTests.AddsTaxes",
            "CartTests.AddsFees",
            "Ns.Area.PriceTests.Works",
            "Totals.Sum(1,\"a.b\")",
        ]
        .map(String::from)
        .to_vec()
    }

    #[test]
    fn only_a_listed_name_a_row_s_test_or_a_whole_class_holds() {
        let n = names();
        for k in [
            "CartTests.AddsTaxes",
            "CartTests",
            "Ns.Area.PriceTests",
            "Ns",
            "Totals.Sum",
            "Totals.Sum(1,\"a.b\")",
            "Totals",
        ] {
            assert!(holds(k, &n), "{k}");
        }
        for k in [
            // More namespace than the list, a name cut off, another case or
            // separator, a bare test name, a fragment of a class.
            "Ns.Area.CartTests",
            "Ns.Area.CartTests.AddsTaxes",
            "CartTests.AddsTax",
            "carttests.addstaxes",
            "CartTests-AddsTaxes",
            "AddsTaxes",
            "CartTe",
            "Area.PriceTests",
            "",
        ] {
            assert!(!holds(k, &n), "{k}");
        }
    }

    #[test]
    fn a_key_that_does_not_hold_is_named_with_names_like_it() {
        let crit = [
            json!({"n": 1, "evidence": "test:CartTests.AddsTaxes"}),
            json!({"n": 2, "evidence": "test:CartTests.AddsTax, commit:abc"}),
            json!({"n": 3, "evidence": "test:Never.Ran"}),
        ];
        let bad = unheld(&crit, &names(), "listed");
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert!(
            bad[0].starts_with("criterion 2: test:CartTests.AddsTax is not a name listed;"),
            "{}",
            bad[0]
        );
        assert!(bad[1].contains("no name is like it"), "{}", bad[1]);
    }

    #[test]
    fn a_line_that_takes_a_criterion_s_test_away_is_named() {
        let crit = [
            json!({"n": 1, "evidence": "test:CartTests.AddsTax"}),
            json!({"n": 2, "evidence": "commit:abc"}),
            json!({"n": 3, "evidence": "test:A.B"}),
        ];
        let lines = [
            (1, "commit:abc".to_string()),
            (2, "commit:def".to_string()),
            (3, "test:A.C".to_string()),
        ];
        assert_eq!(dropped_tests(&crit, &lines), vec!["1".to_string()]);
    }
}
