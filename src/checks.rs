//! Named checks as proof (`check:<name>`). A criterion such as "no ticket
//! label remains in these folders" cannot be finished by reading: in one
//! week of a project's run, a quarter of the failed reviews were such
//! sweeps, each round reading further and finding more, and another fifth
//! broke a project rule a script could have caught (2026-12-15). A project
//! names its checks in its config (`check.<name> = <command>`); a criterion
//! cites one as `check:<name>`. At submit aiq runs each cited check on the
//! committed tip, in a fresh checkout: a failing one goes back to the
//! builder before a review is spent, one that cannot run (it does not
//! start, times out or hangs) is recorded and left to the reviewer, never
//! charged. The review brief says which checks passed on the tip it reads.

use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::{events, git, proof};
use serde_json::{Value, json};

/// The config key family.
pub const PREFIX: &str = "check.";

/// A check's name: letters, digits, `-` and `_`, at most 40, so it is a
/// safe file name on every platform.
pub fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The checks the config names, `(name, command)`, in name order.
pub fn configured(cfg: &Config) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = cfg
        .values
        .iter()
        .filter_map(|(k, c)| k.strip_prefix(PREFIX).map(|n| (n.to_string(), c.clone())))
        .filter(|(n, c)| !c.trim().is_empty() && !n.is_empty())
        .collect();
    v.sort();
    v
}

/// Each criterion's cited checks, `(criterion n, name)`.
pub fn cited(criteria: &[Value]) -> Vec<(String, String)> {
    criteria
        .iter()
        .flat_map(|c| {
            let n = c["n"].to_string();
            proof::keys(c["evidence"].as_str().unwrap_or(""), "check")
                .into_iter()
                .map(move |k| (n.clone(), k.to_string()))
        })
        .collect()
}

/// Cited checks that are not a configured name, as a refusal.
fn unknown(cfg: &Config, cited: &[(String, String)]) -> Option<String> {
    let have = configured(cfg);
    let bad: Vec<String> = cited
        .iter()
        .filter(|(_, k)| !valid(k) || !have.iter().any(|(n, _)| n == k))
        .map(|(n, k)| format!("criterion {n} cites check:{k}, which the config does not name"))
        .collect();
    (!bad.is_empty()).then(|| {
        format!(
            "{}; NEXT: cite one of the project's checks ({}) or another proof",
            bad.join("; "),
            if have.is_empty() {
                "it has none".to_string()
            } else {
                have.iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        )
    })
}

fn kv_key(id: &str) -> String {
    format!("checks:{id}")
}

/// Runs the checks `criteria` cite on `tip`; why the work goes back, or
/// `None`. What ran is kept for the review brief.
pub fn at_submit(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    tip: &str,
    criteria: &[Value],
) -> Result<Option<String>> {
    let cited = cited(criteria);
    let c = db::open()?;
    if cited.is_empty() {
        db::kv_set(&c, &repo.project, &kv_key(id), "")?;
        return Ok(None);
    }
    if let Some(why) = unknown(cfg, &cited) {
        return Ok(Some(why));
    }
    let mut names: Vec<&str> = cited.iter().map(|(_, k)| k.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let base = git::ok(&repo.root, &["merge-base", &repo.main_ref(cfg), tip])?
        .trim()
        .to_string();
    let wt = crate::review::worktree(repo, cfg, &format!("check-{id}"), tip)?;
    let mut passed = Vec::new();
    let mut failed = Vec::new();
    let mut errors = Vec::new();
    for name in names {
        let env = [
            ("AIQ_ISSUE", id.to_string()),
            ("AIQ_TIP", tip.to_string()),
            ("AIQ_BASE", base.clone()),
        ];
        let key = format!("{PREFIX}{name}");
        let ran = crate::gate::run_dir(repo, &format!("{id}-check-{name}"))
            .and_then(|run| crate::gate::run(repo, cfg, &key, &wt, &run, &env, &mut |_| Ok(())));
        let (state, why) = match ran {
            Ok(Some(r)) if r.code == Some(0) && !r.hung => ("passed", String::new()),
            Ok(Some(r)) if r.code.is_some() && !r.hung => ("failed", crate::proc::tail(&r.log, 3)),
            Ok(Some(r)) => ("error", format!("it was stopped after {} s", r.seconds)),
            Ok(None) => ("error", "its command is not set".to_string()),
            Err(e) => ("error", e.message),
        };
        events::append(
            repo,
            Some(id),
            "check",
            state,
            json!({"name": name, "tip": tip, "reason": why}),
        )?;
        match state {
            "passed" => passed.push(name.to_string()),
            "failed" => failed.push(format!("check {name} failed: {why}")),
            _ => errors.push(format!("{name} ({why})")),
        }
    }
    crate::review::remove_worktree(repo, &wt);
    db::kv_set(
        &c,
        &repo.project,
        &kv_key(id),
        &json!({"tip": tip, "passed": passed, "errors": errors}).to_string(),
    )?;
    Ok((!failed.is_empty()).then(|| failed.join("; ")))
}

/// The review brief's section on the checks the criteria cite, for the
/// change at `tip`.
pub fn review_section(repo: &Repo, id: &str, tip: &str, criteria: &[Value]) -> Result<String> {
    let cited = cited(criteria);
    if cited.is_empty() {
        return Ok(String::new());
    }
    let c = db::open()?;
    let ran: Value = db::kv_get(&c, &repo.project, &kv_key(id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .filter(|v: &Value| v["tip"] == tip)
        .unwrap_or(Value::Null);
    let passed = |k: &str| {
        ran["passed"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == k))
    };
    let mut t = "\n## Proved by the project's checks\n\nThese criteria cite a check the project \
                 defines. Where it passed on this change, do not judge the criterion again by \
                 reading the whole tree; do check that the check fits the criterion, and a \
                 problem in what the change itself did still fails it.\n\n"
        .to_string();
    for (n, k) in &cited {
        let said = if passed(k) {
            "passed on this change"
        } else {
            "did not run on this change: judge the criterion by reading"
        };
        t.push_str(&format!("- criterion {n}: check `{k}` {said}\n"));
    }
    Ok(t)
}

/// The build and plan briefs' line on the project's checks.
pub fn brief_line(cfg: &Config) -> String {
    let have = configured(cfg);
    if have.is_empty() {
        return String::new();
    }
    let list: Vec<String> = have.iter().map(|(n, c)| format!("`{n}` (`{c}`)")).collect();
    format!(
        "- The project's checks: {}. A criterion that says something is gone from, or holds \
         across, a set of files is proved with `check:<name>` when one fits, never by a sweep by \
         eye; aiq runs it on your commit when you stop, so run it first.\n",
        list.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn cfg(keys: &[(&str, &str)]) -> Config {
        Config {
            file: None,
            values: keys
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            file_values: Default::default(),
            dashboard: Default::default(),
            main_branch: "main".into(),
            worktrees: "w".into(),
        }
    }

    #[test]
    fn names_are_safe_file_names() {
        assert!(valid("no-labels_2"));
        assert!(!valid(""));
        assert!(!valid("a/b"));
        assert!(!valid("a b"));
        assert!(!valid(&"x".repeat(41)));
    }

    #[test]
    fn a_cited_check_must_be_one_the_config_names() {
        let c = cfg(&[("check.labels", "scripts/labels.sh"), ("gate", "g")]);
        let crit = [
            json!({"n": 1, "evidence": "check:labels test:A.b"}),
            json!({"n": 2, "evidence": "check:Labels"}),
        ];
        let cited = cited(&crit);
        assert_eq!(cited.len(), 2);
        let why = unknown(&c, &cited).unwrap();
        assert!(why.starts_with("criterion 2 cites check:Labels"), "{why}");
        assert!(why.contains("(labels)"), "{why}");
        assert!(unknown(&c, &cited[..1]).is_none());
        assert_eq!(
            configured(&c),
            [("labels".into(), "scripts/labels.sh".into())]
        );
    }
}
