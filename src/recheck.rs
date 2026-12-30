//! The recheck (config `recheck`, off unless set): after the rework of an
//! issue whose own gate went red, the tests that failed are run again on
//! the rework before it is reviewed or gated. A rework that leaves them red
//! goes straight back to its builder with the recheck's output, instead of
//! spending a review and a full gate to learn the same thing; one that
//! makes them pass carries on, and the full gate still decides.
//!
//! The recheck runs in the build's own worker process after its engine
//! ends, so no tick waits for it. Like the gate it runs on the merge of
//! the rework's tip with current main (`git merge-tree`), in its own
//! detached worktree `<worktrees>/recheck-<ID>`, removed afterwards. The
//! command gets `GATE_CITED_TESTS` (the tests that failed, never a holdout
//! check's), `AIQ_BASE` (main), `AIQ_TIP` and `GATE_RESULTS_DIR`, and
//! writes `passed-tests.txt` / `failed-tests.txt` there. Outcomes:
//! - `reproduced`: a named test is in `failed-tests.txt`: back to the
//!   builder, before review or gate;
//! - `green`: it exited 0 and every named test passed: on to review, and a
//!   rework that touched none of the named tests' files is no longer
//!   refused as "no progress";
//! - `not run`: the named tests were not run, the merge with main
//!   conflicts, or the job ran on another PC; `error`: it failed without
//!   naming a test, or ran out of time. Both go on to review as before.

pub mod prequeue;
pub mod tally;

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::{gate, git, proc, proof, repeat};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What a build job needs to recheck its rework, when `recheck` is set and
/// the issue's last refusal was its own red gate that named tests.
pub fn spec(repo: &Repo, cfg: &Config, id: &str, show: &Value) -> Result<Value> {
    let Some(line) = cfg.values.get("recheck") else {
        return Ok(Value::Null);
    };
    let notes: Vec<&str> = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["kind"] == "note")
        .filter_map(|n| n["body"].as_str())
        .collect();
    let Some(last) = notes
        .iter()
        .rev()
        .find(|b| proof::refusal_cause(b).is_some_and(|c| c != "evidence"))
    else {
        return Ok(Value::Null);
    };
    if proof::refusal_cause(last).as_deref() != Some("gate-red") {
        return Ok(Value::Null);
    }
    let msg = repeat::refusal_msg(last);
    let tests: Vec<String> = match repeat::earlier(repo, id)?.remove(msg) {
        Some((failed, _)) => failed,
        None => repeat::red_tests(msg),
    }
    .into_iter()
    .filter(|t| !t.starts_with("holdout"))
    .collect();
    if tests.is_empty() {
        return Ok(Value::Null);
    }
    Ok(json!({
        "words": proc::split(line)?,
        "root": repo.root.to_string_lossy(),
        "main": repo.main_ref(cfg),
        "branch": crate::reconcile::task_branch(cfg, id),
        "worktree": repo.worktrees_dir(cfg).join(format!("recheck-{id}")).to_string_lossy(),
        "runs": gate::run_dir(repo, &format!("{id}-recheck"))?.to_string_lossy(),
        "tests": tests,
        "timeout_min": cfg.num("gate_timeout_minutes")?,
        "ait": crate::ait::program(repo, cfg).map(|p| p.to_string_lossy().to_string()),
    }))
}

/// Runs the recheck a finished build's job data asks for, in the worker,
/// and returns its result (`Null` when there is none to run).
pub fn run(d: &Value) -> Value {
    let s = &d["recheck"];
    if s.is_null() {
        return Value::Null;
    }
    if d["machine"].is_string() {
        return json!({"outcome": "not run", "why": "the build ran on another PC"});
    }
    let wt = PathBuf::from(s["worktree"].as_str().unwrap_or(""));
    let root = PathBuf::from(s["root"].as_str().unwrap_or("."));
    let r = attempt(s, &d["cpu"], &root, &wt)
        .unwrap_or_else(|e| json!({"outcome": "error", "why": e.message}));
    let w = wt.to_string_lossy().to_string();
    let _ = git::run(&root, &["worktree", "remove", "--force", &w]);
    let _ = git::run(&root, &["worktree", "prune"]);
    r
}

fn attempt(s: &Value, cpu: &Value, root: &Path, wt: &Path) -> Result<Value> {
    let tests: Vec<String> = s["tests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str().map(str::to_string))
        .collect();
    let branch = format!("refs/heads/{}", s["branch"].as_str().unwrap_or(""));
    let (Some(tip), Some(main)) = (
        git::commit(root, &branch)?,
        git::commit(root, s["main"].as_str().unwrap_or(""))?,
    ) else {
        return Ok(json!({"outcome": "not run", "why": "no task branch or main"}));
    };
    let tree = match gate::candidate(root, &main, &tip)? {
        gate::Candidate::Tree(t) => t,
        gate::Candidate::Conflict(_) => {
            return Ok(json!({"outcome": "not run", "why": "it conflicts with main", "tip": tip}));
        }
    };
    let commit = gate::commit(root, &tree, &main, &tip, ["Recheck", "aiq", "recheck"])?;
    crate::lease::free(wt)?;
    let w = wt.to_string_lossy().to_string();
    let _ = git::run(root, &["worktree", "remove", "--force", &w]);
    git::ok(
        root,
        &["worktree", "add", "-q", "-f", "--detach", &w, &commit],
    )?;
    let runs = PathBuf::from(s["runs"].as_str().unwrap_or("."));
    let results = runs.join("results");
    std::fs::create_dir_all(&results)?;
    let words: Vec<String> = s["words"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    let mut c = crate::proc::cpu::worker(&words, wt, cpu)?;
    c.env("GATE_RESULTS_DIR", &results)
        .env("GATE_CITED_TESTS", tests.join(" "))
        .env("AIQ_BASE", &main)
        .env("AIQ_TIP", &tip);
    if let Some(a) = s["ait"].as_str() {
        c.env("AIT_EXE", a);
    }
    let log = runs.join("recheck.log");
    let minutes = s["timeout_min"].as_u64().unwrap_or(45);
    let ended = crate::lease::run(
        c,
        wt,
        &log,
        Duration::from_secs(minutes.saturating_mul(60)),
        None,
        &mut |_| Ok(()),
        &mut || (),
    )?;
    let read = |f: &str| -> Vec<String> {
        std::fs::read_to_string(results.join(f))
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    };
    let (passed, failed) = (read("passed-tests.txt"), read("failed-tests.txt"));
    let outcome = judge(ended.code, &tests, &passed, &failed);
    let still: Vec<&String> = tests
        .iter()
        .filter(|t| failed.iter().any(|f| same_test(t, f)))
        .collect();
    Ok(
        json!({"outcome": outcome, "tests": tests, "still_failing": still, "code": ended.code,
        "seconds": ended.seconds, "tip": tip, "log": log.to_string_lossy(),
        "tail": proc::tail(&log, 5)}),
    )
}

/// Whether `reported` is the test `named`: evidence may spell the class path
/// shorter, but another row of a parameterised test is another test.
pub fn same_test(named: &str, reported: &str) -> bool {
    let row = |t: &str| t.find('(').map(|i| t[i..].to_string());
    let rows = match (row(named), row(reported)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    };
    named == reported || (rows && proof::test_refusal(named, &[reported.to_string()]).is_none())
}

/// `reproduced`, `green`, `not run` or `error`, from the exit code and
/// the tests the recheck reported.
pub fn judge(
    code: Option<i32>,
    tests: &[String],
    passed: &[String],
    failed: &[String],
) -> &'static str {
    if tests.iter().any(|t| failed.iter().any(|f| same_test(t, f))) {
        "reproduced"
    } else if code == Some(0)
        && tests.iter().all(|t| {
            proof::test_refusal(t, passed).is_none() && passed.iter().any(|p| same_test(t, p))
        })
    {
        "green"
    } else if code == Some(0) {
        "not run"
    } else {
        "error"
    }
}

/// Why a finished build goes back to its builder: its recheck reproduced
/// the red gate.
pub fn reproduced(data: &Value) -> Option<String> {
    let r = &data["recheck_result"];
    (r["outcome"] == "reproduced").then(|| {
        let still: Vec<&str> = r["still_failing"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        format!(
            "the recheck on the rework merged with main still fails {} (the tests its red gate failed); its log is {}: {}",
            still.join(", "),
            r["log"].as_str().unwrap_or(""),
            r["tail"].as_str().unwrap_or("").trim()
        )
    })
}

/// Did the recheck show the named tests now pass?
pub fn green(data: &Value) -> bool {
    data["recheck_result"]["outcome"] == "green"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recheck_is_judged_by_the_tests_it_names() {
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let named = t(&["Demo.Cart.Adds"]);
        assert_eq!(
            judge(Some(1), &named, &[], &t(&["Demo.Cart.Adds"])),
            "reproduced"
        );
        assert_eq!(
            judge(Some(0), &named, &t(&["Demo.Cart.Adds"]), &[]),
            "green"
        );
        // Exit 0 without running it is no proof; a failure that names
        // nothing is the machine's or the script's.
        assert_eq!(judge(Some(0), &named, &t(&["Other.Test"]), &[]), "not run");
        assert_eq!(judge(Some(1), &named, &[], &[]), "error");
        assert_eq!(judge(None, &named, &[], &[]), "error");
        // One row of a parameterised test says nothing about another.
        let (one, two) = (t(&["Cart.Total(1)"]), t(&["Cart.Total(2)"]));
        assert_eq!(judge(Some(0), &two, &one, &[]), "not run");
        assert_eq!(judge(Some(1), &two, &[], &one), "error");
        assert_eq!(judge(Some(0), &two, &t(&["Cart.Total"]), &[]), "green");
        let d = json!({"recheck_result": {"outcome": "reproduced",
            "still_failing": ["Demo.Cart.Adds"], "log": "x.log", "tail": "FAIL"}});
        let why = reproduced(&d).unwrap();
        assert!(why.contains("still fails Demo.Cart.Adds"), "{why}");
        assert!(!green(&d));
    }
}
