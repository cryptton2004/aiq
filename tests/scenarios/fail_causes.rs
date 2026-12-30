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

fn causes(t: &T, kind: &str) -> Vec<String> {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.prepare(
        "SELECT json_extract(data, '$.fail_cause') FROM jobs WHERE kind = ?1
         AND state != 'ok' ORDER BY id",
    )
    .unwrap()
    .query_map([kind], |r| r.get::<_, Option<String>>(0))
    .unwrap()
    .filter_map(|r| r.unwrap())
    .collect()
}

/// A build stopped at a token limit and then over a file three lines too
/// long was blocked as "stopped twice" (2026-12-24): the two had nothing to
/// do with each other.
#[test]
fn two_unrelated_stops_do_not_block_an_issue() {
    let t = T::tenant("unrelated");
    t.with_engine("workers = 1\nstall_minutes = 2\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build sleep 30\non 2 build exit 0\non 3 build write a.txt x\n\
         on 3 build commit\non 3 build check test:Works.Ok\n",
    )
    .unwrap();
    let a = t.ready("Add a", "a is there");
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    t.tick_until(&fast, |_| t.issue(&a)["issue"]["state"] == "in_review");
    assert_eq!(causes(&t, "build"), ["stalled", "no-commit"]);
}

#[test]
fn four_stops_of_different_causes_block_it() {
    let t = T::tenant("fourcauses");
    t.with_engine(
        "workers = 1\nstall_minutes = 2\nneeds_you_max = 100\nbuild_tokens_max = 5000000\n",
    );
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build sleep 30\non 2 build say nothing to do\non 3 build exit 3\n\
         on 4 build usage 9000000\non 4 build sleep 30\n",
    )
    .unwrap();
    let a = t.ready("Add a", "a is there");
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    t.tick_until(&fast, |_| t.issue(&a)["issue"]["state"] == "blocked");
    let why = t.issue(&a)["issue"]["reason"].to_string();
    assert!(why.contains("build stopped 4 times: "), "{why}");
}

/// A review that ends early says why, and `aiq stats` counts it.
#[test]
fn a_review_that_ends_early_names_its_cause() {
    let t = T::tenant("reviewcause");
    t.with_engine("workers = 1\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write a2.txt x\nbuild commit\nbuild check test:Works.Ok\n\
         on 2 verify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Add a", "a is there");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    assert_eq!(causes(&t, "verify"), ["no-verdict"]);
    let o = t.aiq_cfg(&["stats"]);
    let n = &o.json["projects"][0]["failures"]["reviews"]["no-verdict"];
    assert_eq!(*n, 1, "{}", o.stdout);
}
