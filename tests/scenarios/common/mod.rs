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

pub mod agent;
mod jobs;
pub mod serve;

pub const BIN: &str = env!("CARGO_BIN_EXE_aiq");
pub const TIMEOUT: Duration = Duration::from_secs(60);
static N: AtomicUsize = AtomicUsize::new(0);

pub struct Out {
    pub code: i32,
    pub json: Value,
    pub stdout: String,
    pub stderr: String,
}

/// Starts `c`. A freshly copied executable can be briefly busy on Linux
/// (another test's fork still holds the copy's write handle), so that one
/// error is retried for up to 5 s.
pub fn spawn(c: &mut std::process::Command) -> Child {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match c.spawn() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < until =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r => return r.unwrap(),
        }
    }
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
        .env("CLAUDE_CONFIG_DIR", home.join("claude"))
        .env("CODEX_HOME", home.join("codex"))
        .env_remove("AIQ_FAULT")
        .env_remove("AIQ_FAULT_ERR")
        .env_remove("AIQ_CONFIG")
        // The suite itself may run inside a gate; a scenario is the owner.
        .env_remove("AIQ_JOB_TOKEN")
        // A developer's shell must not point a scenario at a real tracker.
        .env_remove("AIT_DB")
        .env_remove("AIT_CONFIG");
}

/// A temporary repository: `<dir>/demo` is the main worktree (the owner's
/// checkout, on main), with one commit holding `a.txt` and `src/b.txt`.
pub struct T {
    pub dir: PathBuf,
    pub repo: PathBuf,
    /// Set on the first `T` of a test: when the scenario started (see
    /// `Drop for T`). Keep that first `T` alive to the end of the test.
    clock: Option<Instant>,
}

thread_local! {
    /// Whether this test thread already has its timed `T`.
    static TIMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The seconds this test thread's scenario may take.
    static BUDGET: std::cell::Cell<u64> = const { std::cell::Cell::new(BUDGET_SECS) };
}

/// The seconds a scenario may take by default. Each scenario covers one
/// outcome and stays short, so that the suite, run in parallel, takes
/// about as long as its slowest scenario (AGENTS.md section 5).
pub const BUDGET_SECS: u64 = 45;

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
        let repo = dir.join("demo");
        std::fs::create_dir_all(&repo).unwrap();
        let first = !TIMED.with(|c| c.replace(true));
        if first {
            BUDGET.with(|b| b.set(BUDGET_SECS));
        }
        let clock = first.then(Instant::now);
        let t = T { dir, repo, clock };
        t.git(&["init", "-q", "-b", "main"]);
        t.git(&["config", "core.autocrlf", "false"]);
        t.write("a.txt", "a\n");
        t.write("src/b.txt", "b\n");
        // The tests the scripted gate's keys name, as a project's code
        // names its tests (aiq checks a cited name is written somewhere).
        t.write(
            "tests/names.txt",
            "Works Ok Ran Adds Listed Group CartTotalsTests AddsTax\n",
        );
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

    /// `aiq <args> --config <dir>/aiq.cfg` as a person runs it: its text,
    /// not `--json`.
    pub fn aiq_text(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        let mut c = Command::new(BIN);
        c.args(args)
            .arg("--config")
            .arg(self.cfg())
            .current_dir(&self.repo)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR_FORCE");
        git_env(&mut c, &self.dir);
        c.envs(env.iter().copied());
        wait(c.spawn().unwrap())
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

impl T {
    /// Gives this scenario (whichever of its `T`s is called) `secs`
    /// seconds instead of `BUDGET_SECS`. Only for a wait aiq cannot
    /// shorten (say why at the call).
    pub fn budget(&self, secs: u64) {
        BUDGET.with(|b| b.set(secs));
    }
}

impl T {
    /// No job that ended as failed or interrupted lacks its cause.
    fn every_end_has_a_cause(&self) {
        let path = self.dir.join("aiqhome").join("aiq.db");
        if !path.is_file() {
            return;
        }
        let Ok(db) = rusqlite::Connection::open(path) else {
            return;
        };
        let _ = db.busy_timeout(std::time::Duration::from_secs(5));
        // A scenario about an older or a damaged aiq.db has no such table.
        let Ok(mut st) = db.prepare(
            "SELECT id || ' ' || kind || ' ' || state || ' ' || COALESCE(data, '') FROM jobs
             WHERE state IN ('failed', 'interrupted')
             AND json_extract(data, '$.fail_cause') IS NULL",
        ) else {
            return;
        };
        let bare: Vec<String> = st
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .map(|r| r.chars().take(400).collect())
            .collect();
        assert!(bare.is_empty(), "jobs ended with no cause: {bare:#?}");
    }
}

impl Drop for T {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        self.every_end_has_a_cause();
        let _ = std::fs::remove_dir_all(&self.dir);
        let Some(start) = &self.clock else {
            return;
        };
        TIMED.with(|c| c.set(false));
        let secs = start.elapsed().as_secs_f64();
        let name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        // Every scenario's time, for CI's "slowest scenarios" list.
        let times = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("scenario-times.txt");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(times)
        {
            use std::io::Write;
            let _ = f.write_all(format!("{secs:.1} {name}\n").as_bytes());
        }
        // Enforced where AIQ_SCENARIO_BUDGET is set (CI): a busy machine
        // must not turn a slow but correct run red. Its value scales the
        // budget for slower runners (Windows spawns processes slower).
        let scale = std::env::var("AIQ_SCENARIO_BUDGET")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok());
        if let Some(scale) = scale {
            let allowed = BUDGET.with(|b| b.get()) as f64 * scale;
            assert!(
                secs <= allowed,
                "scenario {name} took {secs:.0} s, over its budget of {allowed:.0} s: \
                 split it into one scenario per outcome (AGENTS.md section 5)"
            );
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

/// A stand-in ait that can hang (examples/slowait.rs).
pub fn slowait() -> PathBuf {
    example("slowait")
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
        let id = self.ait_ok(&["add", "APP", title, "--criteria", criteria])["issue"]["id"]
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

    /// The scripted engine's calls once there are at least `n`: a tick
    /// can report a build started before the engine has written its call.
    /// Panics after 20 s.
    pub fn engine_calls_at_least(&self, n: usize) -> Vec<String> {
        let start = Instant::now();
        loop {
            let calls = self.engine_calls();
            if calls.len() >= n {
                return calls;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "the engine had {} of {n} calls: {calls:?}",
                calls.len()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Ticks (with `env`) until `done` holds for a tick's output; panics
    /// after 30 s.
    #[track_caller]
    pub fn tick_until(&self, env: &[(&str, &str)], done: impl Fn(&Out) -> bool) -> Out {
        let start = Instant::now();
        loop {
            let o = self.aiq_env(&["tick"], env);
            if done(&o) {
                return o;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out; last tick: {}\njobs: {:#?}",
                o.stdout,
                jobs::all(&self.dir)
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl T {
    /// A repository with an ait tracker, an aiq config whose gate is the
    /// scripted gate (controlled by `<dir>/gate.ctl`), and the gate worktree.
    /// The control file plays the project's own state, not a script of the
    /// gate, so `ctl:` keeps a change of it from being a changed gate.
    pub fn tenant(name: &str) -> T {
        let t = T::new(name);
        t.ait_ok(&["init"]);
        let cfg = format!(
            "ait = \"{}\"\ngate = \"{}\" \"ctl:{}\"\n",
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
        let id = self.ait_ok(&["add", "APP", title, "--criteria", &crit.join("\n")])["issue"]["id"]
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
        self.review_passes(&id);
        (id, sha)
    }

    /// Session r1 reviews the submitted `id` and finds it right.
    pub fn review_passes(&self, id: &str) {
        let rev = self.ait_ok(&[
            "add",
            "APP",
            &format!("Review {id}"),
            "--type",
            "review",
            "--parent",
            id,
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

impl T {
    /// The data of every event aiq.db holds for `issue` with this kind and
    /// state, oldest first.
    pub fn events(&self, issue: &str, kind: &str, to: &str) -> Vec<Value> {
        let db = rusqlite::Connection::open(self.dir.join("aiqhome").join("aiq.db")).unwrap();
        let mut q = db
            .prepare(
                "SELECT data FROM events WHERE issue = ?1 AND kind = ?2 AND to_state = ?3
                 ORDER BY seq",
            )
            .unwrap();
        q.query_map([issue, kind, to], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|d| serde_json::from_str(&d.unwrap()).unwrap())
            .collect()
    }
}
