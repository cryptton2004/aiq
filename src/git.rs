//! Git through its command line (never a git library).

use crate::error::{AiqError, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The outcome of one git call.
#[derive(Clone)]
pub struct Run {
    pub ok: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Run {
    pub fn out(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_string()
    }
}

/// Runs `f` with this thread's read-only git calls answered once each
/// (crate::memo): one dashboard read asks the same things in several
/// places, and each git start costs tens of ms on Windows.
pub fn remembered<T>(f: impl FnOnce() -> T) -> T {
    crate::memo::git_scope(f)
}

/// Calls that only read the repository. `status` is left out: it is how
/// aiq asks what the owner has changed in a checkout, which a person can
/// change at any moment.
fn reads(args: &[&str]) -> bool {
    match args.first() {
        Some(
            &("rev-parse" | "for-each-ref" | "show" | "log" | "ls-files" | "ls-tree" | "cat-file"
            | "rev-list" | "merge-base"),
        ) => true,
        Some(&"diff") => !args.iter().any(|a| a.starts_with("--output")),
        Some(&"worktree") => args.get(1) == Some(&"list"),
        // `symbolic-ref [-q] [--short] <name>` reads; with a target it writes.
        Some(&"symbolic-ref") => {
            !args.iter().any(|a| matches!(*a, "-d" | "--delete"))
                && args[1..].iter().filter(|a| !a.starts_with('-')).count() == 1
        }
        _ => false,
    }
}

/// Runs `git <args>` in `dir`. A git that cannot start is an error; a git
/// that exits non-zero is returned with `ok = false`. Inside a memo scope
/// a read asked again is answered from memory, and any other call forgets
/// what was read (crate::memo).
pub fn run(dir: &Path, args: &[&str]) -> Result<Run> {
    if !reads(args) {
        crate::memo::forget_git();
        let _one = changes_worktrees(args).then(|| worktrees_lock(dir));
        return start(dir, args);
    }
    if let Some(r) = crate::memo::git_get(dir, args) {
        return Ok(r);
    }
    let r = start(dir, args)?;
    crate::memo::git_put(dir, args, &r);
    Ok(r)
}

fn changes_worktrees(args: &[&str]) -> bool {
    args.first() == Some(&"worktree") && matches!(args.get(1), Some(&("add" | "remove" | "prune")))
}

/// One change of a repository's worktrees at a time, over all aiq processes:
/// git reads and tidies every worktree's record while another git may be
/// half-way through writing one, and either then fails. `None` (the change
/// goes on unlocked) when the lock cannot be had within [`LOCK_WAIT`].
fn worktrees_lock(dir: &Path) -> Option<std::fs::File> {
    let common = start(dir, &["rev-parse", "--git-common-dir"]).ok()?;
    let state = abs(dir, &common.out()).join("aiq");
    if !common.ok || std::fs::create_dir_all(&state).is_err() {
        return None;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.join("worktrees.lock"))
        .ok()?;
    let t = std::time::Instant::now();
    while let Err(e) = file.try_lock() {
        if matches!(e, std::fs::TryLockError::Error(_)) || t.elapsed() > LOCK_WAIT {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Some(file)
}

/// Adding a worktree checks a whole project out: minutes at most.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

fn start(dir: &Path, args: &[&str]) -> Result<Run> {
    let t = std::time::Instant::now();
    let r = start_now(dir, args, &[]);
    crate::steps::spawned("git", t);
    r
}

fn start_now(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<Run> {
    let out = Command::new("git")
        .arg("-c")
        .arg("core.quotepath=off")
        // Git for Windows stops at 260 characters without this: a task
        // worktree deep in a large project's assets was kept, "Filename too long"
        // (APP-7-05). Other gits ignore it.
        .arg("-c")
        .arg("core.longpaths=true")
        .args(args)
        .current_dir(dir)
        // Inherited from a hook or another git, these would point git at
        // some other repository than `dir`.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| AiqError::git(format!("could not run git: {e}")))?;
    Ok(Run {
        ok: out.status.success(),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

/// Runs git and requires success; returns trimmed stdout.
pub fn ok(dir: &Path, args: &[&str]) -> Result<String> {
    said(args, run(dir, args)?)
}

/// [`ok`] for a write, with these variables set.
pub fn ok_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String> {
    crate::memo::forget_git();
    said(args, start_now(dir, args, env)?)
}

fn said(args: &[&str], r: Run) -> Result<String> {
    if !r.ok {
        return Err(AiqError::git(format!(
            "git {} failed: {}",
            args.join(" "),
            r.stderr
        )));
    }
    Ok(r.out())
}

/// Splits NUL-separated git output into strings.
pub fn split_z(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect()
}

/// The full sha of `rev` as a commit, or `None` when it does not resolve.
pub fn commit(dir: &Path, rev: &str) -> Result<Option<String>> {
    let spec = format!("{rev}^{{commit}}");
    let r = run(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
    )?;
    Ok(if r.ok { Some(r.out()) } else { None })
}

/// True when `a` is an ancestor of (or equal to) `b`.
pub fn is_ancestor(dir: &Path, a: &str, b: &str) -> Result<bool> {
    let r = run(dir, &["merge-base", "--is-ancestor", a, b])?;
    if r.ok {
        return Ok(true);
    }
    if r.stderr.is_empty() {
        return Ok(false);
    }
    Err(AiqError::git(format!(
        "git merge-base failed: {}",
        r.stderr
    )))
}

pub fn subject(dir: &Path, sha: &str) -> Result<String> {
    ok(dir, &["log", "-1", "--format=%s", sha])
}

/// Absolute path from git output that may be relative to `dir`.
pub fn abs(dir: &Path, p: &str) -> PathBuf {
    let pb = PathBuf::from(p);
    if pb.is_absolute() { pb } else { dir.join(pb) }
}

/// One entry of `git worktree list --porcelain`.
#[derive(Debug, Clone)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: String,
    /// `refs/heads/...` when a branch is checked out, else `None` (detached).
    pub branch: Option<String>,
    pub bare: bool,
}

pub fn worktrees(dir: &Path) -> Result<Vec<Worktree>> {
    let r = run(dir, &["worktree", "list", "--porcelain", "-z"])?;
    if !r.ok {
        return Err(AiqError::git(format!(
            "git worktree list failed: {}",
            r.stderr
        )));
    }
    let mut list = Vec::new();
    let mut cur: Option<Worktree> = None;
    for field in split_z(&r.stdout)
        .into_iter()
        .chain(std::iter::once(String::new()))
    {
        if let Some(p) = field.strip_prefix("worktree ") {
            if let Some(w) = cur.take() {
                list.push(w);
            }
            cur = Some(Worktree {
                path: PathBuf::from(p),
                head: String::new(),
                branch: None,
                bare: false,
            });
        } else if let Some(w) = cur.as_mut() {
            if let Some(h) = field.strip_prefix("HEAD ") {
                w.head = h.to_string();
            } else if let Some(b) = field.strip_prefix("branch ") {
                w.branch = Some(b.to_string());
            } else if field == "bare" {
                w.bare = true;
            }
        }
    }
    if let Some(w) = cur {
        list.push(w);
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_z_drops_empty_fields() {
        assert_eq!(
            split_z(b"a\0b c\0\0"),
            vec!["a".to_string(), "b c".to_string()]
        );
    }

    #[test]
    fn a_worktree_with_paths_over_260_characters_is_removed() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-longpath-{}", std::process::id()));
        let repo = dir.join("r");
        std::fs::create_dir_all(&repo).unwrap();
        let g = |args: &[&str]| {
            let r = run(&repo, args).unwrap();
            assert!(r.ok, "git {args:?}: {}", r.stderr);
        };
        g(&["init", "-q"]);
        g(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "--no-gpg-sign",
            "-m",
            "start",
        ]);
        let wt = dir.join("wt");
        let w = wt.to_string_lossy().to_string();
        g(&["worktree", "add", "-q", "--detach", &w]);
        // A build leaves deep output in the worktree (a large project's assets).
        let mut deep = wt.clone();
        for i in 0..12 {
            deep.push(format!("a-rather-long-folder-name-{i:02}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        let file = deep.join("output.bin");
        std::fs::write(&file, b"x").unwrap();
        assert!(file.to_string_lossy().len() > 300);
        g(&["worktree", "remove", "--force", &w]);
        assert!(!wt.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod worktree_tests {
    use super::*;

    #[test]
    fn worktrees_made_and_removed_at_the_same_time_all_succeed() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-worktrees-{}", std::process::id()));
        let repo = dir.join("r");
        std::fs::create_dir_all(&repo).unwrap();
        ok(&repo, &["init", "-q"]).unwrap();
        let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
        let commit = ["commit", "-q", "--allow-empty", "--no-gpg-sign", "-m", "x"];
        ok(&repo, &[&who[..], &commit[..]].concat()).unwrap();
        std::thread::scope(|s| {
            for n in 0..6 {
                let (repo, w) = (&repo, dir.join(format!("w{n}")));
                s.spawn(move || {
                    let w = w.to_string_lossy().to_string();
                    for _ in 0..15 {
                        ok(repo, &["worktree", "add", "-q", "--detach", &w]).unwrap();
                        ok(repo, &["worktree", "remove", "--force", &w]).unwrap();
                        ok(repo, &["worktree", "prune"]).unwrap();
                    }
                });
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod memo_tests {
    use super::*;

    #[test]
    fn reads_are_kept_within_a_read_and_forgotten_after_a_write() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let args = ["rev-parse", "--is-bare-repository"];
        let kept = || crate::memo::git_get(dir, &args).is_some();
        run(dir, &args).unwrap();
        assert!(!kept(), "nothing is kept outside a scope");
        remembered(|| {
            let a = run(dir, &args).unwrap();
            assert!(kept(), "the next answer comes from memory");
            let b = run(dir, &args).unwrap();
            assert_eq!(a.stdout, b.stdout);
            // `git var` is not a read the memo knows: it forgets them all.
            run(dir, &["var", "GIT_EDITOR"]).unwrap();
            assert!(!kept());
            run(dir, &args).unwrap();
        });
        remembered(|| assert!(!kept(), "the scope ends with f"));
        assert!(reads(&["worktree", "list"]) && !reads(&["worktree", "add"]));
        assert!(reads(&["merge-base", "--is-ancestor"]) && reads(&["diff", "--quiet"]));
        assert!(!reads(&["diff", "--output=x"]) && reads(&["symbolic-ref", "-q", "HEAD"]));
        assert!(!reads(&["symbolic-ref", "HEAD", "refs/heads/x"]));
        assert!(!reads(&["symbolic-ref", "--delete", "HEAD"]));
        assert!(!reads(&["status"]) && !reads(&["fetch"]));
    }
}
