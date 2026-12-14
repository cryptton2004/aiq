//! Git through its command line (never a git library).

use crate::error::{AiqError, Result};
use std::cell::RefCell;
use std::collections::HashMap;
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

type Memo = HashMap<(PathBuf, Vec<String>), Run>;

thread_local! {
    /// Inside [`remembered`]: the answers of read-only git calls so far.
    static MEMO: RefCell<Option<Memo>> = const { RefCell::new(None) };
}

/// Runs `f` with this thread's read-only git calls answered once each:
/// one dashboard read asks the same things in several places, and each
/// git start costs tens of ms on Windows. Any other git call forgets them.
pub fn remembered<T>(f: impl FnOnce() -> T) -> T {
    if MEMO.with(|m| m.borrow().is_some()) {
        return f();
    }
    struct Forget;
    impl Drop for Forget {
        fn drop(&mut self) {
            MEMO.with(|m| *m.borrow_mut() = None);
        }
    }
    MEMO.with(|m| *m.borrow_mut() = Some(HashMap::new()));
    let _forget = Forget;
    f()
}

/// Calls that only read the repository.
fn reads(args: &[&str]) -> bool {
    match args.first() {
        Some(&("rev-parse" | "for-each-ref" | "show" | "log" | "ls-files")) => true,
        Some(&"worktree") => args.get(1) == Some(&"list"),
        _ => false,
    }
}

/// Runs `git <args>` in `dir`. A git that cannot start is an error; a git
/// that exits non-zero is returned with `ok = false`.
pub fn run(dir: &Path, args: &[&str]) -> Result<Run> {
    if MEMO.with(|m| m.borrow().is_none()) {
        return start(dir, args);
    }
    let key = (
        dir.to_path_buf(),
        args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
    );
    if !reads(args) {
        MEMO.with(|m| m.borrow_mut().as_mut().map(HashMap::clear));
        return start(dir, args);
    }
    if let Some(r) = MEMO.with(|m| m.borrow().as_ref().and_then(|m| m.get(&key).cloned())) {
        return Ok(r);
    }
    let r = start(dir, args)?;
    MEMO.with(|m| {
        if let Some(m) = m.borrow_mut().as_mut() {
            m.insert(key, r.clone());
        }
    });
    Ok(r)
}

fn start(dir: &Path, args: &[&str]) -> Result<Run> {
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
    let r = run(dir, args)?;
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
mod memo_tests {
    use super::*;

    fn kept() -> usize {
        MEMO.with(|m| m.borrow().as_ref().map_or(0, HashMap::len))
    }

    #[test]
    fn reads_are_kept_within_a_read_and_forgotten_after_a_write() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let args = ["rev-parse", "--is-bare-repository"];
        run(dir, &args).unwrap();
        assert_eq!(kept(), 0, "nothing is kept outside a scope");
        remembered(|| {
            let a = run(dir, &args).unwrap();
            let b = run(dir, &args).unwrap();
            assert_eq!(a.stdout, b.stdout);
            assert_eq!(kept(), 1, "the second answer came from memory");
            // `git var` is not a read the memo knows: it forgets them all.
            run(dir, &["var", "GIT_EDITOR"]).unwrap();
            assert_eq!(kept(), 0);
        });
        assert!(MEMO.with(|m| m.borrow().is_none()), "the scope ends with f");
        assert!(reads(&["worktree", "list"]) && !reads(&["worktree", "add"]));
        assert!(!reads(&["status"]) && !reads(&["fetch"]));
    }
}
