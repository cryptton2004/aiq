//! Every failed build says why, as one cause, and `aiq stats` tallies them.

use crate::common::T;

/// Retros counted 11, then 47 failed builds and could not say why: the
/// records only held outcomes (2026-12-13, 2026-12-14).
#[test]
fn a_failed_build_keeps_its_cause_and_stats_count_it() {
    let t = T::tenant("failcauses");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    // It never commits: two stops, then it waits on the owner.
    std::fs::write(t.dir.join("engine.ctl"), "build say nothing to do\n").unwrap();
    let a = t.ready("Add a", "a is there");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "blocked");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let causes: Vec<String> = db
        .prepare("SELECT json_extract(data, '$.fail_cause') FROM jobs WHERE kind = 'build'")
        .unwrap()
        .query_map([], |r| r.get::<_, Option<String>>(0))
        .unwrap()
        .filter_map(|r| r.unwrap())
        .collect();
    assert_eq!(causes, ["no-commit", "no-commit"], "{causes:?}");
    let o = t.aiq_cfg(&["stats"]);
    assert_eq!(
        o.json["projects"][0]["failures"]["builds"]["no-commit"], 2,
        "{}",
        o.stdout
    );
}
