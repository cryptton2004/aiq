//! aiq checks finished work on current main itself, before a review or a
//! gate is spent on it, and an issue gets two red gates before it waits.

use crate::common::{self, T};

/// A tenant with an engine that builds `file`, and `pregate` and `recheck`
/// commands following `pregate.ctl` and `recheck.ctl`.
fn tenant(name: &str, file: &str, pregate: &str, more: &str) -> T {
    let t = T::tenant(name);
    let exe = common::testgate();
    let line = |f: &str| format!("\"{}\" \"{}\"", exe.display(), t.dir.join(f).display());
    t.with_engine(&format!(
        "workers = 1\npregate = {}\nrecheck = {}\n{more}",
        line("pregate.ctl"),
        line("recheck.ctl")
    ));
    std::fs::write(t.dir.join("pregate.ctl"), pregate).unwrap();
    std::fs::write(t.dir.join("recheck.ctl"), "").unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "on 1 build write {file} x\non 2 build write fixed.txt x\n\
             build commit\nbuild check test:Door.Opens\nverify verdict pass\n"
        ),
    )
    .unwrap();
    t
}

fn runs(t: &T, name: &str) -> usize {
    std::fs::read_to_string(t.dir.join(format!("{name}.ctl.calls")))
        .unwrap_or_default()
        .lines()
        .count()
}

fn done(t: &T, id: &str) {
    t.tick_until(&[], |_| t.issue(id)["issue"]["state"] == "done");
}

/// What the check said, per finished check of `id`.
fn said(t: &T, id: &str) -> Vec<String> {
    t.events(id, "build", "prechecked")
        .iter()
        .map(|e| e["result"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[test]
fn work_that_fails_the_quick_check_goes_back_without_a_review() {
    let ctl = "redwithout tests/Door.cs fixed.txt Size.Check\n";
    let t = tenant("preback", "tests/Door.cs", ctl, "");
    let a = t.ready("Door", "it opens");
    done(&t, &a);
    assert_eq!(said(&t, &a), ["change fails", "passed"]);
    let calls = t.engine_calls();
    let reviews = calls
        .iter()
        .filter(|c| c.contains("session=aiq-verify"))
        .count();
    assert_eq!(calls.len() - reviews, 2, "built twice: {calls:?}");
    assert_eq!(reviews, 1, "reviewed once: {calls:?}");
    assert_eq!(t.gate_calls().len(), 1);
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{a}.2"))).unwrap();
    assert!(brief.contains("Size.Check"), "{brief}");
    assert!(brief.contains("passes on main"), "{brief}");
}

#[test]
fn a_check_that_fails_on_main_too_or_on_the_machine_blames_nobody() {
    for (name, ctl) in [
        ("premain", "exit 1\nfail Old.Break\n"),
        ("premachine", "exit 1\nmachine no database\n"),
    ] {
        let t = tenant(name, "a1.txt", ctl, "");
        // Main is asked about the failed tests alone, by `recheck`.
        std::fs::write(t.dir.join("recheck.ctl"), ctl).unwrap();
        let a = t.ready("Door", "it opens");
        done(&t, &a);
        assert_eq!(said(&t, &a), ["undecided"], "{name}");
        let builds = t
            .engine_calls()
            .iter()
            .filter(|c| c.contains("session=aiq-build"))
            .count();
        assert_eq!(builds, 1, "{name}");
    }
}

#[test]
fn a_new_file_named_like_an_old_test_does_not_make_mains_failure_the_changes() {
    let ctl = "exit 1\nfail Door.Shuts\n";
    let t = tenant("prenamed", "Door.md", ctl, "");
    std::fs::write(t.dir.join("recheck.ctl"), ctl).unwrap();
    let a = t.ready("Door", "it opens");
    done(&t, &a);
    assert_eq!(said(&t, &a), ["undecided"]);
}

#[test]
fn a_failure_main_is_known_to_have_blames_nobody() {
    let t = tenant("preknown", "a1.txt", "exit 1\nfail Old.Break\n", "");
    // Main failed this test when it was last asked; `recheck` alone would
    // say it passes there.
    let tree = t.git(&["rev-parse", "main^{tree}"]);
    t.aiq_cfg(&["status"]);
    let known = serde_json::json!({"tree": tree, "at": 1, "tests": ["Old.Break"]});
    rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db"))
        .unwrap()
        .execute(
            "INSERT INTO kv (project, key, value) VALUES ('demo', 'main_tried', ?1)",
            [known.to_string()],
        )
        .unwrap();
    let a = t.ready("Door", "it opens");
    done(&t, &a);
    let e = t.events(&a, "build", "prechecked");
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0]["result"], "undecided");
    let why = e[0]["reason"].as_str().unwrap();
    assert!(why.contains("main is known to fail Old.Break"), "{why}");
}

#[test]
fn a_check_that_never_ends_lets_the_work_go_on() {
    let t = tenant("preslow", "a1.txt", "sleep 30\n", "pregate_minutes = 1\n");
    let a = t.ready("Door", "it opens");
    // Minutes are 4 s here.
    t.tick_until(&[("AIQ_TEST_MINUTE_MS", "4000")], |_| {
        t.issue(&a)["issue"]["state"] == "done"
    });
    assert_eq!(said(&t, &a), ["undecided"]);
}

#[test]
fn a_check_that_keeps_running_out_of_time_is_skipped_and_said() {
    let ctl = "failnow Door.Shuts\nsleep 30\n";
    let t = tenant("prepause", "a1.txt", ctl, "pregate_minutes = 1\n");
    let env = [("AIQ_TEST_MINUTE_MS", "2000")];
    for n in 0..4 {
        std::fs::write(
            t.dir.join("engine.ctl"),
            format!(
                "build write f{n}.txt x\nbuild commit\nbuild check test:Door.Opens\n\
                 verify verdict pass\n"
            ),
        )
        .unwrap();
        let id = t.ready(&format!("Door {n}"), "it opens");
        t.tick_until(&env, |_| !said(&t, &id).is_empty());
        let e = t.events(&id, "build", "prechecked").remove(0);
        let why = e["reason"].as_str().unwrap().to_string();
        assert_eq!(e["result"], "undecided", "{e}");
        let skipped = why.starts_with("not run: `pregate` keeps failing");
        assert_eq!(skipped, n == 3, "{n}: {why}");
        assert_eq!(
            why.contains("had failed by then: Door.Shuts"),
            n < 3,
            "{why}"
        );
        t.tick_until(&env, |_| t.issue(&id)["issue"]["state"] == "done");
    }
    let n = t.aiq_cfg(&["stats"]).json["projects"][0]["prechecks"].clone();
    assert_eq!(
        (&n["runs"], &n["undecided_by"]["time"], &n["skipped"]),
        (&3.into(), &3.into(), &1.into()),
        "{n}"
    );
    let s = t.aiq_env(&["status"], &env);
    assert_eq!(s.json["broken_commands"][0]["command"], "pregate");
}

#[test]
fn a_new_test_that_fails_now_and_then_goes_back_before_review() {
    let t = tenant("preburn", "tests/Door.cs", "", "");
    // The new test fails its third run, and passes from then on.
    std::fs::write(t.dir.join("recheck.ctl"), "redonrun 3 Door.Opens\n").unwrap();
    let a = t.ready("Door", "it opens");
    done(&t, &a);
    assert_eq!(said(&t, &a), ["change fails", "passed"]);
    assert_eq!(runs(&t, "recheck"), 3 + 5);
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{a}.2"))).unwrap();
    assert!(brief.contains("does not pass every time"), "{brief}");
}

#[test]
fn the_check_holds_no_worker_slot() {
    let t = tenant("preslot", "a1.txt", "", "");
    let go = t.dir.join("go.txt");
    std::fs::write(
        t.dir.join("pregate.ctl"),
        format!("waitfile {}\n", go.display()),
    )
    .unwrap();
    let a = t.ready("One", "it opens");
    let b = t.ready("Two", "it opens");
    // One worker: the second build starts while the first is being checked.
    // These ticks run with no pipes: on Windows the check inherits them, so
    // reading a tick's output would wait for the check to end.
    let c = t.cfg().to_string_lossy().to_string();
    let start = std::time::Instant::now();
    let second = format!("issue={b} ");
    while !t.engine_calls().iter().any(|c| c.starts_with(&second)) {
        assert!(start.elapsed().as_secs() < 25, "{:?}", t.engine_calls());
        let status = t
            .aiq_cmd(&t.repo, &["tick", "--config", &c], &[])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let ended = t.events(&a, "build", "prechecked");
    assert!(ended.is_empty(), "{ended:?}");
    std::fs::write(&go, "").unwrap();
    done(&t, &a);
    done(&t, &b);
}

#[test]
fn a_second_red_gate_of_an_issue_waits_for_the_owner() {
    // Two different failures, and a failed review does not count.
    let t = T::tenant("twotries");
    t.with_engine("workers = 1\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write a1.txt 1\non 2 build write a2.txt 2\non 3 build write a3.txt 3\n\
         build commit\nbuild check test:A.Works\nverify verdict pass\n",
    )
    .unwrap();
    std::fs::write(
        t.ctl(),
        "redwithout a1.txt a2.txt First.Fails\nredwithout a2.txt a3.txt Second.Fails\n",
    )
    .unwrap();
    let a = t.ready("A", "it works");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "blocked");
    assert_eq!(t.gate_calls().len(), 2);
    let reason = t.issue(&a)["issue"]["reason"].to_string();
    assert!(reason.contains("Second.Fails"), "{reason}");
    assert!(reason.contains("wake: owner"), "{reason}");
}
