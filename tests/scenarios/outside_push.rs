//! Main that moved outside aiq was never gated: before a branch is charged
//! for a red there, main is gated once and answers for its own red.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

/// A project that landed one issue; then someone pushes `pushed.txt` to
/// main by hand, the gate follows `ctl`, and a second issue is reviewed.
fn pushed(name: &str, ctl: &str) -> (T, String) {
    let t = T::tenant(name);
    let (a, _) = t.reviewed("First", &[("first.txt", "f\n")], &["test:A.Works"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &a)["state"], "published");
    t.write("pushed.txt", "p\n");
    t.git(&["add", "pushed.txt"]);
    t.git(&["commit", "-qm", "a change by hand"]);
    std::fs::write(t.ctl(), ctl).unwrap();
    let (b, _) = t.reviewed("Second", &[("second.txt", "s\n")], &["test:B.Works"]);
    (t, b)
}

#[test]
fn the_first_red_after_a_push_that_broke_main_is_not_charged() {
    // Each time main went red, the first branch gated after it was charged,
    // because main was asked only once a second issue failed the same way
    // (2026-12-21).
    let (t, b) = pushed("pushbroke", "redwith pushed.txt Docs.AreSigned\n");
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &b);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    let why = r["reason"].as_str().unwrap_or("");
    assert!(why.contains("main is red (Docs.AreSigned)"), "{why}");
    assert_eq!(t.issue(&b)["issue"]["state"], "in_review", "not charged");
    let bugs = t.ait_ok(&["list", "--type", "bug"])["issues"].to_string();
    assert!(bugs.contains("Main is red: Docs.AreSigned"), "{bugs}");
    let gates = t.gate_calls();
    assert_eq!(gates.len(), 3, "First, Second, main: {gates:?}");
    assert!(gates[2].starts_with(&format!("head={}", t.main_sha())));
}

#[test]
fn a_main_that_passes_leaves_the_red_with_its_branch() {
    let (t, b) = pushed("pushfine", "redwith second.txt B.Works\n");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["cause"], "gate-red", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 3, "main was asked once");
    // Main is proven now: the next red there costs no second look.
    std::fs::write(t.ctl(), "redwith second.txt C.Works\n").unwrap();
    let (c, _) = t.reviewed("Third", &[("second.txt", "t\n")], &["test:C.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &c)["cause"], "gate-red", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 4);
}

#[test]
fn a_main_red_another_way_does_not_excuse_the_branch() {
    // Main fails a test the branch passes (a flake, say): no main-red
    // alarm, and the branch answers for its own red.
    let (t, b) = pushed(
        "pushother",
        "redwith second.txt B.Works\nredunless second.txt Other.Works\n",
    );
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["cause"], "gate-red", "{}", o.stdout);
    assert!(t.aiq_cfg(&["status"]).json["main_red"].is_null());
}
