//! An older aiq never keeps working on a newer aiq.db (2026-12-17: a
//! dashboard on the new version moved aiq.db on while the old `aiq run` was
//! mid-tick; the run stopped for its restart, read aiq.db once more, and
//! exited instead of restarting, for six hours).
//! `AIQ_TEST_SCHEMA_FILE` lets this one debug build play "a newer aiq": each
//! process adds the no-op migrations the file counts when it starts.

use crate::common::{self, T};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(25),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn user_version(db: &Path) -> i64 {
    let c = rusqlite::Connection::open(db).unwrap();
    c.busy_timeout(Duration::from_secs(5)).unwrap();
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

/// Moves aiq.db on as a newer aiq would, behind the running ones' backs.
fn set_user_version(db: &Path, v: i64) {
    let c = rusqlite::Connection::open(db).unwrap();
    c.busy_timeout(Duration::from_secs(5)).unwrap();
    c.execute_batch(&format!("PRAGMA user_version = {v}"))
        .unwrap();
}

fn kill(pid: u64) {
    // 0 would name the whole process group.
    if pid == 0 || pid == u64::from(std::process::id()) {
        return;
    }
    let p = pid.to_string();
    let _ = if cfg!(windows) {
        std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &p])
            .output()
    } else {
        std::process::Command::new("kill")
            .args(["-KILL", &p])
            .output()
    };
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_default()).unwrap_or_default()
}

/// `GET path` on the dashboard's port; `None` while nothing answers there
/// (the dashboard is restarting).
fn get(port: u16, path: &str) -> Option<Value> {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut text = String::new();
    s.read_to_string(&mut text).ok()?;
    serde_json::from_str(text.split_once("\r\n\r\n")?.1).ok()
}

/// A test home: the schema file and its environment.
struct Skew {
    home: PathBuf,
    extra: PathBuf,
    x: String,
}

impl Skew {
    fn new(t: &T) -> Skew {
        let extra = t.dir.join("schema-extra");
        std::fs::write(&extra, "0").unwrap();
        let x = extra.to_string_lossy().to_string();
        Skew {
            home: t.dir.join("aiqhome"),
            extra,
            x,
        }
    }
    fn env(&self) -> [(&str, &str); 1] {
        [("AIQ_TEST_SCHEMA_FILE", self.x.as_str())]
    }
    fn db(&self) -> PathBuf {
        self.home.join("aiq.db")
    }
    fn run_pid(&self) -> Value {
        read_json(&self.home.join("run.json"))["pid"].clone()
    }
    /// A newer aiq is installed: processes started from now on know `n`
    /// more migrations.
    fn install(&self, n: i64) {
        std::fs::write(&self.extra, n.to_string()).unwrap();
    }
    /// `aiq run` with its output unread (hundreds of ticks would fill a
    /// pipe), stopped with every run it restarted when the test ends.
    fn run(&self, t: &T) -> Runs {
        let c = t
            .aiq_cmd(
                &t.repo,
                &["run", "--interval", "1", "--ticks", "300"],
                &self.env(),
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let r = Runs(self.home.clone(), c);
        wait_for("the run's first tick", || {
            self.home.join("heartbeat").exists() && self.db().exists() && !self.run_pid().is_null()
        });
        r
    }
}

struct Runs(PathBuf, Child);

impl Runs {
    /// The exit code once the run ends by itself.
    fn ends(&mut self) -> Option<i32> {
        let start = Instant::now();
        loop {
            if let Some(s) = self.1.try_wait().unwrap() {
                return s.code();
            }
            assert!(
                start.elapsed() < Duration::from_secs(25),
                "the run did not stop"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Runs {
    fn drop(&mut self) {
        let _ = self.1.kill();
        let _ = self.1.wait();
        kill(
            read_json(&self.0.join("run.json"))["pid"]
                .as_u64()
                .unwrap_or(0),
        );
    }
}

fn restarted(s: &Skew, before: &Value) {
    wait_for("the run to restart on the installed aiq", || {
        let p = s.run_pid();
        !p.is_null() && &p != before
    });
    let beat = s.home.join("heartbeat");
    let _ = std::fs::remove_file(&beat);
    wait_for("the restarted run's tick", || beat.exists());
}

#[test]
fn a_run_that_meets_a_newer_aiq_db_restarts_on_the_installed_aiq() {
    let t = T::new("skew");
    let s = Skew::new(&t);
    let _run = s.run(&t);
    let base = user_version(&s.db());

    // The incident: a newer aiq is installed and moves aiq.db on while the
    // old run is going. The run restarts on the installed aiq and ticks.
    let first = s.run_pid();
    s.install(1);
    set_user_version(&s.db(), base + 1);
    restarted(&s, &first);

    // A second update restarts the restarted run the same way, from the
    // same waiting parent.
    let second = s.run_pid();
    s.install(2);
    set_user_version(&s.db(), base + 2);
    restarted(&s, &second);
    assert_eq!(user_version(&s.db()), base + 2);
}

#[test]
fn a_run_with_nothing_newer_to_restart_on_stops_once_and_says_why() {
    let t = T::new("skewstop");
    let s = Skew::new(&t);
    let mut run = s.run(&t);
    let base = user_version(&s.db());
    let log = s.home.join("logs").join("run.log");
    let stops = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("aiq run stopped") && l.contains("newer than this aiq"))
            .count()
    };

    // aiq.db is moved on by an aiq that is not installed: the run stops
    // once, with one record in run.log, rather than fail every pass.
    set_user_version(&s.db(), base + 9);
    assert_ne!(run.ends(), Some(0));
    assert_eq!(stops(), 1);

    // Started again, it stops at once and says so the same way.
    let o = common::wait(
        t.aiq_cmd(&t.repo, &["run", "--ticks", "1"], &s.env())
            .spawn()
            .unwrap(),
    );
    assert_eq!(o.json["error"]["code"], "CONFIG", "{}", o.stdout);
    assert_eq!(stops(), 2);
}

#[test]
fn a_dashboard_that_meets_a_newer_aiq_db_restarts_on_the_same_port() {
    let t = T::new("skewserve");
    let s = Skew::new(&t);
    std::fs::write(t.cfg(), "").unwrap();
    let st = common::wait(t.aiq_cmd(&t.repo, &["status"], &s.env()).spawn().unwrap());
    assert_eq!(st.code, 0, "{}", st.stdout);
    let base = user_version(&s.db());
    let srv = t.serve_env(&[], &s.env());
    let v = srv.json("/api/version");
    assert_eq!(v["schema"].as_i64(), Some(base));

    s.install(1);
    set_user_version(&s.db(), base + 1);
    // The next request that reads aiq.db meets the newer schema.
    let _ = get(srv.port, "/api/machines");
    let mut now = Value::Null;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(25) {
        if let Some(n) = get(srv.port, "/api/version")
            && n["pid"] != v["pid"]
        {
            now = n;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    kill(now["pid"].as_u64().unwrap_or(0));
    drop(srv);
    assert_eq!(now["schema"].as_i64(), Some(base + 1), "{now}");
}
