//! Main red (design §4 "Flakes", §6 dispatch item 3; slice S6). When two
//! consecutive single-issue gates of different issues fail on the same test,
//! and that test is outside both branches' changes, aiq gates main's own
//! tree. If main is red:
//!
//! - the second issue is not charged (it waits in review);
//! - integration pauses for every issue but the fix: aiq adds one ready,
//!   P0 bug (`<bug_prefix>`, default `BUG`) naming the failing tests, which
//!   the workers build first;
//! - `aiq status` shows `main_red` until main moves and its gate is green.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::events;
use crate::{git, jobs};
use serde_json::{Value, json};

const RED: &str = "main_red";
const LAST: &str = "last_solo_red";

fn kv(repo: &Repo, key: &str) -> Result<Value> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, key)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null))
}

fn set(repo: &Repo, key: &str, v: &Value) -> Result<()> {
    let c = db::open()?;
    let text = if v.is_null() {
        String::new()
    } else {
        v.to_string()
    };
    db::kv_set(&c, &repo.project, key, &text)
}

/// Main red, if it is: `{sha, tests, bug}`.
pub fn current(repo: &Repo) -> Result<Option<Value>> {
    let v = kv(repo, RED)?;
    Ok((!v.is_null()).then_some(v))
}

/// Does test key `t` name one of the changed paths? A part of the key
/// (split at `.`, `:`, `/`, `\\`, `#`) must equal the file's stem, or a run
/// of two or more of the stem's dotted pieces written together:
/// `AgentSelfTest.Case`
/// names `Agent.SelfTest.Gate.ps1`. Case, `_` and `-` do not count.
pub fn touches(t: &str, paths: &[String]) -> bool {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| *c != '_' && *c != '-')
            .flat_map(char::to_lowercase)
            .collect()
    };
    let parts: Vec<String> = t
        .split(['.', ':', '/', '\\', '#'])
        .filter(|p| p.len() >= 3)
        .map(norm)
        .collect();
    paths.iter().any(|p| {
        let stem = std::path::Path::new(p)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let pieces: Vec<String> = stem.split('.').map(norm).collect();
        // One piece alone counts only when it is the whole stem, so a
        // test `X.Gate` does not name every `*.Gate.ps1`.
        let least = if pieces.len() == 1 { 1 } else { 2 };
        (0..pieces.len()).any(|i| {
            (i + least..=pieces.len()).any(|j| {
                let run = pieces[i..j].concat();
                run.len() >= 3 && parts.contains(&run)
            })
        })
    })
}

fn failed_of(repo: &Repo, tree: &str) -> Result<Vec<String>> {
    let c = db::open()?;
    Ok(db::gate_get(&c, &repo.project, tree)?
        .map(|g| g.failed)
        .unwrap_or_default())
}

/// Gates main's own tree; returns its failed tests when it is red, or
/// `Err(why)` when the gate must wait for memory headroom (main's state is
/// then not known: no bug is filed).
fn gate_main(
    repo: &Repo,
    cfg: &Config,
    main: &str,
) -> Result<std::result::Result<Option<Vec<String>>, String>> {
    let tree = git::ok(&repo.root, &["rev-parse", &format!("{main}^{{tree}}")])?
        .trim()
        .to_string();
    let t = jobs::Tree {
        id: "main",
        members: &[],
        main,
        tip: main,
        tree: &tree,
        merge: main,
        cited: &[],
    };
    Ok(match jobs::gate_tree(repo, cfg, &t)? {
        jobs::Outcome::Green { .. } => Ok(None),
        jobs::Outcome::Waiting(why) => Err(why),
        _ => Ok(Some(failed_of(repo, &tree)?)),
    })
}

/// After a red gate of `id` alone: `Some(reason)` when main itself is red,
/// so `id` must not be charged. A red whose failure names a file the change
/// touched (`explained`) is the branch's: it is never compared with the
/// next one (two branches each adding a file a tree-wide test refuses,
/// 2026-12-07).
#[allow(clippy::too_many_arguments)]
pub fn after_red(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    tip: &str,
    main: &str,
    tree: &str,
    explained: bool,
) -> Result<Option<String>> {
    let failed = if explained {
        Vec::new()
    } else {
        failed_of(repo, tree)?
    };
    let paths: Vec<String> = git::ok(&repo.root, &["diff", "--name-only", main, tip])?
        .lines()
        .map(str::to_string)
        .collect();
    let prev = kv(repo, LAST)?;
    set(
        repo,
        LAST,
        &json!({"issue": id, "tests": failed, "paths": paths}),
    )?;
    if prev["issue"] == id {
        return Ok(None);
    }
    let prev_paths: Vec<String> = serde_json::from_value(prev["paths"].clone()).unwrap_or_default();
    let shared: Vec<&String> = failed
        .iter()
        .filter(|t| {
            prev["tests"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == *t))
        })
        .filter(|t| !touches(t, &paths) && !touches(t, &prev_paths))
        .collect();
    if shared.is_empty() {
        return Ok(None);
    }
    let tests = match gate_main(repo, cfg, main)? {
        Ok(Some(tests)) => tests,
        Ok(None) => return Ok(None),
        Err(why) => {
            // Main could not be gated yet: nobody is charged, and this red
            // is compared again once it can be.
            set(repo, LAST, &prev)?;
            return Ok(Some(why));
        }
    };
    let tests = if tests.is_empty() {
        shared.iter().map(|s| s.to_string()).collect()
    } else {
        tests
    };
    let list = tests.join(", ");
    let prefix = cfg.get("bug_prefix", "BUG");
    let bug = ait.call(&[
        "add",
        &prefix,
        &format!("Main is red: {list}"),
        "--type",
        "bug",
        "--priority",
        "P0",
        "--body",
        &format!(
            "The gate fails on main ({}) itself: {list}. Integration waits until main is green.",
            &main[..main.len().min(10)]
        ),
        "--criteria",
        &format!("The gate passes on main ({list} pass)"),
        "--state",
        "ready",
    ])?;
    let bug_id = bug["issue"]["id"].as_str().unwrap_or("").to_string();
    if !bug_id.is_empty() {
        ait.note(&bug_id, "origin: aiq main-red")?;
    }
    set(
        repo,
        RED,
        &json!({"sha": main, "tests": tests, "bug": bug_id}),
    )?;
    events::append(
        repo,
        Some(id),
        "main",
        "red",
        json!({"sha": main, "tests": tests, "bug": bug_id}),
    )?;
    Ok(Some(why(&json!({"tests": tests, "bug": bug_id}))))
}

fn why(red: &Value) -> String {
    let tests: Vec<&str> = red["tests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    format!(
        "main is red ({}): integration waits for {} and nobody is charged",
        tests.join(", "),
        red["bug"].as_str().unwrap_or("a fix")
    )
}

/// At the start of integration: if main was red and has moved, gate it
/// again. Returns `(reason, bug)` while it is still red.
pub fn check(ait: &Ait, repo: &Repo, cfg: &Config, main: &str) -> Result<Option<(String, String)>> {
    let Some(mut red) = current(repo)? else {
        return Ok(None);
    };
    if red["sha"] != main {
        match gate_main(repo, cfg, main)? {
            // No room to gate main yet: it stays red until it is gated.
            Err(_) => {}
            Ok(None) => {
                set(repo, RED, &Value::Null)?;
                set(repo, LAST, &Value::Null)?;
                // Fixed another way: its bug is moot.
                if let Some(b) = red["bug"].as_str().filter(|b| !b.is_empty())
                    && !crate::ait::finished(&ait.show(b)?["issue"])
                {
                    ait.state(b, "dropped", "main is green again")?;
                }
                events::append(repo, None, "main", "green", json!({"sha": main}))?;
                return Ok(None);
            }
            Ok(Some(tests)) => {
                red["sha"] = json!(main);
                if !tests.is_empty() {
                    red["tests"] = json!(tests);
                }
                set(repo, RED, &red)?;
            }
        }
    }
    Ok(Some((
        why(&red),
        red["bug"].as_str().unwrap_or("").to_string(),
    )))
}

/// Reverts on main counted as `git log <main> --first-parent --since=<from>
/// --until=<until>` would count them: the walk stops at the first commit
/// dated before `from` (dates out of order included), and commits after
/// `until` are skipped. A dashboard read asks git once, for 62 days (twice
/// the widest window), and counts each window from that one walk.
pub fn reverts(repo: &Repo, cfg: &Config, from: i64, until: i64) -> i64 {
    let now = crate::events::now_i64();
    let main = cfg.main_branch.clone();
    let walk = |since: i64| -> Result<(i64, Vec<(i64, bool)>)> {
        let arg = format!("--since=@{}", since / 1000);
        let r = crate::git::run(
            &repo.root,
            &["log", &main, "--first-parent", &arg, "--format=%ct %s"],
        )?;
        let commits = String::from_utf8_lossy(&r.stdout)
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter_map(|(t, s)| Some((t.parse::<i64>().ok()?, s.starts_with("Revert "))))
            .collect();
        Ok((since, commits))
    };
    let key = format!("reverts|{}|{main}", repo.root.display());
    let kept = crate::db::remember(&key, || walk(from.min(now - 62 * 86_400_000)));
    let commits = match kept {
        Ok((since, c)) if since <= from => c,
        // Wider than the walk this read kept: its own walk.
        _ => walk(from).map(|w| w.1).unwrap_or_default(),
    };
    count_reverts(&commits, from / 1000, until.min(now + 86_400_000) / 1000)
}

/// `commits`: (commit time, is a revert) in first-parent order, newest
/// first. Times in seconds, as git compares them.
fn count_reverts(commits: &[(i64, bool)], since: i64, until: i64) -> i64 {
    commits
        .iter()
        .take_while(|(t, _)| *t >= since)
        .filter(|(t, r)| *r && *t <= until)
        .count() as i64
}

#[cfg(test)]
mod tests {
    use super::{count_reverts, touches};

    #[test]
    fn reverts_count_as_git_log_since_until_would() {
        // Newest first; a commit dated out of order (40) stops the walk the
        // way git's --since does, so the revert behind it (95) never counts.
        let c = [
            (200, false),
            (150, true),
            (100, true),
            (40, false),
            (95, true),
        ];
        assert_eq!(count_reverts(&c, 100, 300), 2, "both ends included");
        assert_eq!(count_reverts(&c, 101, 300), 1);
        assert_eq!(count_reverts(&c, 0, 149), 2, "150 is after until: skipped");
        assert_eq!(count_reverts(&c, 90, 300), 2, "the walk stops at 40");
        assert_eq!(count_reverts(&c, 30, 300), 3);
        assert_eq!(count_reverts(&[], 0, 300), 0);
    }

    #[test]
    fn a_test_touches_the_file_it_names() {
        let p = vec!["src/Shop/Cart.cs".to_string()];
        assert!(touches("Demo.Tests.Cart.Adds", &p));
        assert!(!touches("Demo.Tests.Page.Loads", &p));
        let gate = ["scripts/agent/Agent.SelfTest.Gate.ps1".to_string()];
        assert!(touches("AgentSelfTest.RunsTheGate", &gate));
        assert!(touches("agent_self_test.case", &gate));
        assert!(!touches("Other.Gate", &gate));
    }
}
