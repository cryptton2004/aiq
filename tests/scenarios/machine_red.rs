//! A project says when a red is its machine's, not the change's: by the
//! gate's own `environment.txt`, or by words in its config. Neither red is
//! charged; the issue waits and is gated again.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

#[test]
fn a_red_the_gate_reports_as_the_machines_is_not_charged() {
    let t = T::tenant("machinered");
    std::fs::write(
        t.ctl(),
        "exit 1\nfail Cart.Adds\nmachine the build agent lost its network\n",
    )
    .unwrap();
    let (id, _) = t.reviewed("Cart", &[("c.txt", "c\n")], &["test:Cart.Adds"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert_eq!(r["cause"], "gate-environment", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap_or("")
            .contains("the build agent lost its network"),
        "{}",
        o.stdout
    );
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");
    let red = &t.events(&id, "gate", "red")[0];
    assert_eq!(red["class"], "environment", "{red}");
}

#[test]
fn a_red_naming_a_projects_machine_words_is_not_charged() {
    let t = T::tenant("machinewords");
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str("environment_words = lock held, , timeout dialing\n");
    std::fs::write(t.cfg(), cfg).unwrap();
    std::fs::write(
        t.ctl(),
        "exit 1\nsay   FAIL   Tests (0:12, exit 1)\nsay === Tests: FAIL; the last lines ===\n\
         say error: cache LOCK HELD by another run\n",
    )
    .unwrap();
    let (id, _) = t.reviewed("Shop", &[("s.txt", "s\n")], &["test:Shop.Opens"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["cause"], "gate-environment", "{}", o.stdout);
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");
}

#[test]
fn a_test_process_crash_at_a_memory_peak_is_the_machines() {
    // A batch red on a self-test that "got -1073740791" (0xC0000409, a
    // process crash) with commit at 96-97% was classed the branch's
    // (2026-12-20).
    let t = T::tenant("crashpeak");
    std::fs::write(
        t.ctl(),
        "exit 1\nfail Tools.SelfTest\nsay   FAIL   Tests (0:12, exit 1)\n\
         say === Tests: FAIL; the last lines ===\n\
         say error: Tools.SelfTest: expected exit 1, got -1073740791\n",
    )
    .unwrap();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Works"]);
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    db.execute(
        "INSERT INTO samples(at_ms, project, data) VALUES (?1, '*', ?2)",
        rusqlite::params![
            now - 1_000,
            r#"{"mem": 97, "commit_free_mb": 1300,
            "outside": {"name": "llama-server", "count": 1, "mb": 9216}}"#
        ],
    )
    .unwrap();
    let o = t.aiq_cfg(&["tick"]);
    let class: String = db
        .query_row(
            "SELECT json_extract(data, '$.class') FROM events WHERE kind = 'gate'
             AND to_state = 'red' ORDER BY seq LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(class, "environment", "{}", o.stdout);
    assert!(
        o.stdout
            .contains("the largest program outside aiq's jobs: llama-server, 9.0 GB"),
        "{}",
        o.stdout
    );
    for id in [&a, &b] {
        assert_eq!(t.issue(id)["issue"]["state"], "in_review", "{}", o.stdout);
    }
}

#[test]
fn a_crash_code_without_a_memory_peak_stays_the_branchs() {
    let t = T::tenant("crashnopeak");
    std::fs::write(
        t.ctl(),
        "exit 1\nfail Tools.SelfTest\nsay   FAIL   Tests (0:12, exit 1)\n\
         say === Tests: FAIL; the last lines ===\n\
         say error: Tools.SelfTest: expected exit 1, got -1073740791\n",
    )
    .unwrap();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["state"], "refused", "{}", o.stdout);
}
