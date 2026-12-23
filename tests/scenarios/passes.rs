//! What a scheduling pass costs does not grow with the number of ready
//! issues or worktrees, and a project command that keeps failing is paused
//! and said once instead of run again in every pass.

use crate::common::{self, T};

/// Puts slowait in front of the real ait, so its calls are logged.
fn logged(t: &T) {
    let cfg: String = std::fs::read_to_string(t.cfg())
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("ait ="))
        .map(|l| format!("{l}\n"))
        .collect();
    let slow = format!("ait = \"{}\"\n", common::slowait().display());
    std::fs::write(t.cfg(), slow + &cfg).unwrap();
}

#[test]
fn a_pass_over_many_ready_issues_and_worktrees_starts_few_programs() {
    const MANY: usize = 40;
    let t = T::tenant("manyready");
    t.with_engine("workers = 1\nframe_jobs = on\n");
    logged(&t);
    std::fs::write(t.dir.join("engine.ctl"), "frame plan answer: Red.\n").unwrap();
    let ids: Vec<String> = (0..MANY)
        .map(|n| {
            t.ait_ok(&["add", "APP", &format!("Item {n}"), "--state", "ready"])["issue"]["id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    t.ait_ok(&["note", &ids[3], "question: which colour?"]);
    t.ait_ok(&["note", &ids[5], "question: which size?"]);
    // ait's times have one second: the answer is later for sure.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    t.ait_ok(&["note", &ids[5], "answer: Large."]);
    for id in ids.iter().skip(MANY / 2) {
        let dir = t.dir.join("demo.worktrees").join(format!("task-{id}"));
        let dir = dir.to_string_lossy().to_string();
        let branch = format!("task/{id}");
        t.git(&["worktree", "add", "-q", "-b", &branch, &dir, "main"]);
    }
    let (calls, traces) = (t.dir.join("ait.calls"), t.dir.join("git.trace"));
    std::fs::create_dir_all(&traces).unwrap();
    let real = common::ait_exe();
    let o = t.aiq_env(
        &["tick"],
        &[
            ("SLOWAIT_REAL", real.as_str()),
            ("SLOWAIT_LOG", calls.to_str().unwrap()),
            ("GIT_TRACE2_EVENT", traces.to_str().unwrap()),
        ],
    );
    let frames: Vec<String> = t
        .engine_calls_at_least(1)
        .into_iter()
        .filter(|c| c.contains("session=aiq-frame"))
        .collect();
    assert_eq!(frames.len(), 1, "{frames:?}\n{}", o.stdout);
    assert!(
        frames[0].starts_with(&format!("issue={} ", ids[3])),
        "{frames:?}"
    );
    let calls = std::fs::read_to_string(&calls).unwrap();
    assert!(calls.lines().count() < MANY, "ait calls:\n{calls}");
    let looked = std::fs::read_dir(&traces)
        .unwrap()
        .filter_map(|e| std::fs::read_to_string(e.unwrap().path()).ok())
        .filter(|s| s.contains("task-") || s.contains("refs/heads/task/"))
        .count();
    assert!(looked < 5, "{looked} git calls looked at a waiting folder");
}

#[test]
fn a_test_listing_that_keeps_failing_is_paused_and_said_once() {
    let t = T::tenant("badlisting");
    let exe = common::testgate();
    t.with_engine(&format!(
        "workers = 1\ntest_keys = \"{}\" --list \"{}\"\n",
        exe.display(),
        t.dir.join("missing.txt").display()
    ));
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
        t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "done");
        // Three issues prove it is the command; the fourth does not run it.
        let events = t.events(&id, "test_keys", "failed");
        assert_eq!(events.len(), usize::from(n < 3), "{n}: {events:?}");
        let s = t.aiq_cfg(&["status"]);
        let broken = s.json["broken_commands"].as_array().unwrap();
        assert_eq!(broken.len(), usize::from(n >= 2), "{n}: {}", s.stdout);
    }
    let s = t.aiq_cfg(&["status"]);
    let b = &s.json["broken_commands"][0];
    assert_eq!(b["command"], "test_keys");
    assert_eq!(b["count"], 3);
    assert!(b["paused_until"].is_string(), "{b}");
}

#[test]
fn a_failed_listing_is_not_repeated_while_the_build_waits() {
    let t = T::tenant("listonce");
    let exe = common::testgate();
    t.with_engine(&format!(
        "workers = 1\ntest_keys = \"{}\" --list \"{}\"\n",
        exe.display(),
        t.dir.join("missing.txt").display()
    ));
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write a.txt x\nbuild commit\nbuild check test:Door.Opens\nbuild sleep 2\n\
         verify verdict pass\n",
    )
    .unwrap();
    // The review lane fills while it builds, so the finished build waits.
    let id = t.ready("Door", "it opens");
    t.tick_until(&[], |_| !t.engine_calls().is_empty());
    let lane = t.dir.join("ait.cfg");
    std::fs::write(&lane, "wip.in_review = 1\n").unwrap();
    let lane = lane.to_string_lossy().to_string();
    let env = [("AIT_CONFIG", lane.as_str())];
    let x = t.ait_ok(&["add", "APP", "In review", "--criteria", "criterion 1"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let sha = t.branch_commit(&format!("task/{x}"), &[("x.txt", "x\n")]);
    t.submit(&x, &sha, &["test:X.Works"]);
    let rev =
        t.ait_ok(&["add", "APP", "Review x", "--type", "review", "--parent", &x])["issue"]["id"]
            .as_str()
            .unwrap()
            .to_string();
    t.ait_ok(&["claim", &rev, "--as", "r1"]);
    t.tick_until(&env, |_| !t.events(&id, "test_keys", "failed").is_empty());
    for _ in 0..4 {
        t.aiq_env(&["tick"], &env);
    }
    let events = t.events(&id, "test_keys", "failed");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["tip"].as_str().map(str::len), Some(40));
    let runs = std::fs::read_dir(t.dir.join("demo").join(".git/aiq/runs"))
        .unwrap()
        .filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().contains("testkeys")
        })
        .count();
    assert_eq!(runs, 1);
}
