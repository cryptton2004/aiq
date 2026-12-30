//! One engine per checkout, whatever dies: a worker, its engine, or the
//! agent PC. What was left running is stopped, or waited for when aiq
//! cannot tell for certain which process it is; then the work goes on by
//! itself and is not charged.

use crate::common::{T, agent};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

/// A gone worker is certain after half a minute; a minute is 2 s here.
const FAST: [(&str, &str); 1] = [("AIQ_TEST_MINUTE_MS", "2000")];

fn kill(pid: u64) {
    assert!(pid > 1 && pid != u64::from(std::process::id()), "{pid}");
    let p = pid.to_string();
    // Only this process: what it started stays, as after a crash.
    let o = if cfg!(windows) {
        std::process::Command::new("taskkill")
            .args(["/F", "/PID", &p])
            .output()
    } else {
        std::process::Command::new("kill")
            .args(["-KILL", &p])
            .output()
    };
    assert!(o.unwrap().status.success());
}

struct Beats {
    file: PathBuf,
    until: PathBuf,
}

impl Beats {
    /// `on 1 build <step>`, where the first build beats for as long as it
    /// runs, and every later one builds and is done.
    fn script(t: &T, step: &str) -> Beats {
        let b = Beats {
            file: t.dir.join("beat"),
            until: t.dir.join("until"),
        };
        let (f, u) = (b.file.to_string_lossy(), b.until.to_string_lossy());
        std::fs::write(
            t.dir.join("engine.ctl"),
            format!(
                "on 1 build {step} {f} {u}\non 1 build waitfile {u}\non 2 build write a.txt x\n\
                 on 2 build commit\non 2 build check test:Works.Ok\nverify verdict pass\n"
            ),
        )
        .unwrap();
        b
    }

    fn size(&self) -> u64 {
        std::fs::metadata(&self.file).map_or(0, |m| m.len())
    }

    fn beats(&self) -> bool {
        let was = self.size();
        std::thread::sleep(Duration::from_millis(500));
        self.size() > was
    }
}

fn db(t: &T) -> rusqlite::Connection {
    rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap()
}

/// One tick whose output is not read: on Windows an engine it starts keeps
/// the pipes it inherited open until it ends.
fn tick_unread(t: &T, env: &[(&str, &str)]) {
    let c = t.cfg().to_string_lossy().to_string();
    let status = t
        .aiq_cmd(&t.repo, &["tick", "--config", &c], env)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(
        status.success() || status.code() == Some(6),
        "tick: {status:?}"
    );
}

fn worker_pid(t: &T) -> u64 {
    let pid: Option<i64> = db(t)
        .query_row("SELECT pid FROM jobs WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    u64::try_from(pid.unwrap_or(0)).unwrap()
}

/// The engine aiq has on record as running.
fn engine_pid(t: &T) -> u64 {
    std::fs::read_dir(t.dir.join("aiqhome").join("running"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|s| serde_json::from_str::<Value>(&s).ok())
        .find_map(|v| v["child"]["pid"].as_u64())
        .unwrap_or(0)
}

/// Ticks until the second build runs; the first one's process is gone by
/// then. Then the issue lands, with no stop charged to it.
fn lands_with_one_engine_at_a_time(t: &T, id: &str, b: &Beats) {
    t.tick_until(&FAST, |_| t.engine_calls().len() >= 2);
    assert!(!b.beats(), "two processes in one checkout");
    t.tick_until(&FAST, |_| t.issue(id)["issue"]["state"] == "done");
    let (cause, fault): (String, Option<String>) = db(t)
        .query_row(
            "SELECT json_extract(data, '$.fail_cause'), json_extract(data, '$.aiq_error')
             FROM jobs WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(cause, "machine");
    assert!(fault.is_some(), "not charged to the work");
    let left = std::fs::read_dir(t.dir.join("aiqhome").join("running")).unwrap();
    assert_eq!(left.count(), 0, "nothing on record once all has ended");
}

/// Windows cannot say whose a process is once the one that started it is
/// gone: aiq waits there, says so, and goes on when it ends.
fn waits_on_windows(t: &T, id: &str, b: &Beats) {
    if !cfg!(windows) {
        return;
    }
    let o = t.tick_until(&FAST, |o| o.stdout.contains("still runs in"));
    assert!(o.stdout.contains(id), "{}", o.stdout);
    t.aiq_env(&["tick"], &FAST);
    assert_eq!(t.engine_calls().len(), 1, "{}", o.stdout);
    assert!(b.beats(), "it was not stopped on a guess");
    std::fs::write(&b.until, "").unwrap();
}

#[test]
fn an_engine_whose_worker_died_is_stopped_before_the_next_one_starts() {
    let t = T::tenant("orphan");
    t.with_engine("workers = 1\n");
    let b = Beats::script(&t, "beat");
    let a = t.ready("Add a", "a is there");
    tick_unread(&t, &FAST);
    agent::wait_for(|| b.size() > 0 && engine_pid(&t) > 0);
    kill(worker_pid(&t));
    assert!(b.beats(), "the engine outlives its worker");
    lands_with_one_engine_at_a_time(&t, &a, &b);
}

#[test]
fn a_worker_that_died_right_after_the_start_leaves_no_second_engine() {
    let t = T::tenant("orphanstart");
    t.with_engine("workers = 1\n");
    let b = Beats::script(&t, "beat");
    let a = t.ready("Add a", "a is there");
    let env = [FAST[0], ("AIQ_FAULT", "engine_started")];
    tick_unread(&t, &env);
    agent::wait_for(|| b.size() > 0);
    assert_eq!(engine_pid(&t), 0, "died before it could say which process");
    waits_on_windows(&t, &a, &b);
    lands_with_one_engine_at_a_time(&t, &a, &b);
}

#[test]
fn a_child_that_outlives_its_engine_keeps_the_checkout() {
    let t = T::tenant("orphanchild");
    t.with_engine("workers = 1\n");
    let b = Beats::script(&t, "leave");
    let a = t.ready("Add a", "a is there");
    tick_unread(&t, &FAST);
    agent::wait_for(|| b.size() > 0 && engine_pid(&t) > 0);
    let engine = engine_pid(&t);
    kill(worker_pid(&t));
    kill(engine);
    assert!(b.beats(), "the child outlives both");
    waits_on_windows(&t, &a, &b);
    lands_with_one_engine_at_a_time(&t, &a, &b);
}

/// An agent PC: the engine there is told to stop when this PC's worker is
/// gone, and an agent that is gone itself charges the work nothing.
#[test]
fn a_build_on_an_agent_pc_survives_either_side_dying() {
    let t = T::tenant("orphanagent");
    t.with_engine("workers = 0\n");
    let b = Beats::script(&t, "beat");
    agent::lan_certs(&t);
    let token = t.aiq(&["remote", "add", "laptop"]).json["token"]
        .as_str()
        .unwrap()
        .to_string();
    let srv = t.serve_with(&["--lan"]);
    let project = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let laptop = agent::Laptop::new(&t, &srv, &token);
    laptop.register(&project);
    let running = laptop.start();
    let a = t.ready("Add a", "a is there");
    agent::wait_for(|| {
        tick_unread(&t, &FAST);
        b.size() > 0
    });
    kill(worker_pid(&t));
    t.tick_until(&FAST, |_| t.engine_calls().len() >= 2);
    assert!(!b.beats(), "two engines on the agent");
    t.tick_until(&FAST, |_| t.issue(&a)["issue"]["state"] != "in_progress");

    // The other side: the agent dies with its engine at work.
    let ctl = t.dir.join("engine.ctl");
    let u = b.until.to_string_lossy();
    std::fs::write(&ctl, format!("build waitfile {u}\nverify verdict pass\n")).unwrap();
    let c = t.ready("Add c", "c is there");
    let lost = [FAST[0], ("AIQ_TEST_LOST_MS", "3000")];
    let of_c = || {
        t.engine_calls()
            .iter()
            .filter(|l| l.starts_with(&format!("issue={c} ")))
            .count()
    };
    agent::wait_for(|| {
        tick_unread(&t, &lost);
        of_c() == 1
    });
    drop(running);
    let cause = || -> Option<String> {
        db(&t)
            .query_row(
                "SELECT json_extract(data, '$.aiq_error') FROM jobs
                 WHERE issue = ?1 AND kind = 'build' ORDER BY id LIMIT 1",
                [&c],
                |r| r.get(0),
            )
            .unwrap()
    };
    t.tick_until(&lost, |_| cause().is_some());
    assert!(
        cause().unwrap().starts_with("agent lost: "),
        "{:?}",
        cause()
    );
    std::fs::write(&b.until, "").unwrap();
}
