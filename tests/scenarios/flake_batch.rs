//! A batch red only on a known-flaky test blames no member: the same batch
//! is gated once more instead of being split. A second such red of the
//! same tree splits as before.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

/// Makes `Flaky.Test` known flaky: an earlier gate failed it on a tree
/// that then passed.
pub fn seed_flaky(t: &T) {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    for (i, (to, failed)) in [("red", vec!["Flaky.Test"]), ("green", vec![])]
        .iter()
        .enumerate()
    {
        let data = serde_json::json!({"members": ["APP-9-01"], "failed": failed, "tree": "seed"});
        db.execute(
            "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
             VALUES (?1, 'demo', NULL, 'gate', ?2, ?3)",
            rusqlite::params![now - 3_600_000 + i as i64, to, data.to_string()],
        )
        .unwrap();
    }
}

fn splits(t: &T) -> i64 {
    rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'batch' AND to_state = 'split'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_flake_only_batch_red_is_gated_again_not_split() {
    // One flaky test turned 6 of 36 gates red and split 3 batches
    // (2026-12-20).
    let t = T::tenant("flakebatch");
    seed_flaky(&t);
    std::fs::write(t.ctl(), "redtimes 1 Flaky.Test\n").unwrap();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    for id in [&a, &b] {
        assert_eq!(row(&o, id)["state"], "published", "{}", o.stdout);
    }
    let gates = t.gate_calls();
    assert_eq!(gates.len(), 2, "{gates:?}");
    assert_eq!(splits(&t), 0);
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let retried: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'batch' AND to_state = 'flake-regate'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(retried, 1);
}

#[test]
fn a_second_flake_only_red_of_the_same_batch_splits() {
    let t = T::tenant("flakebatch2");
    seed_flaky(&t);
    std::fs::write(t.ctl(), "redtimes 2 Flaky.Test\n").unwrap();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(splits(&t), 1, "{}", o.stdout);
    // Split as before: the oldest alone (green now), the rest after it.
    assert_eq!(row(&o, &a)["state"], "published", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 3, "batch, its one retry, A alone");
    assert_eq!(t.issue(&b)["issue"]["state"], "in_review", "not charged");
}

#[test]
fn a_known_flaky_test_failing_again_on_one_commit_is_never_charged() {
    // A known-flaky test failed three times on one commit, and the third
    // red was charged and rebuilt (2026-12-21). It is never the change's:
    // a repeat waits longer, and the third raises one item for the owner.
    let t = T::tenant("flakerepeat");
    seed_flaky(&t);
    std::fs::write(t.ctl(), "redtimes 99 Flaky.Test\n").unwrap();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let due = || {
        db.execute(
            "UPDATE kv SET value = json_set(value, '$.until', 0) WHERE key LIKE 'envred:%'",
            [],
        )
        .unwrap();
    };
    for n in 1..=3 {
        let o = t.aiq_cfg(&["tick"]);
        assert_eq!(row(&o, &a)["state"], "waiting", "red {n}: {}", o.stdout);
        assert_eq!(
            t.issue(&a)["issue"]["state"],
            "in_review",
            "red {n} charged"
        );
        due();
    }
    assert_eq!(t.gate_calls().len(), 3);
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(
        needs.contains("only known-flaky tests (Flaky.Test)"),
        "{needs}"
    );
}
