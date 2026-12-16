//! A test that fails most of a project's gates is the gate's to fix: a red
//! of only such tests is not charged, and the owner is asked once.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

fn db(t: &T) -> rusqlite::Connection {
    rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap()
}

/// Seeds earlier real gate runs, oldest first: `(members, failed)`; a run
/// with no failed test is green.
fn seed_runs(t: &T, runs: &[(&[&str], &[&str])]) {
    let db = db(t);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    for (i, (members, failed)) in runs.iter().enumerate() {
        let data =
            serde_json::json!({"members": members, "failed": failed, "tree": format!("t{i}")});
        db.execute(
            "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
             VALUES (?1, 'demo', NULL, 'gate', ?2, ?3)",
            rusqlite::params![
                now - 3_600_000 + i as i64,
                if failed.is_empty() { "green" } else { "red" },
                data.to_string()
            ],
        )
        .unwrap();
    }
}

fn broken_events(t: &T, to: &str) -> i64 {
    db(t)
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'gate' AND to_state = ?1",
            [to],
            |r| r.get(0),
        )
        .unwrap()
}

const DOOR: &[&str] = &["Door.Works"];

/// Four earlier reds of `Door.Works` on two issues: with one more it fails
/// 5 of the last 10 runs.
fn four_reds(t: &T) {
    seed_runs(
        t,
        &[
            (&["APP-9-01"], DOOR),
            (&["APP-9-02"], &[]),
            (&["APP-9-02"], DOOR),
            (&["APP-9-03"], &[]),
            (&["APP-9-03"], DOOR),
            (&["APP-9-04"], DOOR),
        ],
    );
}

fn red_on_door(t: &T) {
    std::fs::write(t.ctl(), "exit 1\nfail Door.Works\n").unwrap();
}

#[test]
fn a_test_that_fails_most_gates_is_not_charged_and_asks_the_owner_once() {
    // One project's test failed 11 of 14 gates in a day, on 5 issues, and
    // every change went back to rework after its one free retry
    // (2026-12-16). A red of only such a test waits, uncharged.
    let t = T::tenant("broken");
    four_reds(&t);
    red_on_door(&t);
    let (a, _) = t.reviewed("A", &[("ra.txt", "ra\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &a);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap()
            .contains("Door.Works fails most of this project's gates"),
        "{}",
        o.stdout
    );
    assert_eq!(t.issue(&a)["issue"]["state"], "in_review");
    // A second issue red on it raises no second item.
    let (b, _) = t.reviewed("B", &[("rb.txt", "rb\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["state"], "waiting", "{}", o.stdout);
    assert_eq!(broken_events(&t, "broken-test"), 1);
    let srv = t.serve();
    let p = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let w = srv.json(&format!("/api/{p}/waits"));
    let items: Vec<&serde_json::Value> = w["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "Broken test")
        .collect();
    assert_eq!(items.len(), 1, "{w}");
    assert_eq!(items[0]["title"], "Door.Works");
}

#[test]
fn a_test_that_fails_fewer_gates_is_charged_as_before() {
    // Four failures in ten runs is not "most": the red is the branch's.
    let t = T::tenant("notbroken");
    seed_runs(
        &t,
        &[
            (&["APP-9-01"], DOOR),
            (&["APP-9-02"], DOOR),
            (&["APP-9-03"], DOOR),
            (&["APP-9-04"], &[]),
        ],
    );
    red_on_door(&t);
    let (a, _) = t.reviewed("A", &[("ra.txt", "ra\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["cause"], "gate-red", "{}", o.stdout);
    assert_eq!(broken_events(&t, "broken-test"), 0);
}

#[test]
fn one_submission_failing_again_and_again_is_its_own() {
    // Five failures that all share one issue say nothing about the test.
    let t = T::tenant("onesub");
    std::fs::write(t.ctl(), "exit 1\nfail Door.Works\n").unwrap();
    let (a, _) = t.reviewed("A", &[("ra.txt", "ra\n")], &["test:A.Works"]);
    seed_runs(
        &t,
        &[
            (&[a.as_str()], DOOR),
            (&[a.as_str()], DOOR),
            (&[a.as_str()], DOOR),
            (&[a.as_str()], DOOR),
        ],
    );
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["cause"], "gate-red", "{}", o.stdout);
    assert_eq!(broken_events(&t, "broken-test"), 0);
}

#[test]
fn a_red_that_also_fails_another_test_is_not_the_gates() {
    // Only a red whose every failed test is broken is the gate's.
    let t = T::tenant("mixed");
    four_reds(&t);
    std::fs::write(t.ctl(), "exit 1\nfail Door.Works\nfail Cart.Adds\n").unwrap();
    let (a, _) = t.reviewed("A", &[("ra.txt", "ra\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["cause"], "gate-red", "{}", o.stdout);
    assert_eq!(broken_events(&t, "broken-test"), 0);
}

#[test]
fn the_broken_test_rule_can_be_turned_off() {
    let t = T::tenant("brokenoff");
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}broken_test_fails = 0\n")).unwrap();
    four_reds(&t);
    red_on_door(&t);
    let (a, _) = t.reviewed("A", &[("ra.txt", "ra\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["cause"], "gate-red", "{}", o.stdout);
}

#[test]
fn a_broken_test_that_passes_again_clears_and_the_waiting_issue_lands() {
    // Once the test fails fewer than half the gates, it is not broken any
    // more: the item clears, and the issue that waited is gated and lands.
    let t = T::tenant("recovers");
    four_reds(&t);
    red_on_door(&t);
    let (a, _) = t.reviewed("A", &[("ra.txt", "ra\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["state"], "waiting", "{}", o.stdout);
    // The test is fixed: later gates pass.
    seed_runs(
        &t,
        &[
            (&["APP-9-05"], &[]),
            (&["APP-9-06"], &[]),
            (&["APP-9-07"], &[]),
            (&["APP-9-08"], &[]),
            (&["APP-9-09"], &[]),
            (&["APP-9-10"], &[]),
        ],
    );
    std::fs::write(t.ctl(), "").unwrap();
    db(&t)
        .execute(
            "UPDATE kv SET value = json_set(value, '$.until', 0) WHERE key LIKE 'envred:%'",
            [],
        )
        .unwrap();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["state"], "published", "{}", o.stdout);
    assert_eq!(broken_events(&t, "broken-test-cleared"), 1);
}
