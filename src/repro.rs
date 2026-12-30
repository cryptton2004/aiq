//! A red that repeats on the same change is the change's. A change edited
//! data a test reads (not the test's own file), and that test failed on
//! four gates holding the change: two batch reds split, one solo red at a
//! memory peak got its free retry, one solo red was a "suspect" and got
//! another (2026-12-17). Each rule judged one red alone.
//!
//! Every real red that could be the change's (branch, suspect, or a red at
//! a memory peak) is recorded per issue and tip with its failed tests and
//! its gate job, for each issue in the gate. A later solo red that would
//! get a free retry (suspect, or the peak rule) and fails exactly a set of
//! tests an earlier real run failed on the same issue and tip is charged at
//! once. A red read again from the cache is the same run, never a second
//! one. Machine reds found by the gate's output, the tracker check, hung or
//! timed-out gates, known flakes (their own rule) and broken tests (AL) are
//! neither evidence nor charged here.

use crate::config::Repo;
use crate::db;
use crate::error::Result;
use crate::redgate::Class;
use serde_json::{Value, json};

/// How many failed sets one issue keeps for one tip.
const KEEP: usize = 10;

fn key(id: &str) -> String {
    format!("red_seen:{id}")
}

/// Whether a red of this class is evidence, and may be charged as a repeat.
pub fn eligible(class: &Class) -> bool {
    match class {
        Class::Branch | Class::Suspect(..) => true,
        Class::Environment(w) => w.starts_with(crate::gatemem::PEAK_RED),
        _ => false,
    }
}

fn sorted(failed: &[String]) -> Vec<String> {
    let mut f = failed.to_vec();
    f.sort();
    f.dedup();
    f
}

/// The newest gate job, the run a red just came from. Asked before main
/// is gated for that red.
pub fn job(repo: &Repo) -> Result<Option<i64>> {
    let c = db::open()?;
    crate::flaky::last_gate_job(&c, &repo.project)
}

/// Records a red of `class` with `failed`, for each `(issue, tip)` in the
/// gate, under gate job `run`.
pub fn seen(
    repo: &Repo,
    members: &[(String, String)],
    failed: &[String],
    class: &Class,
    run: Option<i64>,
) -> Result<()> {
    if failed.is_empty() || !eligible(class) {
        return Ok(());
    }
    let c = db::open()?;
    for (id, tip) in members {
        let was: Value = db::kv_get(&c, &repo.project, &key(id))?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or(Value::Null);
        let mut reds: Vec<Value> = if was["tip"] == tip.as_str() {
            was["reds"].as_array().cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        let set = json!(sorted(failed));
        if !reds
            .iter()
            .any(|r| r["failed"] == set && r["job"] == json!(run))
        {
            reds.push(json!({"failed": set, "job": run}));
        }
        let skip = reds.len().saturating_sub(KEEP);
        let v = json!({"tip": tip, "reds": reds.split_off(skip)});
        db::kv_set(&c, &repo.project, &key(id), &v.to_string())?;
    }
    Ok(())
}

/// Whether `failed` repeats a set an earlier real run failed on `id` at
/// `tip` (call it before [`seen`] records this red).
pub fn again(repo: &Repo, id: &str, tip: &str, failed: &[String]) -> Result<bool> {
    if failed.is_empty() {
        return Ok(false);
    }
    let run = job(repo)?;
    let c = db::open()?;
    let was: Value = db::kv_get(&c, &repo.project, &key(id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    Ok(repeats(&was, tip, &sorted(failed), run))
}

/// The rule itself, on a kept record.
fn repeats(was: &Value, tip: &str, set: &[String], run: Option<i64>) -> bool {
    was["tip"] == tip
        && was["reds"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["failed"] == json!(set) && r["job"] != json!(run))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_set_on_the_same_tip_in_another_run_repeats() {
        let x = vec!["Door.Works".to_string()];
        let y = vec!["Cart.Adds".to_string()];
        let was = json!({"tip": "t1", "reds": [
            {"failed": ["Door.Works"], "job": 1},
            {"failed": ["Cart.Adds"], "job": 2}]});
        // X, then Y, then X again in a third run: a repeat.
        assert!(repeats(&was, "t1", &x, Some(3)));
        assert!(repeats(&was, "t1", &y, Some(3)));
        // The same run read again from the cache is not a second run.
        assert!(!repeats(&was, "t1", &y, Some(2)));
        // A new commit starts afresh; another set is not a repeat.
        assert!(!repeats(&was, "t2", &x, Some(3)));
        let both = sorted(&[y[0].clone(), x[0].clone()]);
        assert!(!repeats(&was, "t1", &both, Some(3)));
        assert!(!eligible(&Class::Hung));
        assert!(!eligible(&Class::Environment("the machine ran out".into())));
        assert!(eligible(&Class::Environment(format!(
            "{} (memory in use is 97%)",
            crate::gatemem::PEAK_RED
        ))));
    }
}
