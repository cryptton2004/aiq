//! A known-flaky test that keeps turning gates red gets one bug, built
//! like any other: its open one is raised, else one is filed.

use crate::common::T;

fn db(t: &T) -> rusqlite::Connection {
    rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap()
}

/// `Door.Works` is known flaky (red, then green on one tree) and has
/// failed two gates on two issues; the next gate fails it once more.
fn two_reds(t: &T) {
    reds(t, &["APP-9-01", "APP-9-02"]);
}

/// One gate each that `Door.Works` failed for these issues, after the pair
/// on the first that shows it is flaky.
fn reds(t: &T, issues: &[&str]) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let mut runs = vec![("green", issues[0], "t0")];
    let trees = ["t0", "t1", "t2", "t3"];
    runs.extend(issues.iter().zip(trees).map(|(i, t)| ("red", *i, t)));
    runs.swap(0, 1);
    for (i, (to, id, tree)) in runs.iter().enumerate() {
        let failed: &[&str] = if *to == "red" { &["Door.Works"] } else { &[] };
        let data = serde_json::json!({"members": [id], "failed": failed, "tree": tree,
            "class": if *to == "red" { "suspect" } else { "" }});
        db(t)
            .execute(
                "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
                 VALUES (?1, 'demo', NULL, 'gate', ?2, ?3)",
                rusqlite::params![now - 3_600_000 + i as i64, to, data.to_string()],
            )
            .unwrap();
    }
    std::fs::write(t.ctl(), "redtimes 1 Door.Works\n").unwrap();
}

fn bugs(t: &T) -> Vec<serde_json::Value> {
    t.ait_ok(&["list", "--type", "bug"])["issues"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn the_third_red_files_one_bug() {
    // One flaky test turned 15 gates red in four days and cost 162 minutes
    // of gates; nothing asked for its fix (2026-12-21).
    let t = T::tenant("flakybug");
    two_reds(&t);
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    t.aiq_cfg(&["tick"]);
    let b = bugs(&t);
    assert_eq!(b.len(), 1, "{b:?}");
    assert_eq!(b[0]["title"], "Flaky test: Door.Works");
    assert_eq!(
        (&b[0]["priority"], &b[0]["state"]),
        (&"P1".into(), &"ready".into())
    );
    assert_eq!(t.issue(&a)["issue"]["state"], "in_review", "not charged");
    // More reds while it is open file nothing more.
    std::fs::write(t.ctl(), "redtimes 2 Door.Works\n").unwrap();
    t.reviewed("C", &[("c1.txt", "c\n")], &["test:C.Works"]);
    t.aiq_cfg(&["tick"]);
    assert_eq!(bugs(&t).len(), 1);
}

#[test]
fn repeats_of_one_change_are_not_separate_reds() {
    let t = T::tenant("flakyrepeat");
    reds(&t, &["APP-9-01", "APP-9-01", "APP-9-01"]);
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.issue(&a)["issue"]["state"], "in_review", "a known flake");
    assert!(bugs(&t).is_empty(), "{:?}", bugs(&t));
}

#[test]
fn an_open_bug_that_names_the_test_is_raised_instead() {
    let t = T::tenant("flakyraise");
    two_reds(&t);
    let mine = t.ait_ok(&[
        "add",
        "BUG",
        "Door.Works sometimes sticks",
        "--type",
        "bug",
        "--priority",
        "P3",
        "--state",
        "planned",
    ])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    t.aiq_cfg(&["tick"]);
    let b = bugs(&t);
    assert_eq!(b.len(), 1, "{b:?}");
    assert_eq!(b[0]["id"], mine.as_str());
    assert_eq!(b[0]["priority"], "P1");
    assert_eq!(b[0]["state"], "planned", "its state stays the owner's");
}

#[test]
fn a_bug_that_only_mentions_the_test_is_left_alone() {
    let t = T::tenant("flakymention");
    two_reds(&t);
    let other = t.ait_ok(&[
        "add",
        "BUG",
        "The window sticks",
        "--type",
        "bug",
        "--priority",
        "P3",
        "--body",
        "Door.Works passes, so it is not the door.",
        "--state",
        "planned",
    ])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    t.aiq_cfg(&["tick"]);
    let b = bugs(&t);
    assert_eq!(b.len(), 2, "{b:?}");
    let mine = b.iter().find(|i| i["id"] == other.as_str()).unwrap();
    assert_eq!(mine["priority"], "P3");
}

#[test]
fn the_flaky_bug_rule_can_be_turned_off() {
    let t = T::tenant("flakybugoff");
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}flaky_bug_reds = 0\n")).unwrap();
    two_reds(&t);
    t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    t.aiq_cfg(&["tick"]);
    assert!(bugs(&t).is_empty(), "{:?}", bugs(&t));
}
