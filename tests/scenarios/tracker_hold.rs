//! A tracker problem outside the gate (an issue finished in the tracker
//! whose work is not on main) fails every gate's tracker check: every gate
//! waits, nobody is charged, a batch is not split, and one Needs-you item
//! names the issue until aiq's own `ait check --git` stops naming it.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

#[test]
fn a_tracker_problem_outside_the_gate_holds_gates_until_ait_is_fixed() {
    // An issue was closed as done without landing, and every gate failed
    // the tracker check, re-gated every 35 minutes (2026-12-19).
    let t = T::tenant("trackhold");
    let x = t.ready("Closed by hand", "it works");
    t.ait_as("someone", &["claim", &x]);
    t.ait_as(
        "someone",
        &["done", &x, "--summary", "s", "--gen", "1", "--force"],
    );
    std::fs::write(
        t.ctl(),
        format!(
            "exit 1\nsay   FAIL   ait check (0:01, exit 1)\nsay === ait check: FAIL ===\n\
             say DONE_NOT_MERGED {x} is done but not merged\n"
        ),
    )
    .unwrap();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    for id in [&a, &b] {
        let r = row(&o, id);
        assert_eq!(r["state"], "waiting", "{}", o.stdout);
        assert_eq!(r["cause"], "gate-environment", "{}", o.stdout);
        assert_eq!(t.issue(id)["issue"]["state"], "in_review", "not charged");
    }
    assert_eq!(t.gate_calls().len(), 1, "one batch gate, not split");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let splits: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'batch' AND to_state = 'split'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(splits, 0);
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(needs.contains(&format!("names {x} too")), "{needs}");

    // Due again while ait still names it: no gate runs.
    let due = || {
        db.execute(
            "UPDATE kv SET value = json_set(value, '$.next', 0) WHERE key = 'env_broken'",
            [],
        )
        .unwrap();
    };
    due();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["state"], "waiting", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 1, "not gated while ait names it");

    // The owner fixes the tracker; on the next check the gates go on.
    t.ait_ok(&[
        "state",
        &x,
        "dropped",
        "--reason",
        "closed by mistake",
        "--force",
    ]);
    std::fs::write(t.ctl(), "").unwrap();
    due();
    let o = t.aiq_cfg(&["tick"]);
    for id in [&a, &b] {
        assert_eq!(row(&o, id)["state"], "published", "{}", o.stdout);
    }
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(!needs.contains(&x), "{needs}");
}

#[test]
fn a_tracker_red_aiq_cannot_see_is_tried_again_by_time() {
    // The gate's tracker check names an issue aiq's own check does not:
    // aiq cannot tell when it is fixed, so it tries the gate again after
    // 15 minutes, then 30, and the item stays meanwhile.
    let t = T::tenant("trackholdtime");
    std::fs::write(
        t.ctl(),
        "exit 1\nsay   FAIL   ait check (0:01, exit 1)\nsay === ait check: FAIL ===\n\
         say DONE_NOT_MERGED APP-77-01 is done but not merged\n",
    )
    .unwrap();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["state"], "waiting", "{}", o.stdout);
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(needs.contains("does not see it"), "{needs}");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["state"], "waiting", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 1, "held, not gated");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "UPDATE kv SET value = json_set(value, '$.next', 0) WHERE key = 'env_broken'",
        [],
    )
    .unwrap();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["state"], "waiting", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 2, "tried once more");
    let wait: i64 = db
        .query_row(
            "SELECT json_extract(value, '$.next') - json_extract(value, '$.since') FROM kv
             WHERE key = 'env_broken'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wait, 30 * 60_000, "the wait doubles");
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(needs.contains("APP-77-01"), "{needs}");
    assert_eq!(t.issue(&a)["issue"]["state"], "in_review", "not charged");
}
