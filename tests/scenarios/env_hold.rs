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
