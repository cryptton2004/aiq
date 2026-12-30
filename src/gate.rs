//! The candidate an integration gates, and the gate run itself.
//!
//! The candidate is the merge aiq will publish: the task tip merged with
//! main by `git merge-tree` (no checkout, no change to the task branch),
//! committed with `git commit-tree` as `Merge <ID>: <title>` with main as
//! its first parent. The gate runs on exactly that commit in the gate
//! worktree, so main only ever receives a tree gated as published.
//!
//! The gate contract (design §4): the config's `gate` command, run from the
//! gate worktree; exit 0 means green. `GATE_RESULTS_DIR` names a fresh
//! folder where the gate writes `passed-tests.txt` (and, if it can,
//! `failed-tests.txt`), one key per line. `GATE_CITED_TESTS` lists the tests
//! the criteria cite, space-separated, so the gate never skips them.
//!
//! A gate whose processes all use no CPU for `gate_hang_minutes` (10; 0 is
//! off) is hung: aiq stops it and writes [`HUNG`] at the end of its log,
//! and integration gates it again without charging its issues.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::events::now_ms;
use crate::{git, proc};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub enum Candidate {
    Tree(String),
    /// The paths that conflict with main.
    Conflict(Vec<String>),
}

/// The tree of `tip` merged with `main`.
pub fn candidate(root: &Path, main: &str, tip: &str) -> Result<Candidate> {
    if git::is_ancestor(root, main, tip)? {
        return Ok(Candidate::Tree(git::ok(
            root,
            &["rev-parse", &format!("{tip}^{{tree}}")],
        )?));
    }
    let r = git::run(
        root,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            main,
            tip,
        ],
    )?;
    let text = String::from_utf8_lossy(&r.stdout).to_string();
    let mut lines = text.lines();
    let tree = lines.next().unwrap_or("").trim().to_string();
    if r.ok && !tree.is_empty() {
        return Ok(Candidate::Tree(tree));
    }
    if !tree.is_empty() && r.stderr.is_empty() {
        let paths: Vec<String> = lines
            .take_while(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        return Ok(Candidate::Conflict(paths));
    }
    Err(AiqError::git(format!(
        "git merge-tree failed (it needs git 2.38 or later): {}",
        r.stderr
    )))
}

/// Commits `tree` with parents main and the task tip.
pub fn commit(root: &Path, tree: &str, main: &str, tip: &str, msg: [&str; 3]) -> Result<String> {
    let sha = git::ok(
        root,
        &[
            "commit-tree",
            tree,
            "-p",
            main,
            "-p",
            tip,
            "-m",
            msg[0],
            "-m",
            msg[1],
            "-m",
            msg[2],
        ],
    )?;
    if sha.len() < 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AiqError::git(format!("git commit-tree printed '{sha}'")));
    }
    Ok(sha)
}

/// The gate worktree, checked to be one of the repository's worktrees with
/// nothing of an interrupted gate still running in it.
pub fn worktree(repo: &Repo, cfg: &Config) -> Result<PathBuf> {
    let gate = repo.gate_worktree(cfg);
    let want = std::fs::canonicalize(&gate).ok();
    let found = want.is_some()
        && git::worktrees(&repo.root)?
            .iter()
            .any(|w| std::fs::canonicalize(&w.path).ok() == want);
    if !found {
        return Err(
            AiqError::config(format!("the gate worktree {} is missing", gate.display()))
                .next("aiq install"),
        );
    }
    crate::lease::free(&gate)?;
    Ok(gate)
}

/// A folder for one integration attempt's logs and results.
pub fn run_dir(repo: &Repo, id: &str) -> Result<PathBuf> {
    let d = repo
        .state_dir()?
        .join("runs")
        .join(format!("{:020}-{id}", now_ms()));
    std::fs::create_dir_all(d.join("results"))?;
    Ok(d)
}

/// Puts the gate worktree on `commit`, discarding what a previous gate left
/// (ignored build output is kept, so builds stay incremental).
pub fn checkout(gate: &Path, commit: &str) -> Result<()> {
    git::ok(
        gate,
        &["checkout", "--detach", "--force", "--quiet", commit],
    )?;
    git::ok(gate, &["clean", "-ffd", "--quiet"])?;
    Ok(())
}

/// The line aiq ends a hung gate's log with.
pub const HUNG: &str = "aiq: the gate hung";

pub struct Ran {
    /// `None` when aiq stopped it (at the timeout, or hung).
    pub code: Option<i32>,
    /// aiq stopped it because it used no CPU for `gate_hang_minutes`.
    pub hung: bool,
    pub seconds: u64,
    pub log: PathBuf,
    /// The gate's steps and their times (crate::gate_steps); `Null` for
    /// another command, or a gate that names none.
    pub steps: serde_json::Value,
    pub passed: Vec<String>,
    pub failed: Vec<String>,
    /// `test-times.txt`: each test's seconds, as the gate reported them.
    pub times: Vec<(String, f64)>,
    /// `flaky-tests.txt`: tests that failed and then passed on the gate's
    /// own retry, as the gate reported them.
    pub retried: Vec<String>,
}

/// The optional per-test times file a gate may write in `GATE_RESULTS_DIR`.
pub const TIMES: &str = "test-times.txt";

/// Passed, failed, timed and retried tests (see [`results`]).
pub type Results = (Vec<String>, Vec<String>, Vec<(String, f64)>, Vec<String>);

/// The optional file of tests the gate retried itself and that passed.
pub const RETRIED: &str = "flaky-tests.txt";
/// Optional: the gate's word that the machine failed, not the change
/// (first line: why). A red with it is not charged.
pub const ENVIRONMENT: &str = "environment.txt";

/// The results a finished gate step left in `results`: passed, failed and
/// timed tests, and those the gate's own retry passed. Read the same way
/// for a gate run here and on an agent.
pub fn results(results: &Path) -> Results {
    let text = |f: &str| std::fs::read_to_string(results.join(f)).unwrap_or_default();
    let read = |f: &str| -> Vec<String> {
        text(f)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    };
    (
        read("passed-tests.txt"),
        read("failed-tests.txt"),
        parse_times(&text(TIMES)),
        {
            // Each test once per run.
            let mut r = read(RETRIED);
            let mut seen = std::collections::HashSet::new();
            r.retain(|t| seen.insert(t.clone()));
            r
        },
    )
}

/// `<key><TAB><seconds>` lines. A line with no tab, an empty or overlong
/// key, or a time that is not a finite number of zero or more is skipped;
/// a key named twice keeps its longest time.
pub fn parse_times(text: &str) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    let mut at: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for l in text.lines() {
        let Some((k, v)) = l.trim_end_matches('\r').rsplit_once('\t') else {
            continue;
        };
        let k = k.trim();
        let Ok(secs) = v.trim().parse::<f64>() else {
            continue;
        };
        if k.is_empty() || k.chars().count() > 200 || !secs.is_finite() || secs < 0.0 {
            continue;
        }
        match at.get(k) {
            Some(&i) => out[i].1 = out[i].1.max(secs),
            None => {
                at.insert(k.to_string(), out.len());
                out.push((k.to_string(), secs));
            }
        }
    }
    out
}

/// Runs the config command `key` (`gate` or `evidence_check`) in the gate
/// worktree. `None` when the key is not set. `AIT_EXE` is the project's
/// configured ait ([`crate::ait::program`]), so a gate step that calls ait
/// never runs another copy without the project's ait config (such a copy
/// knows no done baseline and calls every old issue unmerged).
pub fn run(
    repo: &Repo,
    cfg: &Config,
    key: &str,
    gate: &Path,
    dir: &Path,
    env: &[(&str, String)],
    on_spawn: &mut dyn FnMut(u32) -> Result<()>,
) -> Result<Option<Ran>> {
    let Some(line) = cfg.values.get(key) else {
        return Ok(None);
    };
    let words = proc::split(line)?;
    let results = dir.join("results");
    // The evidence check shares this folder: only this step's times count.
    let _ = std::fs::remove_file(results.join(TIMES));
    let _ = std::fs::remove_file(results.join(RETRIED));
    let _ = std::fs::remove_file(results.join(ENVIRONMENT));
    let mut c = crate::proc::cpu::gate(&words, gate, &cfg.get("worker_env_drop", ""))?;
    c.env("GATE_RESULTS_DIR", &results);
    if let Some(ait) = crate::ait::program(repo, cfg) {
        c.env("AIT_EXE", ait);
    }
    for (k, v) in env {
        c.env(k, v);
    }
    let minutes = cfg.num("gate_timeout_minutes")?;
    let log = dir.join(format!("{key}.log"));
    let hang = cfg.num("gate_hang_minutes")?;
    let idle =
        (hang > 0).then(|| Duration::from_millis(hang.saturating_mul(crate::worker::minute_ms())));
    let mut tail = crate::gate_steps::Tail::new(&log);
    let steps = key == "gate";
    let ended = crate::lease::run(
        c,
        gate,
        &log,
        Duration::from_millis(minutes.saturating_mul(crate::worker::minute_ms())),
        idle,
        on_spawn,
        &mut || {
            if steps {
                tail.look(false);
            }
        },
    )?;
    let steps = if steps {
        tail.look(true);
        let v = tail.steps.value(ended.seconds);
        // Lost, only the page misses them: the gate's result stands.
        let _ = std::fs::write(crate::gate_steps::file(dir), v.to_string());
        v
    } else {
        serde_json::Value::Null
    };
    if ended.hung {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log)?;
        writeln!(
            f,
            "\n{HUNG}: no CPU use for {hang} minutes, so aiq stopped it"
        )?;
    }
    let (passed, failed, times, retried) = self::results(&results);
    Ok(Some(Ran {
        code: ended.code,
        hung: ended.hung,
        seconds: ended.seconds,
        passed,
        failed,
        times,
        retried,
        log,
        steps,
    }))
}

/// `gate red: 2 failed: A, B (exit 1)`, naming at most five tests.
pub fn red_text_of(code: Option<i32>, failed: &[String], minutes: u64) -> String {
    let how = match code {
        Some(c) => format!("exit {c}"),
        None => format!("stopped after {minutes} minutes"),
    };
    if failed.is_empty() {
        return format!("gate red ({how})");
    }
    let mut names = failed
        .iter()
        .take(5)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if failed.len() > 5 {
        names.push_str(&format!(" and {} more", failed.len() - 5));
    }
    format!("gate red: {} failed: {names} ({how})", failed.len())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_gates_own_retried_tests_are_read() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-retried-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("passed-tests.txt"), "A.One\nB.Two\n").unwrap();
        std::fs::write(dir.join(super::RETRIED), "B.Two\r\n\n").unwrap();
        let (passed, failed, times, retried) = super::results(&dir);
        assert_eq!(passed, vec!["A.One", "B.Two"]);
        assert!(failed.is_empty() && times.is_empty());
        assert_eq!(retried, vec!["B.Two"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
