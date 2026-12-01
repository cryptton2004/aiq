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
        .env("AIQ_HOME", home.join("aiqhome"))
        .env_remove("AIQ_FAULT")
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
        wait(self.aiq_cmd(dir, args, &[]).spawn().unwrap())
    }

    /// `aiq <args> --config <dir>/aiq.cfg --json` with extra environment.
    pub fn aiq_env(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        let c = self.cfg().to_string_lossy().to_string();
        let mut a: Vec<&str> = args.to_vec();
        a.extend(["--config", &c]);
        wait(self.aiq_cmd(&self.repo, &a, env).spawn().unwrap())
    }

    /// The aiq command, not started (for tests that start it themselves).
    pub fn aiq_cmd(&self, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Command {
        self.exe_cmd(Path::new(BIN), dir, args, env)
    }

    /// The same, for a copy of aiq at `exe` (the update tests swap copies).
    pub fn exe_cmd(&self, exe: &Path, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut c = Command::new(exe);
        c.args(args)
            .arg("--json")
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        git_env(&mut c, &self.dir);
        for (k, v) in env {
            c.env(k, v);
        }
        c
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

/// The real ait binary the integration scenarios drive (built from the
/// owner's issue-tracker). The scenarios cannot run without it.
pub fn ait_exe() -> String {
    match std::env::var("AIT_EXE") {
        Ok(v) if !v.trim().is_empty() => v,
        _ => panic!(
            "set AIT_EXE to the ait binary (issue-tracker's target/release/ait) to run these scenarios"
        ),
    }
}

/// The scripted gate (examples/testgate.rs).
pub fn testgate() -> PathBuf {
    example("testgate")
}

/// The scripted engine (examples/testengine.rs).
pub fn testengine() -> PathBuf {
    example("testengine")
}

/// An example program, built once per test binary. `cargo build --examples
/// --message-format=json` names each executable: newer cargo (1.100) no
/// longer copies test-built examples to `target/<profile>/examples`.
fn example(name: &str) -> PathBuf {
    static BUILT: std::sync::OnceLock<Vec<(String, PathBuf)>> = std::sync::OnceLock::new();
    let built = BUILT.get_or_init(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let out = Command::new(cargo)
            .args(["build", "--examples", "--message-format=json"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .stderr(Stdio::inherit())
            .output()
            .expect("cargo build --examples runs");
        assert!(out.status.success(), "cargo build --examples failed");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["reason"] == "compiler-artifact")
            .filter_map(|v| {
                let exe = v["executable"].as_str()?;
                Some((
                    v["target"]["name"].as_str()?.to_string(),
                    PathBuf::from(exe),
                ))
            })
            .collect()
    });
    built
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, p)| p.clone())
        .unwrap_or_else(|| panic!("cargo built no example named {name}"))
}

impl T {
    /// A ready issue with one criterion per line of `criteria`.
    pub fn ready(&self, title: &str, criteria: &str) -> String {
        let id = self.ait_ok(&["add", "CORE", title, "--criteria", criteria])["issue"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        self.ait_ok(&["state", &id, "ready"]);
        id
    }

    /// Adds the scripted engine (controlled by `<dir>/engine.ctl`) to the
    /// config, with the given extra lines.
    pub fn with_engine(&self, extra: &str) {
        let e = testengine();
        let ctl = self.dir.join("engine.ctl");
        let mut cfg = std::fs::read_to_string(self.cfg()).unwrap();
        cfg.push_str(&format!(
            "engine.claude = \"{}\" \"{}\" --model {{model}} --session-id {{session}}\n\
             resume.claude = \"{}\" \"{}\" --resume {{session}}\n{extra}",
            e.display(),
            ctl.display(),
            e.display(),
            ctl.display()
        ));
        std::fs::write(self.cfg(), cfg).unwrap();
    }

    pub fn engine_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("engine.ctl.calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Ticks (with `env`) until `done` holds for a tick's output; panics
    /// after 30 s.
    pub fn tick_until(&self, env: &[(&str, &str)], done: impl Fn(&Out) -> bool) -> Out {
        let start = Instant::now();
        loop {
            let o = self.aiq_env(&["tick"], env);
            if done(&o) {
                return o;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out; last tick: {}",
                o.stdout
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl T {
    /// A repository with an ait tracker, an aiq config whose gate is the
    /// scripted gate (controlled by `<dir>/gate.ctl`), and the gate worktree.
    pub fn tenant(name: &str) -> T {
        let t = T::new(name);
        t.ait_ok(&["init"]);
        let cfg = format!(
            "ait = \"{}\"\ngate = \"{}\" \"{}\"\n",
            ait_exe(),
            testgate().display(),
            t.ctl().display()
        );
        std::fs::write(t.cfg(), cfg).unwrap();
        let o = t.aiq_cfg(&["install"]);
        assert_eq!(o.code, 0, "install: {}", o.stdout);
        t
    }

    pub fn cfg(&self) -> PathBuf {
        self.dir.join("aiq.cfg")
    }

    /// The scripted gate's control file; `<ctl>.calls` records each run.
    pub fn ctl(&self) -> PathBuf {
        self.dir.join("gate.ctl")
    }

    pub fn gate_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("gate.ctl.calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// `aiq <args> --config <dir>/aiq.cfg --json`.
    pub fn aiq_cfg(&self, args: &[&str]) -> Out {
        let c = self.cfg().to_string_lossy().to_string();
        let mut a: Vec<&str> = args.to_vec();
        a.extend(["--config", &c]);
        self.aiq(&a)
    }

    pub fn ait(&self, args: &[&str]) -> Out {
        let mut c = Command::new(ait_exe());
        c.args(args)
            .arg("--json")
            .current_dir(&self.repo)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_remove("AIT_SESSION");
        git_env(&mut c, &self.dir);
        wait(c.spawn().unwrap())
    }

    /// ait as `session` (as one of aiq's workers would call it).
    pub fn ait_as(&self, session: &str, args: &[&str]) -> Value {
        let mut c = Command::new(ait_exe());
        c.args(args)
            .arg("--json")
            .current_dir(&self.repo)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("AIT_SESSION", session);
        git_env(&mut c, &self.dir);
        let o = wait(c.spawn().unwrap());
        assert_eq!(o.code, 0, "ait {args:?}: {} {}", o.stdout, o.stderr);
        o.json
    }

    pub fn ait_ok(&self, args: &[&str]) -> Value {
        let o = self.ait(args);
        assert_eq!(o.code, 0, "ait {args:?}: {} {}", o.stdout, o.stderr);
        o.json
    }

    pub fn issue(&self, id: &str) -> Value {
        self.ait_ok(&["show", id, "--notes", "100"])
    }

    /// An issue built on `task/<ID>` by session w1 (its worktree is left in
    /// place, as a worker leaves it), each criterion checked with the given
    /// evidence, submitted, and its review closed by session r1. Returns
    /// the id and the submitted sha.
    pub fn reviewed(
        &self,
        title: &str,
        files: &[(&str, &str)],
        evidence: &[&str],
    ) -> (String, String) {
        let crit: Vec<String> = (1..=evidence.len())
            .map(|n| format!("criterion {n}"))
            .collect();
        let id =
            self.ait_ok(&["add", "CORE", title, "--criteria", &crit.join("\n")])["issue"]["id"]
                .as_str()
                .unwrap()
                .to_string();
        let wt = self.dir.join(format!("wt-task-{id}"));
        let w = wt.to_string_lossy().to_string();
        let branch = format!("task/{id}");
        self.git(&["worktree", "add", "-q", "-b", &branch, &w, "main"]);
        for (rel, text) in files {
            let p = wt.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        self.git_in(&wt, &["add", "-A"]);
        self.git_in(&wt, &["commit", "-q", "-m", &format!("build {id}")]);
        let sha = self.git_in(&wt, &["rev-parse", "HEAD"]);
        self.submit(&id, &sha, evidence);
        let rev = self.ait_ok(&[
            "add",
            "CORE",
            &format!("Review {id}"),
            "--type",
            "review",
            "--parent",
            &id,
        ])["issue"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        self.ait_ok(&["claim", &rev, "--as", "r1"]);
        self.ait_ok(&[
            "done",
            &rev,
            "--summary",
            "looks right",
            "--gen",
            "1",
            "--ran",
            "opus, high",
            "--as",
            "r1",
        ]);
        (id, sha)
    }

    /// Session w1 claims `id`, checks its criteria and submits `sha`.
    pub fn submit(&self, id: &str, sha: &str, evidence: &[&str]) {
        let g = self.ait_ok(&["claim", id, "--as", "w1"])["claim"]["generation"].to_string();
        for (i, ev) in evidence.iter().enumerate() {
            let n = (i + 1).to_string();
            self.ait_ok(&[
                "criteria",
                id,
                "--check",
                &n,
                "--evidence",
                ev,
                "--gen",
                &g,
                "--as",
                "w1",
            ]);
        }
        self.ait_ok(&["note", id, &format!("submitted {sha}"), "--as", "w1"]);
        self.ait_ok(&["state", id, "in_review", "--as", "w1"]);
    }
}

/// `aiq serve --port 0` on the test repository, stopped when dropped.
pub struct Server {
    child: Child,
    pub port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl T {
    pub fn serve(&self) -> Server {
        use std::io::BufRead;
        let c = self.cfg().to_string_lossy().to_string();
        let mut child = self
            .aiq_cmd(&self.repo, &["serve", "--port", "0", "--config", &c], &[])
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut l = String::new();
            let _ = std::io::BufReader::new(out).read_line(&mut l);
            let _ = tx.send(l);
        });
        let first = rx.recv_timeout(TIMEOUT).unwrap_or_default();
        let mut s = Server { child, port: 0 };
        let v: Value = serde_json::from_str(first.trim()).unwrap_or(Value::Null);
        let url = v["url"]
            .as_str()
            .unwrap_or_else(|| panic!("serve said: {first}"));
        s.port = url
            .trim_end_matches('/')
            .rsplit(':')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        s
    }
}

impl Server {
    /// One request; the status code and the body.
    pub fn http(&self, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
        use std::io::Write;
        let mut s = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(TIMEOUT)).unwrap();
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut text = String::new();
        s.read_to_string(&mut text).unwrap();
        let code = text
            .split_whitespace()
            .nth(1)
            .unwrap_or("0")
            .parse()
            .unwrap_or(0);
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or_default();
        (code, body)
    }

    pub fn json(&self, path: &str) -> Value {
        let (code, body) = self.http("GET", path, "", "");
        assert_eq!(code, 200, "GET {path}: {body}");
        serde_json::from_str(&body).unwrap()
    }

    pub fn act(&self, project: &str, body: &str) -> (u16, Value) {
        let (code, b) = self.http(
            "POST",
            &format!("/api/{project}/action"),
            "X-Aiq: 1\r\nContent-Type: application/json\r\n",
            body,
        );
        (code, serde_json::from_str(&b).unwrap_or(Value::Null))
    }
}
