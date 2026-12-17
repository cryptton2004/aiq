//! A tick answers a read it already made from memory, but never across a
//! gate run: what changed while the gate ran is read anew.

use crate::common::{self, T};

#[test]
fn a_change_submitted_again_during_its_gate_is_not_published_from_the_old_read() {
    let t = T::tenant("memo");
    let go = t.dir.join("go");
    std::fs::write(t.ctl(), format!("waitfile {}\n", go.display())).unwrap();
    let (id, old) = t.reviewed("Story", &[("s.txt", "s\n")], &["test:S.Works"]);
    let c = t.cfg().to_string_lossy().to_string();
    let tick = t
        .aiq_cmd(&t.repo, &["tick", "--config", &c], &[])
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while t.gate_calls().is_empty() {
        assert!(start.elapsed().as_secs() < 20, "the gate never started");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // While the gate runs, the builder submits a new tip, reviewed again.
    let wt = t.dir.join(format!("wt-task-{id}"));
    std::fs::write(wt.join("s.txt"), "s2\n").unwrap();
    t.git_in(&wt, &["commit", "-q", "-a", "-m", "rebuilt"]);
    let new = t.git_in(&wt, &["rev-parse", "HEAD"]);
    t.ait_ok(&["reopen", &id, "--reason", "rework"]);
    t.submit(&id, &new, &["test:S.Works"]);
    let rev = t.ait_ok(&["list", "--parent", &id, "--type", "review", "--all"])["issues"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let g = t.ait_ok(&["claim", &rev, "--as", "r1"])["claim"]["generation"].to_string();
    t.ait_ok(&[
        "done",
        &rev,
        "--summary",
        "ok",
        "--gen",
        &g,
        "--ran",
        "opus, high",
        "--as",
        "r1",
    ]);
    std::fs::write(&go, "").unwrap();
    let o = common::wait(tick);
    let r = o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id.as_str()))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout));
    assert_ne!(r["state"], "published", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap_or("")
            .contains("submitted again during the gate"),
        "{}",
        o.stdout
    );
    // Main never got the old tip.
    let log = t.git(&["log", "--format=%H", "main"]);
    assert!(!log.contains(&old), "{log}");
    // The next tick gates the new tip and publishes it.
    let o = t.aiq_cfg(&["tick"]);
    let log = t.git(&["log", "--format=%H", "main"]);
    assert!(log.contains(&new), "{}", o.stdout);
}
