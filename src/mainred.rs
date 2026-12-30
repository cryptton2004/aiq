//! Main red (design §4 "Flakes", §6 dispatch item 3). When a single-issue
//! gate fails the same way as a recent one of a different issue (the same
//! test outside both changes, or, with no failed test, the same failing
//! step and error text on the same main), aiq gates main's own tree,
//! never from the cache. A red that would be charged while main's tree has
//! no green gate (someone else moved main) asks the same of main at once
//! ([`probe::unproven`]). If main is red:
//!
//! - the issue is not charged (it waits in review);
//! - main's tree passed a gate before: nothing in it changed, so the
//!   gate's environment is broken ([`crate::envhold`]): every gate waits;
//! - else integration pauses for every issue but the fix: aiq adds one
//!   ready, P0 bug (`<bug_prefix>`, default `BUG`) naming the failing
//!   tests, which the workers build first; `aiq status` shows `main_red`
//!   until main moves and its gate is green.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::events;
use crate::git;
use crate::jobs;
use serde_json::{Value, json};

pub mod known;
mod probe;

pub use probe::gate_main;
use probe::{MainRed, proven, tried, trouble, unproven};

const RED: &str = "main_red";
/// The note on a bug aiq filed for a red main.
const ORIGIN: &str = "origin: aiq main-red";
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

/// Whether main's own fault (or the machine's) is what everyone waits for.
pub fn settled(repo: &Repo) -> Result<bool> {
    Ok(current(repo)?.is_some() || crate::envhold::machine(repo)?.is_some())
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

/// Main's tree.
pub fn tree_of(repo: &Repo, main: &str) -> Result<String> {
    Ok(
        git::ok(&repo.root, &["rev-parse", &format!("{main}^{{tree}}")])?
            .trim()
            .to_string(),
    )
}

/// Recent single-issue reds kept for comparing (newest last).
const KEPT: usize = 6;

/// After a red gate of `id` alone: `Some(reason)` when main itself is red,
/// or the gate's environment is, so `id` must not be charged. A red whose
/// failure names a file the change touched (`explained`) is the branch's:
/// it is never compared with another (two branches each adding a file a
/// tree-wide test refuses, 2026-12-07). `sig` is the red's step and error
/// text, folded ([`crate::redgate::signature`]). `charged`: the red would
/// be the branch's, now or on its next repeat. `proven`: the tests that
/// reruns saw fail with `id` and pass without it, minutes ago.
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
    charged: bool,
    sig: &str,
    proven: Option<&[String]>,
) -> Result<Option<String>> {
    let failed = match proven {
        _ if explained => Vec::new(),
        Some(tests) => tests.to_vec(),
        None => jobs::failed_of(repo, tree)?,
    };
    // A red with no error words matches any other at its step: not compared.
    let silent = sig
        .split_once('\n')
        .is_none_or(|(_, e)| e.trim().is_empty());
    let sig = if explained || silent { "" } else { sig };
    let paths: Vec<String> = git::ok(&repo.root, &["diff", "--name-only", main, tip])?
        .lines()
        .map(str::to_string)
        .collect();
    let before = kv(repo, LAST)?;
    // Older records hold one red, not a list.
    let mut recent: Vec<Value> = match &before {
        Value::Array(a) => a.clone(),
        Value::Object(_) => vec![before.clone()],
        _ => Vec::new(),
    };
    let me = json!({"issue": id, "tests": failed, "paths": paths, "sig": sig, "main": main});
    recent.push(me);
    let from = recent.len().saturating_sub(KEPT);
    set(repo, LAST, &Value::Array(recent[from..].to_vec()))?;
    let mut shared: Vec<String> = Vec::new();
    let mut same_sig = false;
    for prev in recent.iter().rev().skip(1).filter(|p| p["issue"] != id) {
        let prev_paths: Vec<String> =
            serde_json::from_value(prev["paths"].clone()).unwrap_or_default();
        for t in failed.iter().filter(|t| {
            prev["tests"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == *t))
                && !touches(t, &paths)
                && !touches(t, &prev_paths)
        }) {
            if !shared.contains(t) {
                shared.push(t.clone());
            }
        }
        // No failed test to compare: the same step failing the same way on
        // the same main.
        same_sig |= failed.is_empty()
            && !sig.is_empty()
            && prev["tests"].as_array().is_none_or(Vec::is_empty)
            && prev["sig"] == sig
            && prev["main"] == main;
    }
    let main_tree = tree_of(repo, main)?;
    let matched = !shared.is_empty() || same_sig;
    // What main failed when it was last asked: a red like it is asked again.
    let known = tried::like(repo, &main_tree, &failed, sig)?;
    let comparable = !failed.is_empty() || !sig.is_empty();
    let green = known::green(repo, &main_tree)?;
    if !matched
        && !(charged
            && comparable
            && (known || unproven(repo, &main_tree, green.as_deref(), &failed, &paths)?))
    {
        return Ok(None);
    }
    // Main gated green afresh lately at this commit, or red another way:
    // not gated again for every red that matches (a flaky test would cost a
    // full gate each).
    if proven::lately(repo, main, &main_tree, &failed, &paths)?
        || (!known && tried::lately(repo, &main_tree, &failed, &paths)?)
    {
        return Ok(None);
    }
    if let Some(why) = trouble::waits(repo, &main_tree)? {
        set(repo, LAST, &before)?;
        return Ok(Some(why));
    }
    // Only an unproven main asks: its failed tests alone, run on it, answer
    // in seconds what a whole gate would. A gate decides everything else.
    if !matched && !known && (proven.is_some() || probe::passes(repo, cfg, tree, main, &failed)?) {
        return Ok(None);
    }
    let green_before = green.is_some();
    // Earlier issues only decide that main is asked. Its answer is compared
    // with all this red failed.
    let red = match gate_main(repo, cfg, main, true, &failed)? {
        Ok(Some(red)) => red,
        Ok(None) => {
            proven::mark(repo, main, &failed)?;
            return Ok(None);
        }
        Err(why) => {
            // Main could not be gated yet: nobody is charged, and this red
            // is compared again once it can be.
            set(repo, LAST, &before)?;
            return Ok(Some(why));
        }
    };
    if let Some(what) = red.machine() {
        set(repo, LAST, &before)?;
        let n = trouble::count(repo, &main_tree)?;
        if green_before || n >= trouble::MOST {
            let how = crate::envhold::How::Machine {
                proven: green_before,
            };
            return crate::envhold::start(repo, id, tree, main, &what, &failed, how).map(Some);
        }
        return trouble::mark(repo, &main_tree, n, &what).map(Some);
    }
    trouble::clear(repo)?;
    if red.flake() || !red.same(&failed, sig) {
        // It proves nothing about this red.
        tried::mark(repo, &main_tree, &red, &failed)?;
        return Ok(None);
    }
    let both: Vec<String> = failed
        .iter()
        .filter(|t| red.tests.contains(t))
        .cloned()
        .collect();
    let what = if both.is_empty() {
        crate::output::line(sig.lines().next().unwrap_or(sig), 160)
    } else {
        both.join(", ")
    };
    if green.is_some_and(|g| known::speaks_for(&g, &both)) {
        // The same tree passed these before: the machine changed, not the code.
        let how = crate::envhold::How::SameWay;
        return crate::envhold::start(repo, id, tree, main, &what, &both, how).map(Some);
    }
    let tests = if red.tests.is_empty() {
        vec![what]
    } else {
        red.tests
    };
    file(ait, repo, cfg, Some(id), main, &tests).map(Some)
}

/// Main itself is red in `tests`: files the bug its fix is built from and
/// pauses integration for everything else. Returns why the rest waits.
pub fn file(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    met_by: Option<&str>,
    main: &str,
    tests: &[String],
) -> Result<String> {
    let bug_id = bug(ait, cfg, main, tests)?;
    set(
        repo,
        RED,
        &json!({"sha": main, "tests": tests, "bug": bug_id}),
    )?;
    events::append(
        repo,
        met_by,
        "main",
        "red",
        json!({"sha": main, "tests": tests, "bug": bug_id}),
    )?;
    Ok(why(&json!({"tests": tests, "bug": bug_id})))
}

/// The bug the fix of main is built from: an open one that names a failing
/// test, else a new one.
pub fn bug(ait: &Ait, cfg: &Config, main: &str, tests: &[String]) -> Result<String> {
    if let Some(id) = known::open_bug(ait, cfg, tests)? {
        return Ok(id);
    }
    let list = tests.join(", ");
    let cite: Vec<String> = tests
        .iter()
        .filter(|t| !t.contains(' ') && !t.starts_with("holdout"))
        .map(|t| format!("test:{t}"))
        .collect();
    let cite = if cite.is_empty() {
        String::new()
    } else {
        format!(
            " Cite {} as the proof, so the gate must run what failed.",
            cite.join(", ")
        )
    };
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
            "The gate fails on main ({}) itself: {list}. Integration waits until main is green.{cite}",
            &main[..main.len().min(10)]
        ),
        "--criteria",
        &format!("The gate passes on main ({list} pass)"),
        "--state",
        "ready",
    ])?;
    let bug_id = bug["issue"]["id"].as_str().unwrap_or("").to_string();
    if !bug_id.is_empty() {
        ait.note(&bug_id, ORIGIN)?;
    }
    Ok(bug_id)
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
    // A broken gate environment holds every gate but a known fix's.
    if let Some(held) = crate::envhold::check(ait, repo, cfg, main)? {
        return Ok(Some(held));
    }
    let Some(mut red) = current(repo)? else {
        return Ok(None);
    };
    if red["sha"] == main {
        return Ok(waits(why(&red), &red));
    }
    let tree = tree_of(repo, main)?;
    if let Some(trouble) = trouble::waits(repo, &tree)? {
        return Ok(waits(format!("{}; {trouble}", why(&red)), &red));
    }
    // After an answer that settled nothing, never the cached one; nor one
    // that did not run what was red.
    let n = trouble::count(repo, &tree)?;
    let was: Vec<String> = serde_json::from_value(red["tests"].clone()).unwrap_or_default();
    let told = known::green(repo, &tree)?.is_none_or(|g| known::speaks_for(&g, &was));
    let now: MainRed = match gate_main(repo, cfg, main, n > 1 || !told, &was)? {
        // No room to gate main yet: it stays red until it is gated.
        Err(_) => return Ok(waits(why(&red), &red)),
        Ok(None) => {
            trouble::clear(repo)?;
            set(repo, RED, &Value::Null)?;
            set(repo, LAST, &Value::Null)?;
            moot(ait, red["bug"].as_str().unwrap_or(""))?;
            events::append(repo, None, "main", "green", json!({"sha": main}))?;
            return Ok(None);
        }
        Ok(Some(now)) => now,
    };
    // A machine's red, or a known flake's, does not say that main's new
    // code is red: it is asked again. A flake that never passes is red.
    let unsettled = now
        .machine()
        .or_else(|| (now.flake() && n < trouble::MOST).then(|| now.tests.join(", ")));
    if let Some(what) = unsettled {
        if n >= trouble::MOST {
            let bug = red["bug"].as_str().unwrap_or("main").to_string();
            let how = crate::envhold::How::Machine { proven: false };
            let held = crate::envhold::start(repo, &bug, &tree, main, &what, &[], how)?;
            return Ok(Some((held, String::new())));
        }
        let trouble = trouble::mark(repo, &tree, n, &what)?;
        return Ok(waits(format!("{}; {trouble}", why(&red)), &red));
    }
    trouble::clear(repo)?;
    red["sha"] = json!(main);
    if !now.tests.is_empty() {
        red["tests"] = json!(now.tests);
    }
    set(repo, RED, &red)?;
    Ok(waits(why(&red), &red))
}

/// Main passes: the bug aiq filed for its red is dropped when it is still
/// open (main was fixed another way). A bug someone else filed stays.
pub fn moot(ait: &Ait, bug: &str) -> Result<()> {
    if bug.is_empty() {
        return Ok(());
    }
    let show = ait.show(bug)?;
    let ours = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|n| n["body"] == ORIGIN);
    if ours && !crate::ait::finished(&show["issue"]) {
        ait.state(bug, "dropped", "main is green again")?;
    }
    Ok(())
}

fn waits(why: String, red: &Value) -> Option<(String, String)> {
    Some((why, red["bug"].as_str().unwrap_or("").to_string()))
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
