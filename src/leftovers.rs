//! Worktrees nothing will come back for (issue #50). A task worktree used
//! to go only when aiq closed its issue, and only when `git worktree
//! remove` agreed: Git for Windows' `core.autocrlf` makes hundreds of files
//! look modified, so it refused, and one project kept 39 worktrees
//! (2026-12-06). Frame, review, evidence, recheck and triage worktrees go
//! when their job is collected, so a job that died first left its own.
//!
//! Each tick looks at the worktrees directly in the project's worktrees
//! folder whose name aiq gives (`<kind>-<issue>`), never the gate's and
//! never anything else, and skips any whose issue has a job that runs or
//! waits to be collected:
//! - a scratch worktree (`frame-`, `verify-`, `evidence-`, `recheck-`,
//!   `triage-`) is removed, as its collector would have;
//! - a task worktree is removed when its issue is done, dropped or
//!   released, or back in idea or planned (it left build without landing),
//!   and nothing in it differs from its commit but line endings, or the
//!   issue is done and main has its branch (what the build left there is
//!   not worth keeping). One with real changes is kept and said once a day. Blocked and decision issues
//!   keep theirs: the builder carries on there once the owner answers.
//!
//! The branch goes only when main has all its commits ([`crate::reconcile`]).

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::git;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// Worktrees aiq makes for a job and removes once it is collected.
const SCRATCH: [&str; 5] = ["frame-", "verify-", "evidence-", "recheck-", "triage-"];

/// Issue states that take no more work in a task worktree.
const LEFT: [&str; 5] = ["done", "dropped", "released", "idea", "planned"];

/// How often a kept worktree is looked at (and said) again.
const KEPT_AGAIN_MS: i64 = 24 * 3_600_000;

/// What to do with a worktree named `name` whose issue is `state`
/// (`None`: ait does not know it), with no job open on that issue.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    Remove,
    /// A task worktree: removed only when clean apart from line endings.
    IfClean(String),
    Keep,
}

fn plan(name: &str, state: Option<&str>) -> Plan {
    if SCRATCH.iter().any(|k| name.starts_with(k)) {
        return Plan::Remove;
    }
    match name.strip_prefix("task-") {
        Some(id) if !id.is_empty() && state.is_none_or(|s| LEFT.contains(&s)) => {
            Plan::IfClean(id.to_string())
        }
        _ => Plan::Keep,
    }
}

/// The issue a worktree named by aiq is for.
fn issue_of(name: &str) -> Option<&str> {
    SCRATCH
        .iter()
        .chain(std::iter::once(&"task-"))
        .find_map(|k| name.strip_prefix(k))
        .filter(|id| !id.is_empty())
}

/// Nothing in `dir` differs from its commit but line endings, and nothing
/// is untracked: removing it with `--force` loses nothing.
pub fn clean_but_eol(dir: &Path) -> bool {
    let diff = git::run(dir, &["diff", "HEAD", "--ignore-cr-at-eol", "--quiet"]);
    let new = git::run(dir, &["ls-files", "--others", "--exclude-standard", "-z"]);
    matches!((diff, new), (Ok(d), Ok(n)) if d.ok && n.ok && n.stdout.is_empty())
}

/// The issues of this project with a job that runs or waits to be
/// collected.
fn busy(project: &str) -> Result<Vec<String>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT DISTINCT issue FROM jobs WHERE project = ?1 AND issue IS NOT NULL
             AND state IN ('starting', 'running', 'exited', 'paused')",
        )
        .db()?;
    st.query_map(params![project], |r| r.get::<_, String>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()
}

/// One tick's sweep: rows for what it removed (state `cleaned`); what it
/// kept is an event (`cleanup` `kept`) and shows in `aiq status`.
pub fn sweep(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let Ok(base) = std::fs::canonicalize(repo.worktrees_dir(cfg)) else {
        return Ok(Vec::new());
    };
    // Records whose folder is gone.
    let _ = git::run(&repo.root, &["worktree", "prune"]);
    let gate = std::fs::canonicalize(repo.gate_worktree(cfg)).ok();
    let busy = busy(&repo.project)?;
    let mut states: Option<BTreeMap<String, String>> = None;
    let c = db::open()?;
    let mut rows = Vec::new();
    for w in git::worktrees(&repo.root)? {
        let Ok(at) = std::fs::canonicalize(&w.path) else {
            continue;
        };
        if at.parent() != Some(base.as_path()) || Some(&at) == gate.as_ref() {
            continue;
        }
        let Some(name) = at.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        let Some(id) = issue_of(&name) else { continue };
        if busy.iter().any(|b| b == id) {
            continue;
        }
        if states.is_none() {
            states = Some(issue_states(ait)?);
        }
        let state = states.as_ref().and_then(|s| s.get(id)).map(String::as_str);
        let path = w.path.to_string_lossy().to_string();
        let removed = match plan(&name, state) {
            Plan::Keep => continue,
            Plan::Remove => remove(repo, &path),
            Plan::IfClean(task) => {
                let key = format!("sweep_kept:{name}");
                let last: i64 = db::kv_get(&c, &repo.project, &key)?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                if now_i64() - last < KEPT_AGAIN_MS {
                    continue;
                }
                let landed = matches!(state, Some("done" | "released"));
                if (landed && crate::reconcile::merged(repo, cfg, &task)) || clean_but_eol(&w.path)
                {
                    let kept = crate::reconcile::cleanup(repo, cfg, &task);
                    // A branch with commits main lacks stays: not a reason to say.
                    let kept: Vec<String> = kept
                        .into_iter()
                        .filter(|k| !k.starts_with("branch "))
                        .collect();
                    if kept.is_empty() {
                        Ok(())
                    } else {
                        Err(kept.join("; "))
                    }
                } else {
                    Err(format!(
                        "{task} is {} but its worktree has changes that are not committed",
                        state.unwrap_or("gone from ait")
                    ))
                }
            }
        };
        match removed {
            Ok(()) => {
                events::append(
                    repo,
                    Some(id),
                    "cleanup",
                    "removed",
                    json!({"worktree": path}),
                )?;
                rows.push(json!({"issue": id, "state": "cleaned", "worktree": path}));
            }
            Err(why) => {
                db::kv_set(
                    &c,
                    &repo.project,
                    &format!("sweep_kept:{name}"),
                    &now_i64().to_string(),
                )?;
                events::append(
                    repo,
                    Some(id),
                    "cleanup",
                    "kept",
                    json!({"worktree": path, "kept": [why]}),
                )?;
            }
        }
    }
    Ok(rows)
}

fn remove(repo: &Repo, path: &str) -> std::result::Result<(), String> {
    match git::run(&repo.root, &["worktree", "remove", "--force", path]) {
        Ok(r) if r.ok => Ok(()),
        Ok(r) => Err(format!("worktree {path} kept: {}", r.stderr.trim())),
        Err(e) => Err(format!("worktree {path} kept: {}", e.message)),
    }
}

/// Every issue's state, from one ait call.
fn issue_states(ait: &Ait) -> Result<BTreeMap<String, String>> {
    let v = ait.call(&["list", "--all", "--limit", "100000"])?;
    Ok(v["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            Some((
                i["id"].as_str()?.to_string(),
                i["state"].as_str()?.to_string(),
            ))
        })
        .collect())
}

/// What the sweeps kept or released in the last day, newest first, for
/// `aiq status`: `{"what", "issue", "why"}`.
pub fn recent(project: &str) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT issue, kind, data FROM events WHERE project = ?1 AND at_ms >= ?2
             AND ((kind = 'cleanup' AND to_state = 'kept')
               OR (kind = 'claim' AND to_state = 'released' AND json_extract(data, '$.stale') = 1))
             ORDER BY seq DESC LIMIT 50",
        )
        .db()?;
    let rows = st
        .query_map(params![project, now_i64() - KEPT_AGAIN_MS], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut out: Vec<Value> = Vec::new();
    for (issue, kind, data) in rows {
        let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let (what, why) = if kind == "cleanup" {
            let why = d["kept"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("; ");
            (
                "worktree kept",
                format!("{}: {why}", d["worktree"].as_str().unwrap_or("")),
            )
        } else {
            (
                "claim released",
                d["reason"].as_str().unwrap_or("").to_string(),
            )
        };
        // One line per worktree or claim: the newest says it.
        if !out
            .iter()
            .any(|o| o["what"] == what && o["issue"] == json!(issue))
        {
            out.push(json!({"what": what, "issue": issue, "why": why}));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_worktrees_nothing_comes_back_for_are_planned_away() {
        assert_eq!(plan("frame-APP-1-01", Some("ready")), Plan::Remove);
        assert_eq!(plan("verify-APP-1-02", None), Plan::Remove);
        for s in ["done", "dropped", "released", "idea", "planned"] {
            assert_eq!(
                plan("task-APP-1-01", Some(s)),
                Plan::IfClean("APP-1-01".into())
            );
        }
        // Gone from ait: nothing will come back for it either.
        assert_eq!(
            plan("task-APP-1-01", None),
            Plan::IfClean("APP-1-01".into())
        );
        // The builder carries on there after the owner answers, or works now.
        for s in ["blocked", "decision", "ready", "in_progress", "in_review"] {
            assert_eq!(plan("task-APP-1-01", Some(s)), Plan::Keep);
        }
        // Not a name aiq gives.
        assert_eq!(plan("gate", None), Plan::Keep);
        assert_eq!(plan("mine", None), Plan::Keep);
        assert_eq!(issue_of("gate"), None);
        assert_eq!(issue_of("task-"), None);
        assert_eq!(issue_of("recheck-APP-1-03"), Some("APP-1-03"));
    }
}
