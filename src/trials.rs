//! The trials after S8 (design §16.1), each behind a dashboard marker so
//! its before and after can be compared:
//!
//! - **Impact list** (11): `impact = <command>` runs in the review worktree
//!   and its output goes into the verify brief. With `impact_trial = on`,
//!   reviews split into two arms by issue, with and without it.
//! - **Decisions file** (14): `decisions = <file>` (in the repository) goes
//!   into every frame brief, so a planner answers from it before it raises
//!   a question to the owner.
//! - **Policy** (21): `policy` picks the dispatch order (`aiq replay`).
//!
//! A change of any of these keys is a `setting` event: a marker on the
//! charts. `aiq trial` shows each trial's measures.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use crate::output::{Output, line};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

const KEYS: [&str; 6] = [
    "impact",
    "impact_trial",
    "decisions",
    "policy",
    "lead_trial",
    "lead_when",
];
const IMPACT_LINES: usize = 60;

/// Writes a `setting` event when a trial key changed since the last pass.
pub fn markers(repo: &Repo, cfg: &Config) -> Result<()> {
    let c = db::open()?;
    for key in KEYS {
        let now = cfg.values.get(key).cloned().unwrap_or_default();
        let k = format!("trial:{key}");
        let was = db::kv_get(&c, &repo.project, &k)?;
        if was.as_deref().unwrap_or("") != now {
            db::kv_set(&c, &repo.project, &k, &now)?;
            if was.is_some() || !now.is_empty() {
                let text = if now.is_empty() {
                    format!("{key} off")
                } else {
                    format!("{key} = {now}")
                };
                events::append(repo, None, "setting", "trial", json!({"setting": text}))?;
            }
        }
    }
    Ok(())
}

/// The impact arm of a review of `id`: `None` without an `impact` command;
/// with `impact_trial = on` the issue id's bytes decide (another split than
/// the prohibition trial's, so the two do not line up).
pub fn impact_arm(cfg: &Config, id: &str) -> Option<&'static str> {
    cfg.values.get("impact")?;
    if !cfg.on("impact_trial") {
        return Some("with");
    }
    let sum: u32 = id.bytes().map(u32::from).sum();
    Some(if (sum / 2).is_multiple_of(2) {
        "with"
    } else {
        "without"
    })
}

/// The verify brief with the impact list appended, in the `with` arm.
/// A failing or silent impact command leaves the brief as it was.
pub fn with_impact(
    cfg: &Config,
    dir: &Path,
    logs: &Path,
    id: &str,
    base: &str,
    tip: &str,
    brief: String,
) -> Result<String> {
    if impact_arm(cfg, id) != Some("with") {
        return Ok(brief);
    }
    let words = crate::proc::split(&cfg.get("impact", ""))?;
    let mut c = crate::proc::command(&words, dir)?;
    c.env("AIQ_ISSUE", id)
        .env("AIQ_BASE", base)
        .env("AIQ_TIP", tip);
    let out = logs.join("impact.txt");
    let ran = crate::proc::run_logged(c, &out, Duration::from_secs(120), &mut |_| Ok(()))?;
    if ran.code != Some(0) {
        return Ok(brief);
    }
    let text = std::fs::read_to_string(&out).unwrap_or_default();
    let lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(IMPACT_LINES)
        .map(|l| line(l, 300))
        .collect();
    if lines.is_empty() {
        return Ok(brief);
    }
    Ok(format!(
        "{}\n## Impact\n\nWhat the project's impact command says this change may reach beyond its \
         diff. Check that each still works as the outcome needs:\n\n```\n{}\n```\n",
        brief.trim_end(),
        lines.join("\n")
    ))
}

/// The owner's decisions file for frame briefs, at most 200 lines.
pub fn decisions(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    let Some(file) = cfg.values.get("decisions") else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(repo.root.join(file))
        .map_err(|e| AiqError::config(format!("decisions {file}: {e}")))?;
    let t: Vec<&str> = text.lines().take(200).collect();
    Ok(Some(t.join("\n")))
}

/// `aiq trial`: each trial's measures so far.
pub fn cmd_trial(repo: &Repo, cfg: &Config) -> Result<Output> {
    let c = db::open()?;
    let p = repo.project.as_str();
    let mut arms = Vec::new();
    let mut t = String::new();
    for arm in ["with", "without"] {
        // Reviews in the arm; how many requested changes; and how many of
        // the issues they reviewed were refused at integration all the same
        // (what a review should have caught).
        let (reviews, rejected, passed, missed): (i64, i64, i64, i64) = c
            .query_row(
                "WITH r AS (SELECT id, issue, json_extract(data, '$.parent') parent FROM jobs
                   WHERE project = ?1 AND kind = 'verify' AND json_extract(data, '$.impact') = ?2)
                 SELECT (SELECT COUNT(*) FROM r),
                   (SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'verify'
                      AND to_state = 'failed' AND json_extract(data, '$.job') IN (SELECT id FROM r)),
                   (SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'verify'
                      AND to_state = 'passed' AND json_extract(data, '$.job') IN (SELECT id FROM r)),
                   (SELECT COUNT(DISTINCT issue) FROM events WHERE project = ?1
                      AND kind = 'integrate' AND to_state = 'refused'
                      AND issue IN (SELECT parent FROM r))",
                params![p, arm],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .db()?;
        let rate = |n: i64, d: i64| (d > 0).then(|| (n as f64 / d as f64 * 1000.0).round() / 10.0);
        t.push_str(&format!(
            "impact {arm}: {reviews} reviews, {rejected} asked for changes, {passed} passed, {missed} refused at integration all the same\n"
        ));
        arms.push(json!({"arm": arm, "reviews": reviews, "rejected": rejected,
            "reject_rate": rate(rejected, reviews), "passed": passed, "missed": missed}));
    }
    // The decisions file: owner questions raised by planners per week,
    // before and after it was set.
    let since: Option<i64> = c
        .query_row(
            "SELECT MAX(at_ms) FROM events WHERE project = ?1 AND kind = 'setting'
             AND to_state = 'trial' AND json_extract(data, '$.setting') LIKE 'decisions = %'",
            params![p],
            |r| r.get(0),
        )
        .db()?;
    let decisions = match since {
        None => json!(null),
        Some(at) => {
            let week = 7 * 86_400_000_i64;
            let count = |a: i64, b: i64| -> Result<i64> {
                c.query_row(
                    "SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'frame'
                     AND to_state = 'owner' AND at_ms >= ?2 AND at_ms < ?3",
                    params![p, a, b],
                    |r| r.get(0),
                )
                .db()
            };
            let now = crate::events::now_i64();
            let before = count(at - 4 * week, at)? as f64 / 4.0;
            let after_weeks = ((now - at) as f64 / week as f64).max(1.0 / 7.0);
            let after = count(at, now)? as f64 / after_weeks;
            t.push_str(&format!(
                "decisions file: {before:.1} owner questions from planners a week before, {after:.1} after\n"
            ));
            json!({"set_at_ms": at, "per_week_before": before, "per_week_after": after})
        }
    };
    if !cfg.values.contains_key("impact") {
        t.push_str("impact: not set (impact = <command>)\n");
    }
    t.push_str(&format!(
        "policy: {} (aiq replay --policy <name> compares another)\n",
        cfg.get("policy", "default")
    ));
    Ok(Output::new(
        json!({"impact": {"command": cfg.values.get("impact"), "trial": cfg.get("impact_trial", "off"), "arms": arms},
               "decisions": decisions, "policy": cfg.get("policy", "default")}),
        t,
    ))
}

/// For the review job's data: which impact arm it was in.
pub fn arm_value(cfg: &Config, id: &str) -> Value {
    impact_arm(cfg, id).map_or(Value::Null, |a| json!(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(pairs: &[(&str, &str)]) -> Config {
        Config {
            file: None,
            values: pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            file_values: Default::default(),
            dashboard: Default::default(),
            main_branch: "main".into(),
            worktrees: String::new(),
        }
    }

    #[test]
    fn impact_arms() {
        assert_eq!(impact_arm(&cfg(&[]), "A-1"), None);
        assert_eq!(impact_arm(&cfg(&[("impact", "x")]), "A-1"), Some("with"));
        let t = cfg(&[("impact", "x"), ("impact_trial", "on")]);
        let arms: Vec<_> = ["A-1", "A-2", "A-3", "A-4", "A-5", "A-6"]
            .iter()
            .filter_map(|i| impact_arm(&t, i))
            .collect();
        assert!(
            arms.contains(&"with") && arms.contains(&"without"),
            "{arms:?}"
        );
    }
}
