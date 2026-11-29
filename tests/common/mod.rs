//! Shared helpers: a temporary repository under `target/tmp/` whose main
//! worktree plays the owner's checkout, the real `aiq` binary run against
//! it, and a timeout on every process.

#![allow(dead_code)]

use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const BIN: &str = env!("CARGO_BIN_EXE_aiq");
pub const TIMEOUT: Duration = Duration::from_secs(60);
static N: AtomicUsize = AtomicUsize::new(0);

pub struct Out {
    pub code: i32,
    pub json: Value,
    pub stdout: String,
    pub stderr: String,
}

/// Waits for `child` with a hard timeout; kills it and panics on timeout.
pub fn wait(mut child: Child) -> Out {
    let mut so = child.stdout.take();
    let mut se = child.stderr.take();
    let t1 = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = so.as_mut() {
            let _ = o.read_to_string(&mut s);
        }
        s
    });
    let t2 = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = se.as_mut() {
            let _ = o.read_to_string(&mut s);
        }
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if start.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("process timed out after {TIMEOUT:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let stdout = t1.join().unwrap();
    let stderr = t2.join().unwrap();
    let json = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    Out {
        code: status.code().unwrap_or(-1),
        json,
        stdout,
        stderr,
    }
}

/// Git identity and isolation from the machine's own git config.
fn git_env(c: &mut Command, home: &Path) {
    c.env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("HOME", home)
        .env("GIT_CEILING_DIRECTORIES", home)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("AIQ_CONFIG");
}

/// A temporary repository: `<dir>/game` is the main worktree (the owner's
/// checkout, on main), with one commit holding `a.txt` and `src/b.txt`.
pub struct T {
    pub dir: PathBuf,
    pub repo: PathBuf,
}

impl T {
    pub fn new(name: &str) -> T {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let dir = base.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("gitconfig"), "").unwrap();
        let repo = dir.join("game");
        std::fs::create_dir_all(&repo).unwrap();
        let t = T { dir, repo };
        t.git(&["init", "-q", "-b", "main"]);
        t.git(&["config", "core.autocrlf", "false"]);
        t.write("a.txt", "a\n");
        t.write("src/b.txt", "b\n");
        t.write(".gitignore", "*.log\nbin/\n");
        t.git(&["add", "-A"]);
        t.git(&["commit", "-q", "-m", "init"]);
        t
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.repo.join(rel)
    }

    pub fn write(&self, rel: &str, text: &str) {
        let p = self.path(rel);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(p, text).unwrap();
    }

    pub fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }

    /// Runs git in the owner's checkout; panics on failure; returns stdout.
    pub fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.repo, args)
    }

    pub fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let o = self.git_try(dir, args);
        assert_eq!(o.code, 0, "git {args:?} failed: {}", o.stderr);
        o.stdout.trim().to_string()
    }

    /// Runs git with the test identity and returns the result, success or not.
    pub fn git_try(&self, dir: &Path, args: &[&str]) -> Out {
        let mut c = Command::new("git");
        c.args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        git_env(&mut c, &self.dir);
        wait(c.spawn().unwrap())
    }

    pub fn main_sha(&self) -> String {
        self.git(&["rev-parse", "refs/heads/main"])
    }

    /// Makes a commit on a new branch from main (in a separate worktree, so
    /// the owner's checkout is untouched) and returns its sha.
    pub fn branch_commit(&self, branch: &str, files: &[(&str, &str)]) -> String {
        let wt = self.dir.join(format!("wt-{branch}"));
        let w = wt.to_string_lossy().to_string();
        self.git(&["worktree", "add", "-q", "-b", branch, &w, "main"]);
        for (rel, text) in files {
            let p = wt.join(rel);
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d).unwrap();
            }
            std::fs::write(p, text).unwrap();
        }
        self.git_in(&wt, &["add", "-A", "--force"]);
        self.git_in(&wt, &["commit", "-q", "-m", &format!("change on {branch}")]);
        let sha = self.git_in(&wt, &["rev-parse", "HEAD"]);
        self.git(&["worktree", "remove", "--force", &w]);
        sha
    }

    /// Runs `aiq <args> --json` from the owner's checkout.
    pub fn aiq(&self, args: &[&str]) -> Out {
        self.aiq_in(&self.repo, args)
    }

    pub fn aiq_in(&self, dir: &Path, args: &[&str]) -> Out {
        let mut c = Command::new(BIN);
        c.args(args)
            .arg("--json")
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        git_env(&mut c, &self.dir);
        wait(c.spawn().unwrap())
    }

    /// Short status of the owner's checkout, for "dirt is untouched" checks.
    pub fn porcelain(&self) -> String {
        self.git(&["status", "--porcelain=v1", "--untracked-files=all"])
    }
}

impl Drop for T {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}
