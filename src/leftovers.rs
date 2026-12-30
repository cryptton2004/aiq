//! Worktrees nothing will come back for (issue #50). A task worktree used
//! to go only when aiq closed its issue, and only when `git worktree
//! remove` agreed: Git for Windows' `core.autocrlf` makes hundreds of files
//! look modified, so it refused, and one project kept 39 worktrees
//! (2026-12-06). Frame, review, evidence, recheck and triage worktrees go
//! when their job is collected, so a job that died first left its own.
//!
//! Each tick looks only at folders directly in the project's worktrees
//! folder whose name aiq gives (`<kind>-<issue>`), never the gate's, and
//! skips any whose issue has a job that runs or waits to be collected, or
//! a live claim (an interactive `aiq start` has no job). A folder goes only
//! when nothing in it would be lost ([`clean_but_eol`]):
//! - a scratch worktree (`frame-`, `verify-`, `evidence-`, `recheck-`,
//!   `triage-`);
//! - a task worktree whose issue is done, dropped or released, back in idea
//!   or planned, or blocked or decision with nothing main lacks on its
//!   branch. A done issue whose branch main has goes with what the build
//!   left there, as after a landing. An issue ait does not know: kept.
//!
//! Which folders could go is read from the issue's state alone, before any
//! git or ait call per folder. One that is kept is looked at again at most
//! once an hour, or when its issue's state changes, and said again only when
//! the reason changes. The branch goes only when main has all its
//! commits ([`crate::reconcile::cleanup`]).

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
const SCRATCH: [&str; 6] = [
    "frame-",
    "verify-",
    "evidence-",
    "recheck-",
    "triage-",
    "check-",
];

/// How often a kept folder is looked at again.
const AGAIN_MS: i64 = 3_600_000;

/// The longest one tick's sweep works on folders.
const BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

/// How long `aiq status` shows what the sweeps kept or released.
const SHOWN_MS: i64 = 24 * 3_600_000;

/// What to do with a worktree named `name` whose issue is `state` (`None`:
/// ait does not know it), with no job and no live claim on that issue.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// Removed when clean.
    Scratch,
    /// A task worktree, removed when clean; `landed`: done, so its folder
    /// goes even with build output once main has its branch; `empty`:
    /// only when its branch has nothing main lacks.
    Task {
        id: String,
        landed: bool,
        empty: bool,
    },
    Keep,
}

fn plan(name: &str, state: Option<&str>) -> Plan {
    if SCRATCH.iter().any(|k| name.starts_with(k)) {
        return Plan::Scratch;
    }
    let Some(id) = name.strip_prefix("task-").filter(|i| !i.is_empty()) else {
        return Plan::Keep;
    };
    let task = |landed, empty| Plan::Task {
        id: id.to_string(),
        landed,
        empty,
    };
    match state {
        Some("done" | "released") => task(true, false),
        Some("dropped" | "idea" | "planned") => task(false, false),
        Some("blocked" | "decision") => task(false, true),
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

/// Nothing in `dir` differs from its commit but line endings, in the index
/// or in the files, and nothing is untracked: removing it with `--force`
/// loses nothing. Any git error counts as not clean.
pub fn clean_but_eol(dir: &Path) -> bool {
    let quiet = |args: &[&str]| git::run(dir, args).is_ok_and(|r| r.ok);
    quiet(&["diff", "--cached", "--quiet", "--ignore-cr-at-eol"])
        && quiet(&["diff", "--quiet", "--ignore-cr-at-eol"])
        && git::run(dir, &["ls-files", "--others", "--exclude-standard", "-z"])
            .is_ok_and(|r| r.ok && r.stdout.is_empty())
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
/// kept is an event (`cleanup` `kept`, or `branch-kept`) and shows in `aiq
/// status`.
pub fn sweep(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    // It deletes folders: what is there now, never a remembered answer.
    crate::memo::fresh(|| sweep_now(ait, repo, cfg))
}

fn sweep_now(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let Ok(base) = std::fs::canonicalize(repo.worktrees_dir(cfg)) else {
        return Ok(Vec::new());
    };
    // Drops only the records of worktree folders that no longer exist.
    let _ = git::run(&repo.root, &["worktree", "prune"]);
    let gate = std::fs::canonicalize(repo.gate_worktree(cfg)).ok();
    let busy = busy(&repo.project)?;
    let mut issues: Option<BTreeMap<String, (String, bool)>> = None;
    let c = db::open()?;
    let mut rows = Vec::new();
    let began = std::time::Instant::now();
    for w in git::worktrees(&repo.root)? {
        // Bounded: what is left waits for the next sweep, so a slow disk
        // never holds the tick (each folder is looked at hourly at most).
        if began.elapsed() >= BUDGET {
            break;
        }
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
        let key = format!("sweep_kept:{name}");
        let was: Value = db::kv_get(&c, &repo.project, &key)?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or(Value::Null);
        if issues.is_none() {
            issues = Some(issue_states(ait)?);
        }
        let Some((state, live)) = issues.as_ref().and_then(|s| s.get(id)).cloned() else {
            continue;
        };
        if live {
            continue;
        }
        let plan = plan(&name, Some(&state));
        let same = was["state"].is_null() || was["state"] == state.as_str();
        if plan == Plan::Keep || (same && now_i64() - was["at"].as_i64().unwrap_or(0) < AGAIN_MS) {
            continue;
        }
        let mark = |why: &Value, branch: &Value| {
            let v = json!({"at": now_i64(), "why": why, "branch": branch, "state": state});
            db::kv_set(&c, &repo.project, &key, &v.to_string())
        };
        if matches!(plan, Plan::Task { empty: true, .. })
            && !crate::reconcile::merged(repo, cfg, id)
        {
            mark(&was["why"], &was["branch"])?;
            continue;
        }
        // The states are the pass's list (crate::ait_snap): ask ait again
        // before removing, in case someone claimed the issue since.
        let now = ait.fresh(&["show", id])?;
        if now["claim"]["status"] == "live" || now["issue"]["state"] != state.as_str() {
            continue;
        }
        let path = w.path.to_string_lossy().to_string();
        let clean = clean_but_eol(&w.path);
        let (removed, branch) = match plan {
            Plan::Scratch if clean => (remove(repo, &path), Vec::new()),
            Plan::Task { id, landed, .. }
                if clean || (landed && crate::reconcile::merged(repo, cfg, &id)) =>
            {
                let (b, wt): (Vec<String>, Vec<String>) =
                    crate::reconcile::cleanup(repo, cfg, &id, landed)
                        .into_iter()
                        .partition(|k| k.starts_with("branch "));
                let done = if wt.is_empty() {
                    Ok(())
                } else {
                    Err(wt.join("; "))
                };
                (done, b)
            }
            _ => (
                Err(format!(
                    "{id} is {state} but its worktree has changes that are not committed"
                )),
                Vec::new(),
            ),
        };
        // A branch kept for commits main lacks is expected; another reason
        // (git refused) is said, apart from the folder.
        let branch: Vec<String> = branch
            .into_iter()
            .filter(|b| !b.ends_with("it has commits main lacks"))
            .collect();
        let branch = json!(branch.join("; "));
        if branch != "" && was["branch"] != branch {
            events::append(
                repo,
                Some(id),
                "cleanup",
                "branch-kept",
                json!({"kept": branch}),
            )?;
        }
        match removed {
            Ok(()) => {
                db::kv_set(&c, &repo.project, &key, "")?;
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
                if was["why"] != why.as_str() {
                    events::append(
                        repo,
                        Some(id),
                        "cleanup",
                        "kept",
                        json!({"worktree": path, "kept": [why]}),
                    )?;
                }
                mark(&json!(why), &branch)?;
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

/// Every issue's state, and whether a live claim holds it, from one ait
/// call.
fn issue_states(ait: &Ait) -> Result<BTreeMap<String, (String, bool)>> {
    let v = ait.call(&["list", "--all", "--limit", "100000"])?;
    Ok(v["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let live = i["claim"]["status"] == "live";
            Some((
                i["id"].as_str()?.to_string(),
                (i["state"].as_str()?.to_string(), live),
            ))
        })
        .collect())
}

/// What the sweeps kept or released in the last day, newest first, for
/// `aiq status`: `{"what", "issue", "why"}`, one per folder, branch or
/// claim; a folder removed since it was kept is not shown.
pub fn recent(project: &str) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT issue, kind, to_state, data FROM events WHERE project = ?1 AND at_ms >= ?2
             AND ((kind = 'cleanup' AND to_state IN ('kept', 'branch-kept', 'removed'))
               OR (kind = 'claim' AND to_state = 'released' AND json_extract(data, '$.stale') = 1))
             ORDER BY seq DESC LIMIT 200",
        )
        .db()?;
    let rows = st
        .query_map(params![project, now_i64() - SHOWN_MS], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut out: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (issue, kind, to, data) in rows {
        let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let kept = d["kept"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("; ");
        let folder = d["worktree"].as_str().unwrap_or("").to_string();
        let (what, at, why) = match (kind.as_str(), to.as_str()) {
            ("cleanup", "removed") => ("removed", folder, String::new()),
            // After a landing: the kept lines name their folders.
            ("cleanup", "kept") if folder.is_empty() => {
                ("worktree kept", format!("landing {issue:?}"), kept)
            }
            ("cleanup", "kept") => ("worktree kept", folder.clone(), format!("{folder}: {kept}")),
            ("cleanup", _) => (
                "branch kept",
                format!("branch {issue:?}"),
                d["kept"].as_str().unwrap_or("").to_string(),
            ),
            _ => (
                "claim released",
                format!("claim {issue:?}"),
                d["reason"].as_str().unwrap_or("").to_string(),
            ),
        };
        if seen.contains(&at) {
            continue;
        }
        seen.push(at);
        if what != "removed" {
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
        assert_eq!(plan("frame-APP-1-01", Some("ready")), Plan::Scratch);
        assert_eq!(plan("verify-APP-1-02", None), Plan::Scratch);
        let task = |landed, empty| Plan::Task {
            id: "APP-1-01".into(),
            landed,
            empty,
        };
        for s in ["done", "released"] {
            assert_eq!(plan("task-APP-1-01", Some(s)), task(true, false));
        }
        for s in ["dropped", "idea", "planned"] {
            assert_eq!(plan("task-APP-1-01", Some(s)), task(false, false));
        }
        // The builder may carry on there: only with nothing on its branch.
        for s in ["blocked", "decision"] {
            assert_eq!(plan("task-APP-1-01", Some(s)), task(false, true));
        }
        // Being worked, or unknown to ait: kept.
        for s in [Some("ready"), Some("in_review"), None] {
            assert_eq!(plan("task-APP-1-01", s), Plan::Keep);
        }
        // Not a name aiq gives.
        assert_eq!(plan("gate", None), Plan::Keep);
        assert_eq!(plan("mine", None), Plan::Keep);
        assert_eq!(issue_of("gate"), None);
        assert_eq!(issue_of("task-"), None);
        assert_eq!(issue_of("recheck-APP-1-03"), Some("APP-1-03"));
    }
}
