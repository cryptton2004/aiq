//! Main red (design §4 "Flakes", §6 dispatch item 3). When a single-issue
//! gate fails the same way as a recent one of a different issue (the same
//! test outside both changes, or, with no failed test, the same failing
//! step and error text on the same main), aiq gates main's own tree,
//! never from the cache. A red that would be charged while main's tree has
//! no green gate (someone else moved main) asks the same of main at once
//! ([`unproven`]). If main is red:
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
use crate::db::{self, Db};
use crate::error::Result;
use crate::events;
use crate::redgate::Class;
use crate::{git, jobs};
use rusqlite::params;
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

/// Main's tree.
pub fn tree_of(repo: &Repo, main: &str) -> Result<String> {
    Ok(
        git::ok(&repo.root, &["rev-parse", &format!("{main}^{{tree}}")])?
            .trim()
            .to_string(),
    )
}

/// Whether main's tree has a full green gate on record.
fn was_green(repo: &Repo, tree: &str) -> Result<bool> {
    let c = db::open()?;
    Ok(db::gate_get(&c, &repo.project, tree)?.is_some_and(|g| g.result == "green"))
}

/// Gates main's own tree (afresh when `fresh`, citing `cited`, the tests
/// in question); returns its failed tests when it is red, or `Err(why)`
/// when the gate must wait for memory headroom (main's state is then not
/// known: no bug is filed).
pub fn gate_main(
    repo: &Repo,
    cfg: &Config,
    main: &str,
    fresh: bool,
    cited: &[String],
) -> Result<std::result::Result<Option<MainRed>, String>> {
    let tree = tree_of(repo, main)?;
    let t = jobs::Tree {
        id: "main",
        members: &[],
        main,
        tip: main,
        tree: &tree,
        merge: main,
        cited,
        scope: jobs::Scope::Full,
        fresh,
    };
    Ok(match jobs::gate_tree(repo, cfg, &t)? {
        jobs::Outcome::Green { .. } => Ok(None),
        jobs::Outcome::Waiting(why) => Err(why),
        // The gate did not run: main's state is not known.
        jobs::Outcome::EvidenceFailed(why) => Err(why),
        jobs::Outcome::Red {
            diag,
            failed,
            class,
            ..
        } => Ok(Some(MainRed {
            tests: failed,
            sig: crate::batch::red_sig(&diag),
            class,
        })),
    })
}

/// Main's own red: its failed tests, its step and error text folded, and
/// whose fault it was.
pub struct MainRed {
    pub tests: Vec<String>,
    sig: String,
    pub class: Class,
}

impl MainRed {
    /// Whether it is the red a branch met: a test in common, or, when
    /// neither names a test, the same step and error text.
    fn same(&self, failed: &[String], sig: &str) -> bool {
        failed.iter().any(|t| self.tests.contains(t))
            || (failed.is_empty() && self.tests.is_empty() && !sig.is_empty() && self.sig == sig)
    }

    /// What failed, for people: its tests, else its step and first error.
    pub fn names(&self) -> Vec<String> {
        if self.tests.is_empty() {
            vec![crate::output::line(&self.sig.replace('\n', ": "), 160)]
        } else {
            self.tests.clone()
        }
    }

    /// The machine failed, so the red says nothing about main's code.
    pub fn machine(&self) -> bool {
        matches!(
            self.class,
            Class::Environment(_) | Class::Hung | Class::TimedOut(_) | Class::Others(_)
        )
    }
}

/// kv `{tree, at}`: the main tree that was last red in another way than the
/// red it was gated for. A first red never gates it again; a second issue's
/// matching red does after [`PROVEN_MS`].
const TRIED: &str = "main_tried";
/// kv `{tree, at, why}`: main's gate hit machine trouble. Reds that would
/// ask main again wait [`MACHINE_MS`] first.
const TROUBLE: &str = "main_trouble";
const MACHINE_MS: i64 = 15 * 60_000;

/// Whether kv `v` is about `tree` and younger than `ms`.
fn fresh(v: &Value, tree: &str, ms: i64) -> bool {
    v["tree"] == tree
        && v["at"]
            .as_i64()
            .is_some_and(|at| crate::events::now_i64() - at < ms)
}

/// Whether main's tree was never seen green though aiq has published: aiq
/// publishes only gated trees, so someone else moved main and may have
/// broken it.
fn unproven(repo: &Repo, tree: &str) -> Result<bool> {
    if kv(repo, TRIED)?["tree"] == tree || was_green(repo, tree)? || jobs::any_green(repo, tree)? {
        return Ok(false);
    }
    let c = db::open()?;
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE project = ?1
         AND kind = 'publish' AND to_state = 'published')",
        params![repo.project],
        |r| r.get(0),
    )
    .db()
}

/// Recent single-issue reds kept for comparing (newest last).
const KEPT: usize = 6;

/// The kv key of main's last fresh green gate (`{main, at}`), trusted for
/// [`PROVEN_MS`].
const PROVEN: &str = "main_proven_green";
const PROVEN_MS: i64 = 2 * 3_600_000;

/// After a red gate of `id` alone: `Some(reason)` when main itself is red,
/// or the gate's environment is, so `id` must not be charged. A red whose
/// failure names a file the change touched (`explained`) is the branch's:
/// it is never compared with another (two branches each adding a file a
/// tree-wide test refuses, 2026-12-07). `sig` is the red's step and error
/// text, folded ([`crate::redgate::signature`]). `charged`: the red would
/// be the branch's, now or on its next repeat.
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
) -> Result<Option<String>> {
    let failed = if explained {
        Vec::new()
    } else {
        jobs::failed_of(repo, tree)?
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
    if !matched {
        // Nothing to compare: main is asked only when it was never proven.
        let comparable = !failed.is_empty() || !sig.is_empty();
        if !charged || !comparable || !unproven(repo, &main_tree)? {
            return Ok(None);
        }
        shared = failed.clone();
    }
    // Main gated green afresh lately at this commit: not gated again for
    // every red that matches (a flaky test would cost a full gate each).
    let proven = kv(repo, PROVEN)?;
    if proven["main"] == main
        && proven["at"]
            .as_i64()
            .is_some_and(|at| crate::events::now_i64() - at < PROVEN_MS)
    {
        return Ok(None);
    }
    if fresh(&kv(repo, TRIED)?, &main_tree, PROVEN_MS) {
        return Ok(None);
    }
    let trouble = kv(repo, TROUBLE)?;
    if fresh(&trouble, &main_tree, MACHINE_MS) {
        set(repo, LAST, &before)?;
        return Ok(Some(trouble["why"].as_str().unwrap_or("").to_string()));
    }
    let green_before = was_green(repo, &main_tree)?;
    let tests = match gate_main(repo, cfg, main, true, &shared)? {
        // The machine failed on a tree never seen green: main may be fine,
        // so there is no bug to file and nobody to charge yet.
        Ok(Some(red)) if red.machine() && !green_before => {
            let why = format!(
                "main was gated to see whether this red is its own, and that gate hit machine \
                 trouble ({}); not charged; main is gated again in {} min",
                crate::redgate::class_name(&red.class),
                MACHINE_MS / 60_000
            );
            let at = crate::events::now_i64();
            set(
                repo,
                TROUBLE,
                &json!({"tree": main_tree, "at": at, "why": why}),
            )?;
            set(repo, LAST, &before)?;
            return Ok(Some(why));
        }
        // Red another way, or only a known flake: that proves nothing about
        // this red.
        Ok(Some(red))
            if !red.machine()
                && (matches!(red.class, Class::Flake(..)) || !red.same(&shared, sig)) =>
        {
            let at = crate::events::now_i64();
            set(repo, TRIED, &json!({"tree": main_tree, "at": at}))?;
            return Ok(None);
        }
        Ok(Some(red)) => red.tests,
        Ok(None) => {
            let at = crate::events::now_i64();
            set(repo, PROVEN, &json!({"main": main, "at": at}))?;
            return Ok(None);
        }
        Err(why) => {
            // Main could not be gated yet: nobody is charged, and this red
            // is compared again once it can be.
            set(repo, LAST, &before)?;
            return Ok(Some(why));
        }
    };
    let what = if shared.is_empty() {
        crate::output::line(sig.lines().next().unwrap_or(sig), 160)
    } else {
        shared.join(", ")
    };
    if green_before {
        // The same tree passed before: the machine changed, not the code.
        return crate::envhold::start(repo, id, tree, main, &what, &shared).map(Some);
    }
    let tests = match (tests.is_empty(), shared.is_empty()) {
        (false, _) => tests,
        (true, false) => shared,
        (true, true) => vec![what],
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
        met_by,
        "main",
        "red",
        json!({"sha": main, "tests": tests, "bug": bug_id}),
    )?;
    Ok(why(&json!({"tests": tests, "bug": bug_id})))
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
    // A broken gate environment holds every gate, fixes too.
    if let Some(why) = crate::envhold::check(ait, repo, cfg, main)? {
        return Ok(Some((why, String::new())));
    }
    let Some(mut red) = current(repo)? else {
        return Ok(None);
    };
    if red["sha"] != main {
        match gate_main(repo, cfg, main, false, &[])? {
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
            Ok(Some(MainRed { tests, .. })) => {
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
