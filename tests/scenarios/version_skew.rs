//! An update never leaves an older aiq working on a newer aiq.db
//! (2026-12-17: a dashboard on the new version moved aiq.db on while the
//! old `aiq run` was mid-tick; the run stopped for its restart, read aiq.db
//! once more, and exited instead of restarting, for six hours).
//! `AIQ_TEST_SCHEMA_FILE` lets this one build play "a newer aiq": each
//! process adds the no-op migrations the file counts when it starts.

use crate::common::{self, T};
use serde_json::Value;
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

fn user_version(db: &std::path::Path) -> i64 {
    let c = rusqlite::Connection::open(db).unwrap();
    c.busy_timeout(Duration::from_secs(5)).unwrap();
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

fn set_user_version(db: &std::path::Path, v: i64) {
    let c = rusqlite::Connection::open(db).unwrap();
    c.busy_timeout(Duration::from_secs(5)).unwrap();
    c.execute_batch(&format!("PRAGMA user_version = {v}"))
        .unwrap();
}

#[test]
fn a_newer_aiq_waits_for_the_older_run_to_restart_before_it_moves_aiq_db_on() {
    let t = T::new("skew");
    let home = t.dir.join("aiqhome");
    let db = home.join("aiq.db");
    let extra = t.dir.join("schema-extra");
    std::fs::write(&extra, "0").unwrap();
    let x = extra.to_string_lossy().to_string();
    let env = [("AIQ_TEST_SCHEMA_FILE", x.as_str())];
    let base = t.aiq_env(&["version"], &env).json["schema"]
        .as_i64()
        .unwrap();
    let run_json = || -> Value {
        serde_json::from_str(&std::fs::read_to_string(home.join("run.json")).unwrap_or_default())
            .unwrap_or_default()
    };
    let beat = home.join("heartbeat");
    // Its output is not read: hundreds of ticks would fill a pipe.
    let mut run = Runs(
        &home,
        t.aiq_cmd(&t.repo, &["run", "--interval", "1", "--ticks", "300"], &env)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let aiq = |args: &[&str]| common::wait(t.aiq_cmd(&t.repo, args, &env).spawn().unwrap());
    wait_for("the run's first tick", || {
        beat.exists() && db.exists() && !run_json()["pid"].is_null()
    });
    let first = run_json()["pid"].clone();
    assert_eq!(user_version(&db), base);

    // A newer aiq is installed. Anything it runs while the older run still
    // works on aiq.db leaves aiq.db as it is, says why, and asks the run to
    // restart on the new version.
    std::fs::write(&extra, "1").unwrap();
    let o = aiq(&["status"]);
    assert_eq!(o.code, 5, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["error"]["code"], "BUSY", "{}", o.stdout);
    assert_eq!(o.json["error"]["retryable"], true);
    assert!(
        o.json["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("aiq run")),
        "{}",
        o.stdout
    );
    assert_eq!(user_version(&db), base, "not moved under the old run");

    // The old run ends its tick and restarts on the new version, which
    // moves aiq.db on; the newer aiq then works.
    wait_for("the run to restart on the newer aiq", || {
        let p = run_json()["pid"].clone();
        !p.is_null() && p != first
    });
    wait_for("aiq.db moved on", || user_version(&db) == base + 1);
    let s = aiq(&["status"]);
    assert_eq!(s.code, 0, "{}", s.stdout);
    let live = s.json["run"]["aiq"]["live"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        live.iter()
            .any(|v| v["role"] == "run" && v["schema"].as_i64() == Some(base + 1)),
        "the restarted run is listed on the new schema: {}",
        s.stdout
    );

    // aiq.db moved on some other way: the run restarts on the installed
    // aiq, which knows it, instead of failing every pass.
    let second = run_json()["pid"].clone();
    std::fs::write(&extra, "2").unwrap();
    set_user_version(&db, base + 2);
    wait_for("the run to restart on meeting a newer aiq.db", || {
        let p = run_json()["pid"].clone();
        !p.is_null() && p != second
    });
    let _ = std::fs::remove_file(&beat);
    wait_for("the restarted run's tick", || beat.exists());

    // Nothing newer to restart on: the run stops once and says why.
    set_user_version(&db, base + 9);
    let start = Instant::now();
    let code = loop {
        if let Some(s) = run.1.try_wait().unwrap() {
            break s.code();
        }
        if start.elapsed() > Duration::from_secs(25) {
            panic!("the run did not stop on an aiq.db newer than every aiq here");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_ne!(code, Some(0));
    let log = std::fs::read_to_string(home.join("logs").join("run.log")).unwrap_or_default();
    assert!(
        log.lines()
            .any(|l| l.contains("aiq run stopped") && l.contains("newer than this aiq")),
        "{log}"
    );
}

/// A run and the runs it restarted, stopped when the test ends (a failed
/// assertion must not leave them ticking).
struct Runs<'a>(&'a std::path::Path, std::process::Child);

impl Drop for Runs<'_> {
    fn drop(&mut self) {
        let _ = self.1.kill();
        let _ = self.1.wait();
        for v in live(self.0, "run") {
            kill(v["pid"].as_u64().unwrap_or(0));
        }
    }
}

/// The live entries of `role` in `home`.
fn live(home: &std::path::Path, role: &str) -> Vec<Value> {
    std::fs::read_dir(home.join("live"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(&format!("{role}-"))
        })
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
        .collect()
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

#[test]
fn an_older_aiq_that_never_restarts_holds_aiq_db_back_only_for_a_while() {
    let t = T::new("skewwait");
    let home = t.dir.join("aiqhome");
    let db = home.join("aiq.db");
    let extra = t.dir.join("schema-extra");
    std::fs::write(&extra, "0").unwrap();
    let x = extra.to_string_lossy().to_string();
    // A minute is 25 ms here: the hold lasts 1.5 s.
    let env = [
        ("AIQ_TEST_SCHEMA_FILE", x.as_str()),
        ("AIQ_TEST_MINUTE_MS", "25"),
    ];
    let aiq = |args: &[&str]| common::wait(t.aiq_cmd(&t.repo, args, &env).spawn().unwrap());
    assert_eq!(aiq(&["status"]).code, 0);
    let base = user_version(&db);

    // A dashboard that does not follow the restart marker (only `aiq run`
    // does) stays on the older schema.
    std::fs::write(t.cfg(), "").unwrap();
    let s = t.serve_env(&[], &env);
    wait_for("the dashboard's live entry", || {
        live(&home, "serve").len() == 1
    });
    std::fs::write(&extra, "1").unwrap();
    let o = aiq(&["status"]);
    assert_eq!(o.json["error"]["code"], "BUSY", "{}", o.stdout);
    assert!(
        o.json["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("aiq serve")),
        "{}",
        o.stdout
    );
    assert_eq!(user_version(&db), base);

    // After the hold, the newer aiq moves aiq.db on anyway; the dashboard
    // meets the newer schema on its next request and restarts on the
    // installed aiq, which knows it.
    std::thread::sleep(Duration::from_millis(1600));
    let o = aiq(&["status"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(user_version(&db), base + 1);
    let _ = s.http("GET", "/api/machines", "", "");
    wait_for("the dashboard to restart on the newer aiq", || {
        live(&home, "serve")
            .iter()
            .any(|v| v["schema"].as_i64() == Some(base + 1))
    });
    for v in live(&home, "serve") {
        kill(v["pid"].as_u64().unwrap_or(0));
    }
    drop(s);
}
