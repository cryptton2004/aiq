//! The same red on different issues over an unchanged main is the gate's
//! environment, not the changes: main is proven afresh, every gate waits,
//! nobody more is charged, and the first green of main lets them go.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

const DOWN: &str = "exit 1\nsay   FAIL   Db tests (0:03, exit 1)\n\
    say === Db tests: FAIL; the last lines ===\nsay error: the test database is not there\n";

#[test]
fn a_red_main_passed_before_holds_every_gate_until_main_passes() {
    // After a restart the service a project's tests need was down: three
    // issues in a row were charged for it, and main's green came from the
    // cache (2026-12-18).
    let t = T::tenant("envhold");
    let (a, _) = t.reviewed("First", &[("first.txt", "f\n")], &["test:A.Works"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &a)["state"], "published");
    std::fs::write(t.ctl(), DOWN).unwrap();
    let (b, _) = t.reviewed("Second", &[("second.txt", "s\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(
        t.issue(&b)["issue"]["state"],
        "ready",
        "charged: {}",
        o.stdout
    );
    let (c, _) = t.reviewed("Third", &[("third.txt", "t\n")], &["test:C.Works"]);
    let calls = t.gate_calls().len();
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &c);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap_or("")
            .contains("environment is broken"),
        "{}",
        o.stdout
    );
    assert_eq!(t.issue(&c)["issue"]["state"], "in_review", "not charged");
    // C's gate, then main's own, run afresh (not from the cache).
    let main = t.main_sha();
    let gates = t.gate_calls();
    assert_eq!(gates.len(), calls + 2, "{gates:?}");
    assert!(gates.last().unwrap().starts_with(&format!("head={main}")));
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(needs.contains("environment is broken"), "{needs}");
    // Held: no gate runs while the wait lasts.
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &c)["state"], "waiting", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), calls + 2);
    // The machine is fixed; once the wait is due, main passes and C lands.
    std::fs::write(t.ctl(), "").unwrap();
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "UPDATE kv SET value = json_set(value, '$.next', 0) WHERE key = 'env_broken'",
        [],
    )
    .unwrap();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &c)["state"], "published", "{}", o.stdout);
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(!needs.contains("environment is broken"), "{needs}");
}

#[test]
fn tests_that_never_ran_are_not_the_branchs() {
    let t = T::tenant("notrun");
    std::fs::write(
        t.ctl(),
        "exit 1\nsay   FAIL   Functional tests (0:40, exit 1)\n\
         say === Functional tests: FAIL; the last lines ===\n\
         say NotExecuted Startup.TimesItsPhases\n",
    )
    .unwrap();
    let (id, _) = t.reviewed("Story", &[("s.txt", "s\n")], &["test:S.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["cause"], "gate-environment", "{}", o.stdout);
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");
}

fn set_kv(t: &T, sql: &str) {
    rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db"))
        .unwrap()
        .execute(sql, [])
        .unwrap();
}

/// A project whose main passed `Db.Works`, which now fails everywhere but
/// where `repaired.txt` is, so that every gate is held; and a waiting issue.
fn held(name: &str) -> (T, String) {
    let t = T::tenant(name);
    std::fs::write(t.ctl(), "passkey Db.Works\n").unwrap();
    let (a, _) = t.reviewed("First", &[("first.txt", "f\n")], &["test:A.Works"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &a)["state"], "published");
    std::fs::write(t.ctl(), "redunless repaired.txt Db.Works\n").unwrap();
    for n in ["second", "third"] {
        t.reviewed(n, &[(&format!("{n}.txt"), "x\n")], &["test:B.Works"]);
        t.aiq_cfg(&["tick"]);
    }
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(needs.contains("environment is broken"), "{needs}");
    (t, a)
}

#[test]
fn a_hold_is_tried_again_as_soon_as_main_changes() {
    let (t, _) = held("holdmoved");
    let gates = t.gate_calls().len();
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.gate_calls().len(), gates, "the same main waits its time");
    t.write("repaired.txt", "r\n");
    t.git(&["add", "repaired.txt"]);
    t.git(&["commit", "-qm", "repair by hand"]);
    let main = format!("head={}", t.main_sha());
    t.aiq_cfg(&["tick"]);
    assert!(
        t.gate_calls()[gates].starts_with(&main),
        "{:?}",
        t.gate_calls()
    );
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(!needs.contains("environment is broken"), "{needs}");
}

#[test]
fn a_hold_lets_only_the_fix_past_an_owed_full_run() {
    let (t, _) = held("holdowed");
    // A landing without a gate: main owes a full run.
    let (hot, _) = t.reviewed("Hot", &[("hot.txt", "h\n")], &["test:H.Works"]);
    let o = t.aiq_cfg(&["land-now", &hot]);
    assert_eq!(o.json["state"], "published", "{}", o.stdout);
    t.aiq_cfg(&["tick"]);
    let bug = t.ait_ok(&["list", "--type", "bug"])["issues"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let main = t.main_sha();
    let doc = t.branch_commit("doc", &[("doc.md", "d\n")]);
    let o = t.aiq_cfg(&["land", &doc]);
    assert_eq!(t.main_sha(), main, "it waits for the run: {}", o.stdout);
    let sha = t.branch_commit(&format!("task/{bug}"), &[("repaired.txt", "r\n")]);
    t.submit(&bug, &sha, &["test:Db.Works"]);
    t.review_passes(&bug);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &bug)["state"], "published", "{}", o.stdout);
}

#[test]
fn a_hold_lets_the_fix_for_main_through_once_a_try_shows_no_machine_cause() {
    let (t, _) = held("holdfix");
    let bugs = || t.ait_ok(&["list", "--type", "bug", "--all"])["issues"].clone();
    assert_eq!(bugs().as_array().unwrap().len(), 0);
    set_kv(
        &t,
        "UPDATE kv SET value = json_set(value, '$.next', 0) WHERE key = 'env_broken'",
    );
    t.aiq_cfg(&["tick"]);
    let bug = bugs()[0]["id"].as_str().unwrap().to_string();
    let body = t.issue(&bug)["issue"]["body"].to_string();
    assert!(body.contains("test:Db.Works"), "{body}");
    let sha = t.branch_commit(&format!("task/{bug}"), &[("repaired.txt", "r\n")]);
    t.submit(&bug, &sha, &["test:Db.Works"]);
    t.review_passes(&bug);
    // Another issue is ready too: only the fix is gated.
    let (other, _) = t.reviewed("Other", &[("other.txt", "o\n")], &["test:O.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &bug)["state"], "published", "{}", o.stdout);
    assert_eq!(row(&o, &other)["state"], "waiting", "{}", o.stdout);
    // Main changed, so it is proven at once and the rest goes on.
    t.tick_until(&[], |_| t.issue(&other)["issue"]["state"] == "done");
    assert_eq!(bugs().as_array().unwrap().len(), 1);
}
