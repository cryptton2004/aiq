//! S3: a restart loses at most one gate. aiq is stopped at each point a
//! crash or a kill could hit (`AIQ_FAULT`, which exits like a kill), then
//! the next tick must finish the work by itself, and only one `aiq run` may
//! serve the machine.

use crate::common::{self, T};
use std::time::{Duration, Instant};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id && r["job"].is_null()))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn killed_mid_gate_the_next_tick_gates_again() {
    let t = T::tenant("midgate");
    let (id, sha) = t.reviewed("Gate me", &[("g.txt", "g\n")], &["test:G"]);
    let main = t.main_sha();
    let o = t.aiq_env(&["tick"], &[("AIQ_FAULT", "in_gate")]);
    assert_eq!(o.code, 9, "{}", o.stdout);
    assert_eq!(t.main_sha(), main);
    // The gate it started finishes on its own; nothing was recorded for it.
    wait_for("the first gate", || t.gate_calls().len() == 1);

    std::thread::sleep(Duration::from_millis(300));

    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let job = o.json["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| !r["job"].is_null())
        .unwrap_or_else(|| panic!("no interrupted job: {}", o.stdout));
    assert_eq!(job["state"], "interrupted");
    assert_eq!(row(&o, &id)["state"], "published", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 2, "gated again, once");
    assert_eq!(t.git(&["rev-parse", "main^2"]), sha);

    // While a gate runs, an update changes nothing (BUSY); once the gate
    // has ended, the same update goes through.
    t.reviewed("Gate slowly", &[("s.txt", "s\n")], &["test:S"]);
    std::fs::write(t.ctl(), "sleep 8\n").unwrap();
    let c = t.cfg().to_string_lossy().to_string();
    let tick = t
        .aiq_cmd(&t.repo, &["tick", "--config", &c], &[])
        .spawn()
        .unwrap();
    wait_for("the slow gate", || t.gate_calls().len() == 3);
    let x = std::env::consts::EXE_SUFFIX;
    let bin = t.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join(format!("aiq{x}"));
    std::fs::copy(common::BIN, &exe).unwrap();
    let cand = t.dir.join(format!("candidate{x}"));
    std::fs::copy(common::BIN, &cand).unwrap();
    let update = || {
        let mut c = t.exe_cmd(
            &exe,
            &t.repo,
            &["update", "--from", cand.to_str().unwrap()],
            &[],
        );
        common::wait(c.spawn().unwrap())
    };
    let o = update();
    assert_eq!(o.code, 5, "{}", o.stdout);
    assert_eq!(o.json["error"]["code"], "BUSY");
    assert!(!bin.join(format!("aiq.previous{x}")).exists());
    let o = common::wait(tick);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let o = update();
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert!(bin.join(format!("aiq.previous{x}")).exists());
}

#[test]
fn killed_after_a_green_gate_publishes_from_the_cache() {
    let t = T::tenant("aftergreen");
    let (id, _) = t.reviewed("Cached", &[("c.txt", "c\n")], &["test:C"]);
    let main = t.main_sha();
    let o = t.aiq_env(&["tick"], &[("AIQ_FAULT", "after_gate")]);
    assert_eq!(o.code, 9, "{}", o.stdout);
    assert_eq!(t.main_sha(), main);
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");

    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["state"], "published", "{}", o.stdout);
    assert_eq!(
        t.gate_calls().len(),
        1,
        "no second gate for a tree gated green"
    );
    assert_eq!(t.issue(&id)["issue"]["state"], "done");
}

#[test]
fn killed_after_the_publish_the_next_tick_closes_the_issue() {
    let t = T::tenant("afterpub");
    let (id, _) = t.reviewed("Close me", &[("d.txt", "d\n")], &["test:D"]);
    let o = t.aiq_env(&["tick"], &[("AIQ_FAULT", "after_publish")]);
    assert_eq!(o.code, 9, "{}", o.stdout);
    // main has the merge, ait does not know yet.
    let msg = t.git(&["log", "-1", "--format=%B", "main"]);
    assert!(
        msg.trim_end().ends_with(&format!("Issue-ID: {id}")),
        "{msg}"
    );
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");

    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["state"], "done", "{}", o.stdout);
    assert_eq!(t.issue(&id)["issue"]["state"], "done");
    assert_eq!(t.git(&["branch", "--list", &format!("task/{id}")]), "");
    assert_eq!(t.gate_calls().len(), 1);
    assert_eq!(t.events(&id, "publish", "published").len(), 1);

    // Killed after main moved but before the landing was written down: the
    // next tick writes it once, from the record left before the move.
    let (e, _) = t.reviewed("Record me", &[("e.txt", "e\n")], &["test:E"]);
    let o = t.aiq_env(&["tick"], &[("AIQ_FAULT", "before_record")]);
    assert_eq!(o.code, 9, "{}", o.stdout);
    let msg = t.git(&["log", "-1", "--format=%B", "main"]);
    assert!(msg.trim_end().ends_with(&format!("Issue-ID: {e}")), "{msg}");
    assert!(t.events(&e, "publish", "published").is_empty());
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(t.issue(&e)["issue"]["state"], "done");
    let ev = t.events(&e, "publish", "published");
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!(ev[0]["by"], "gate");
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.events(&e, "publish", "published").len(), 1);
}

#[test]
fn worktrees_no_job_comes_back_for_are_removed_unless_they_hold_work() {
    let t = T::tenant("afterpub");

    // Worktrees no job comes back for (one project kept 39, 2026-12-06):
    // a frame worktree whose job died, a task worktree of an issue sent
    // back to planned whose files differ only in line endings (Git for
    // Windows' autocrlf; a plain `git worktree remove` refuses it), and
    // one with a real uncommitted edit. A tick removes the first two and
    // keeps the third, which status names with why. Nothing that could be
    // the only copy of work goes: a staged edit, a dead review's folder
    // with a new file in it, and a builder's own checkout of a landed
    // branch with a file of theirs are all kept.
    let wts = t.dir.join("demo.worktrees");
    let planned = |title: &str| {
        t.ait_ok(&["add", "APP", title, "--state", "planned"])["issue"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (f, eol, edit) = (planned("Framed"), planned("Line ends"), planned("Edited"));
    let (staged, rv) = (planned("Staged"), planned("Reviewed"));
    let verify = wts.join(format!("verify-{rv}"));
    t.git(&[
        "worktree",
        "add",
        "-q",
        "--detach",
        verify.to_str().unwrap(),
        "main",
    ]);
    std::fs::write(verify.join("only-copy.txt"), "x\n").unwrap();
    let (mine, _) = t.reviewed("Mine too", &[("m.txt", "m\n")], &["test:M"]);
    let own = t.dir.join(format!("wt-task-{mine}"));
    std::fs::write(own.join("notes.txt"), "mine\n").unwrap();
    let frame = wts.join(format!("frame-{f}"));
    t.git(&[
        "worktree",
        "add",
        "-q",
        "--detach",
        frame.to_str().unwrap(),
        "main",
    ]);
    for (id, text) in [(&eol, "a\r\n"), (&edit, "mine\n"), (&staged, "staged\n")] {
        let dir = wts.join(format!("task-{id}"));
        let branch = format!("task/{id}");
        t.git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            dir.to_str().unwrap(),
            "main",
        ]);
        std::fs::write(dir.join("a.txt"), text).unwrap();
    }
    assert!(
        !t.git_in(&wts.join(format!("task-{eol}")), &["status", "--porcelain"])
            .is_empty()
    );
    t.git_in(&wts.join(format!("task-{staged}")), &["add", "a.txt"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &f)["state"], "cleaned", "{}", o.stdout);
    assert_eq!(row(&o, &eol)["state"], "cleaned", "{}", o.stdout);
    assert!(!frame.exists() && !wts.join(format!("task-{eol}")).exists());
    // Its branch had nothing main lacks: gone too.
    assert_eq!(t.git(&["branch", "--list", &format!("task/{eol}")]), "");
    assert!(wts.join(format!("task-{edit}")).join("a.txt").exists());
    assert!(wts.join(format!("task-{staged}")).join("a.txt").exists());
    assert!(verify.join("only-copy.txt").exists());
    assert_eq!(t.issue(&mine)["issue"]["state"], "done", "{}", o.stdout);
    assert!(own.join("notes.txt").exists(), "{}", o.stdout);
    let s = t.aiq_cfg(&["status"]);
    for id in [&staged, &rv, &mine] {
        assert!(
            s.json["cleanup"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| k["issue"] == id.as_str() && k["what"] == "worktree kept"),
            "{id}: {}",
            s.stdout
        );
    }
    let kept = s.json["cleanup"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["issue"] == edit.as_str())
        .unwrap_or_else(|| panic!("{}", s.stdout))
        .clone();
    assert_eq!(kept["what"], "worktree kept");
    assert!(
        kept["why"]
            .as_str()
            .unwrap()
            .contains("changes that are not committed"),
        "{kept}"
    );
    // Said once, not every tick.
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.events(&edit, "cleanup", "kept").len(), 1);
}

#[test]
fn a_claim_whose_lease_ran_out_is_given_up() {
    let t = T::tenant("stale");
    // It waits for ait's shortest lease, a minute, which no test setting
    // can shorten yet.
    t.budget(90);

    // A claim whose lease ran out while no job of aiq's held it (a review
    // whose job died with the machine out of memory sat a day, 2026-12-05):
    // the tick gives it up, so the issue is offered again, and `aiq
    // release --as` gives up such a claim of that session too.
    let (s1, s2) = (t.ready("Stale one", "done"), t.ready("Stale two", "done"));
    for s in [&s1, &s2] {
        t.ait_as(&format!("aiq-build-{s}"), &["claim", s, "--lease", "1m"]);
    }
    // ait's shortest lease is a minute.
    let start = Instant::now();
    while ![&s1, &s2]
        .iter()
        .all(|s| t.issue(s)["claim"]["status"] == "stale")
    {
        assert!(
            start.elapsed() < Duration::from_secs(90),
            "leases never ran out"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
    let session = format!("aiq-build-{s2}");
    let o = t.aiq_cfg(&["release", &s2, "--as", &session]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let o = t.aiq_cfg(&["tick"]);
    let r = o.json["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["issue"] == s1.as_str() && r["state"] == "released")
        .unwrap_or_else(|| panic!("{}", o.stdout))
        .clone();
    assert!(r["reason"].as_str().unwrap().contains("ran out"), "{r}");
    for s in [&s1, &s2] {
        assert!(t.issue(s)["claim"]["session"].is_null(), "{}", t.issue(s));
    }
    let next = t.ait_as("anyone", &["next"]).to_string();
    assert!(next.contains(&s1), "{next}");
    let s = t.aiq_cfg(&["status"]);
    assert!(
        s.json["cleanup"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k["issue"] == s1.as_str() && k["what"] == "claim released"),
        "{}",
        s.stdout
    );
}

#[test]
fn a_second_aiq_run_exits_5_and_status_sees_the_first() {
    let t = T::new("single");
    let mut first = t
        .aiq_cmd(&t.repo, &["run", "--interval", "30"], &[])
        .spawn()
        .unwrap();
    let beat = t.dir.join("aiqhome").join("heartbeat");
    wait_for("the first run's tick", || beat.exists());

    let o = t.aiq(&["run", "--ticks", "1"]);
    let _ = first.kill();
    let _ = first.wait();
    assert_eq!(o.code, 5, "{}", o.stdout);
    assert_eq!(o.json["error"]["code"], "BUSY");
    let s = t.aiq(&["status"]);
    assert_eq!(s.json["run"]["stale"], false, "{}", s.stdout);

    // An update (`aiq update`, the dashboard's Update button) asks aiq run
    // to restart: it ends its tick and runs again, with the same options,
    // on the exe now installed; the process that started it waits for it.
    let home = t.dir.join("aiqhome");
    let restart = home.join("restart");
    std::fs::write(&restart, "left from an update with no run going\n").unwrap();
    let _ = std::fs::remove_file(&beat);
    let run = t
        .aiq_cmd(&t.repo, &["run", "--interval", "1", "--ticks", "3"], &[])
        .spawn()
        .unwrap();
    wait_for("the run to start", || beat.exists() && !restart.exists());
    std::fs::write(&restart, "updated\n").unwrap();
    // A second update restarts the restarted run too: its first parent
    // starts it again (the 2026-12-01 chain of three runs after updates).
    wait_for("the restarted run", || !restart.exists());
    let _ = std::fs::remove_file(&beat);
    wait_for("the restarted run's tick", || beat.exists());
    std::fs::write(&restart, "updated again\n").unwrap();
    let o = common::wait(run);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert!(!restart.exists());
    let passes = o
        .stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["pass"].is_object())
        .count();
    assert!(
        passes >= 5,
        "a tick, one or more, then three after the second restart: {}",
        o.stdout
    );

    // aiq run writes which aiq it is; `aiq status` (and the Bridge) says
    // when an update waits for the run to restart.
    let run_json = || -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(home.join("run.json")).unwrap_or_default())
            .unwrap_or_default()
    };
    assert_eq!(run_json()["version"], env!("CARGO_PKG_VERSION"));
    std::fs::write(&restart, "updated to 9.9.9\n").unwrap();
    let s = t.aiq(&["status"]);
    assert!(
        s.json["run"]["aiq"]["alarm"]
            .as_str()
            .unwrap_or("")
            .contains("9.9.9"),
        "{}",
        s.stdout
    );
    std::fs::remove_file(&restart).unwrap();

    // Any replacement of the run's exe file restarts the run on it, with no
    // restart file: an update made some other way still reaches the run
    // (2026-12-05: a run kept an old version for 12 hours).
    std::fs::remove_file(home.join("installed")).unwrap();
    let x = std::env::consts::EXE_SUFFIX;
    let bin = t.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join(format!("aiq{x}"));
    std::fs::copy(common::BIN, &exe).unwrap();
    let _ = std::fs::remove_file(&beat);
    let run = t
        .exe_cmd(
            &exe,
            &t.repo,
            &["run", "--interval", "1", "--ticks", "12"],
            &[],
        )
        .spawn()
        .unwrap();
    wait_for("the bin copy's run", || {
        beat.exists()
            && run_json()["exe"]
                .as_str()
                .is_some_and(|e| e.contains("bin"))
    });
    let pid = run_json()["pid"].clone();
    std::thread::sleep(Duration::from_millis(1100));
    std::fs::rename(&exe, bin.join(format!("aiq.previous{x}"))).unwrap();
    std::fs::copy(common::BIN, &exe).unwrap();
    // A new build has its own modified time (a copy keeps the source's on
    // Windows, and this one is the same build).
    std::fs::OpenOptions::new()
        .write(true)
        .open(&exe)
        .unwrap()
        .set_modified(std::time::SystemTime::now())
        .unwrap();
    wait_for("the run to restart on the new file", || {
        let p = run_json()["pid"].clone();
        !p.is_null() && p != pid
    });
    let o = common::wait(run);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    // The test's own aiq is this PC's aiq again for the rest.
    std::fs::remove_file(home.join("installed")).unwrap();

    // aiq run reads its config again each tick: a file that stops reading
    // raises a standing alarm (the run keeps its last good values), and the
    // fixed file clears it, with no restart.
    let live = t.dir.join("live.cfg");
    std::fs::write(&live, "tick_seconds = 1\n").unwrap();
    let l = live.to_string_lossy().to_string();
    let _ = std::fs::remove_file(&beat);
    let mut run = t
        .aiq_cmd(&t.repo, &["run", "--config", &l, "--ticks", "60"], &[])
        .spawn()
        .unwrap();
    wait_for("the run to start", || beat.exists());
    let alarm = || {
        t.aiq(&["status"]).json["needs_you"]
            .as_array()
            .is_some_and(|a| a.iter().any(|n| n["kind"] == "config"))
    };
    std::fs::write(&live, "tick_seconds = 1\nboot_budjet = 5000\n").unwrap();
    wait_for("the config alarm", alarm);
    std::fs::write(&live, "tick_seconds = 1\nboot_budget = 5000\n").unwrap();
    wait_for("the alarm to clear", || !alarm());
    // A value saved on the dashboard (aiq.db) reaches the running run the
    // same way, with no restart: it logs the reload naming the key.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let project = t.repo.file_name().unwrap().to_string_lossy().to_string();
    db.execute(
        "INSERT INTO kv(project, key, value) VALUES (?1, 'setting:review_diff_lines', '5000')",
        [&project],
    )
    .unwrap();
    wait_for("the run to reload the dashboard's value", || {
        db.query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'config' AND to_state = 'reloaded'
             AND data LIKE '%review_diff_lines%'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            > 0
    });
    let _ = run.kill();
    let _ = run.wait();

    // A tracker call that hangs (2026-12-04: the samples, and the heartbeat
    // written on the same thread, stopped for up to 26 minutes): the
    // heartbeat goes on, so aiq never looks dead while a sample waits.
    let flag = t.dir.join("ait.slow");
    std::fs::write(&flag, "").unwrap();
    let real = common::ait_exe();
    let slow = common::slowait();
    std::fs::write(
        &live,
        format!("tick_seconds = 1\nait = \"{}\"\n", slow.display()),
    )
    .unwrap();
    let _ = std::fs::remove_file(&beat);
    let f = flag.to_string_lossy().to_string();
    let mut run = t
        .aiq_cmd(
            &t.repo,
            &["run", "--config", &l, "--ticks", "600"],
            &[("SLOWAIT_REAL", &real), ("SLOWAIT_FLAG", &f)],
        )
        .spawn()
        .unwrap();
    wait_for("the run to start", || beat.exists());
    let read = || std::fs::read_to_string(&beat).unwrap_or_default();
    let first = read();
    wait_for("the heartbeat to move on while ait hangs", || {
        let now = read();
        !now.is_empty() && now != first
    });
    let _ = run.kill();
    let _ = run.wait();
}
