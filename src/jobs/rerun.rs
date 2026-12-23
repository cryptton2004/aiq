//! After a red gate, only its failed tests are run again on the same tree
//! (`recheck`), up to three times each, before anyone is blamed or a whole
//! gate is spent. A test that keeps failing is real. When all pass, the gate
//! turns green only if it proved that nothing else was wrong ([`REPORT`]);
//! without that proof nobody is charged and the tree is gated once more.

use super::Tree;
use super::verdict::changed_paths;
use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::gate::Ran;
use serde_json::{Value, json};
use std::path::Path;

/// More failed tests than this are no flake: nothing is run again.
pub const MOST: usize = 20;
/// Runs a test gets at most, and needs when the change is close to it.
const ROUNDS: u32 = 3;
/// The gate's own account of a red run, in `GATE_RESULTS_DIR`.
pub const REPORT: &str = "gate-result.json";

/// What the rerun of a tree's last red said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Word {
    None,
    /// A failed test failed every time again.
    Failed,
    /// Every failed test passed again.
    Passed,
}

fn key(tree: &str) -> String {
    format!("gate_rerun:{tree}")
}

/// The word kept for `tree`, for a red read again from the cache.
pub fn kept(repo: &Repo, tree: &str) -> Result<Word> {
    let c = db::open()?;
    Ok(
        match db::kv_get(&c, &repo.project, &key(tree))?.as_deref() {
            Some("failed") => Word::Failed,
            Some("passed") => Word::Passed,
            _ => Word::None,
        },
    )
}

/// One failed test over the rounds.
struct Try {
    test: String,
    /// The change touches or cites it: it must pass every round.
    strict: bool,
    passes: u32,
    fails: u32,
}

impl Try {
    /// `Some(true)` cleared, `Some(false)` real, `None` needs another round.
    fn end(&self) -> Option<bool> {
        if self.strict {
            if self.fails > 0 {
                return Some(false);
            }
            (self.passes >= ROUNDS).then_some(true)
        } else if self.passes > 0 {
            Some(true)
        } else {
            (self.fails >= ROUNDS).then_some(false)
        }
    }
}

/// Runs `recheck` in the gate's place, with a results folder and variables.
type Step<'a> = dyn FnMut(&Path, &[(&str, String)]) -> Result<Option<Ran>> + 'a;

/// Runs the failed tests of a red `ran` again and changes `ran` to what
/// that proved. Returns the record for the gate's event, `None` when there
/// was nothing to run again.
pub fn settle(
    repo: &Repo,
    cfg: &Config,
    t: &Tree,
    run: &str,
    dir: &Path,
    ran: &mut Ran,
    step: &mut Step,
) -> Result<Option<Value>> {
    if kept(repo, t.tree)? != Word::None {
        keep(repo, t.tree, "")?;
    }
    let results = dir.join("results");
    let on = cfg.on("gate_rerun") && cfg.values.contains_key("recheck");
    let red = ran.code.is_some_and(|c| c != 0);
    if !on
        || !red
        || ran.failed.is_empty()
        || ran.failed.len() > MOST
        || crate::diagnose::reported(Some(&results)).is_some()
    {
        return Ok(None);
    }
    let changed = changed_paths(repo, t);
    let mut tries: Vec<Try> = ran
        .failed
        .iter()
        .map(|f| Try {
            test: f.clone(),
            strict: crate::mainred::touches(f, &changed)
                || t.cited.iter().any(|k| crate::recheck::same_test(k, f)),
            passes: 0,
            fails: 0,
        })
        .collect();
    let mut rounds = 0;
    let mut undecided = None;
    while rounds < ROUNDS {
        let open: Vec<String> = tries
            .iter()
            .filter(|x| x.end().is_none())
            .map(|x| x.test.clone())
            .collect();
        if open.is_empty() {
            break;
        }
        rounds += 1;
        let d = dir.join(format!("rerun-{rounds}"));
        std::fs::create_dir_all(d.join("results"))?;
        let env = [
            ("GATE_CITED_TESTS", open.join(" ")),
            ("AIQ_ISSUE", t.members.join(" ")),
            ("AIQ_BASE", t.main.to_string()),
            ("AIQ_TIP", t.tip.to_string()),
            ("AIQ_TREE", t.tree.to_string()),
            ("AIQ_JOB_TOKEN", run.to_string()),
        ];
        let again = match step(&d, &env) {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(e) => {
                undecided = Some(e.message);
                break;
            }
        };
        ran.seconds += again.seconds;
        for x in tries.iter_mut().filter(|x| open.contains(&x.test)) {
            let one = std::slice::from_ref(&x.test);
            match crate::recheck::judge(again.code, one, &again.passed, &again.failed) {
                "reproduced" => x.fails += 1,
                "green" => x.passes += 1,
                // Another test of this round failed, which explains the
                // exit code: a reported pass is a pass.
                "error"
                    if again.code.is_some()
                        && !again.failed.is_empty()
                        && crate::proof::test_refusal(&x.test, &again.passed).is_none() =>
                {
                    x.passes += 1
                }
                _ => undecided = Some(format!("the rerun gave no result for {}", x.test)),
            }
        }
        if undecided.is_some() {
            break;
        }
    }
    let of = |want: bool| -> Vec<String> {
        tries
            .iter()
            .filter(|x| x.end() == Some(want))
            .map(|x| x.test.clone())
            .collect()
    };
    let (still, cleared) = (of(false), of(true));
    let mut ev = json!({"rounds": rounds, "still": still, "cleared": cleared});
    if !still.is_empty() {
        // Failing every time is real, whatever the others did.
        ran.failed = still;
        keep(repo, t.tree, "failed")?;
        ev["result"] = json!("failed");
        return Ok(Some(ev));
    }
    if let Some(why) = undecided {
        ev["result"] = json!("undecided");
        ev["why"] = json!(why);
        return Ok(Some(ev));
    }
    // Green needs a clean first rerun and the gate's own proof.
    let clean = tries.iter().all(|x| x.fails == 0);
    let proof = match std::fs::read_to_string(results.join(REPORT)) {
        Ok(text) => complete(&text, run, t.tree, &ran.failed),
        Err(_) => Err(format!("the gate wrote no {REPORT}")),
    };
    match proof {
        Ok(()) if clean => {
            ran.code = Some(0);
            for f in std::mem::take(&mut ran.failed) {
                if !ran.passed.contains(&f) {
                    ran.passed.push(f);
                }
            }
            ev["result"] = json!("green");
        }
        other => {
            keep(repo, t.tree, "passed")?;
            ev["result"] = json!("flaky");
            ev["why"] = json!(match other {
                Err(why) => why,
                Ok(()) => "a test failed again before it passed".to_string(),
            });
        }
    }
    Ok(Some(ev))
}

/// The tests a gate's rerun record says passed again.
pub fn cleared(ev: Option<&Value>) -> Vec<String> {
    ev.and_then(|e| e["cleared"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str().map(str::to_string))
        .collect()
}

fn keep(repo: &Repo, tree: &str, word: &str) -> Result<()> {
    let c = db::open()?;
    db::kv_set(&c, &repo.project, &key(tree), word)
}

/// Whether the gate's report proves that this very run finished, ran every
/// step, and failed nothing but `failed`. Anything missing is no proof.
fn complete(
    text: &str,
    run: &str,
    tree: &str,
    failed: &[String],
) -> std::result::Result<(), String> {
    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| format!("{REPORT} is not JSON"))?;
    let list = |k: &str| -> std::result::Result<Vec<String>, String> {
        v[k].as_array()
            .and_then(|a| {
                a.iter()
                    .map(|x| x.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or_else(|| format!("{REPORT} has no list `{k}`"))
    };
    if v["run"] != run || run.is_empty() {
        return Err(format!("{REPORT} is not of this run"));
    }
    if v["tree"] != tree {
        return Err(format!("{REPORT} is of another tree"));
    }
    let sorted = |mut l: Vec<String>| {
        l.sort();
        l.dedup();
        l
    };
    if sorted(list("failed_tests")?) != sorted(failed.to_vec()) {
        return Err(format!("{REPORT} names other failed tests"));
    }
    for (k, what) in [("not_run", "did not run"), ("other_failures", "failed too")] {
        let l = list(k)?;
        if !l.is_empty() {
            return Err(format!("{} {what}", l.join(", ")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_try(strict: bool, passes: u32, fails: u32) -> Option<bool> {
        Try {
            test: "A.B".into(),
            strict,
            passes,
            fails,
        }
        .end()
    }

    #[test]
    fn one_pass_clears_a_test_unless_the_change_is_close_to_it() {
        assert_eq!(a_try(false, 1, 0), Some(true));
        assert_eq!(a_try(false, 1, 2), Some(true));
        assert_eq!(a_try(false, 0, 2), None);
        assert_eq!(a_try(false, 0, 3), Some(false));
        assert_eq!(a_try(true, 2, 0), None);
        assert_eq!(a_try(true, 3, 0), Some(true));
        assert_eq!(a_try(true, 2, 1), Some(false));
    }

    #[test]
    fn only_a_whole_report_of_this_run_is_proof() {
        let failed = vec!["A.B".to_string()];
        let ok = json!({"run": "r1", "tree": "t1", "failed_tests": ["A.B"],
            "not_run": [], "other_failures": []});
        let says = |v: &Value| complete(&v.to_string(), "r1", "t1", &failed);
        assert_eq!(says(&ok), Ok(()));
        for (k, v) in [
            ("run", json!("r0")),
            ("tree", json!("t0")),
            ("failed_tests", json!(["A.B", "C.D"])),
            ("failed_tests", json!([])),
            ("not_run", json!(["Size gate"])),
            ("other_failures", json!(["Package"])),
            ("not_run", Value::Null),
            ("other_failures", json!("none")),
        ] {
            let mut bad = ok.clone();
            bad[k] = v;
            assert!(says(&bad).is_err(), "{bad}");
        }
        assert!(complete("", "r1", "t1", &failed).is_err());
    }
}
