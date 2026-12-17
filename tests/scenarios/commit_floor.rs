//! The free commit under which this PC's memory counts as full is a
//! setting (`gate_commit_floor_mb`), not a fixed 2 GB: a PC whose paging
//! file keeps commit low on purpose can lower it, and builds start again.

use crate::common::T;
use crate::workers::tick_starting_a_build;

/// Seeds this PC's last two machine samples: memory well under every hold,
/// `free` MB of commit free.
fn seed_commit(t: &T, free: f64) {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    db.execute("DELETE FROM samples WHERE project = '*'", [])
        .unwrap();
    for ago in [61_000, 1_000] {
        db.execute(
            "INSERT INTO samples(at_ms, project, data) VALUES (?1, '*', ?2)",
            rusqlite::params![
                now - ago,
                format!(r#"{{"mem": 50, "commit_free_mb": {free}}}"#)
            ],
        )
        .unwrap();
    }
}

#[test]
fn a_lower_commit_floor_lets_builds_start_again() {
    let t = T::tenant("floor");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    let _ = t.aiq_cfg(&["status"]);
    seed_commit(&t, 1_500.0);
    t.ready("Build me", "it is built");
    // 1.5 GB free is under the default floor of 2 GB: no build starts.
    let o = t.aiq_cfg(&["tick"]);
    assert!(o.stdout.contains("commit free"), "{}", o.stdout);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        t.engine_calls().is_empty(),
        "a build started under the floor"
    );
    // The owner lowers the floor for this PC: the same reading is fine.
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str("gate_commit_floor_mb = 1000\n");
    std::fs::write(t.cfg(), cfg).unwrap();
    seed_commit(&t, 1_500.0);
    tick_starting_a_build(&t);
}
