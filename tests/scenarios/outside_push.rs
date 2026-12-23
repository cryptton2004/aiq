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
    assert_eq!(t.gate_calls().len(), 3, "main was asked");
    assert!(t.aiq_cfg(&["status"]).json["main_red"].is_null());
    // What main failed then is remembered: a branch failing that is not
    // charged, though nothing failed it before.
    std::fs::write(t.ctl(), "exit 1\nfail Other.Works\n").unwrap();
    let (c, _) = t.reviewed("Third", &[("third.txt", "t\n")], &["test:C.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &c)["state"], "waiting", "{}", o.stdout);
    assert_eq!(
        t.aiq_cfg(&["status"]).json["main_red"]["tests"][0],
        "Other.Works"
    );
}

#[test]
fn two_branches_failing_alike_are_not_excused_by_another_red_of_main() {
    // Two issues fail the same test, so main is gated; it fails only a
    // different test, which excuses neither.
    let t = T::tenant("twoalike");
    std::fs::write(
        t.ctl(),
        "redwith mark.txt Door.Works\nredunless mark.txt Window.Opens\n",
    )
    .unwrap();
    let (a, _) = t.reviewed("One", &[("mark.txt", "1\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["cause"], "gate-red", "{}", o.stdout);
    let (b, _) = t.reviewed("Two", &[("mark.txt", "2\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["cause"], "gate-red", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 3, "One, Two, main");
    assert!(t.aiq_cfg(&["status"]).json["main_red"].is_null());
}

#[test]
fn main_is_compared_with_all_the_branch_failed() {
    // Two branches share Door.Works, so main is asked; it fails the other
    // test of the second one, which is main's then.
    let t = T::tenant("allcompared");
    std::fs::write(t.ctl(), "exit 1\nfail Door.Works\n").unwrap();
    let (a, _) = t.reviewed("One", &[("one.txt", "1\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &a)["cause"], "gate-red", "{}", o.stdout);
    std::fs::write(
        t.ctl(),
        "exit 1\nfail Window.Opens\nredwith two.txt Door.Works\n",
    )
    .unwrap();
    let (b, _) = t.reviewed("Two", &[("two.txt", "2\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["state"], "waiting", "{}", o.stdout);
    assert_eq!(
        t.aiq_cfg(&["status"]).json["main_red"]["tests"][0],
        "Window.Opens"
    );
}

/// Ends the wait before main is gated again.
fn wait_is_over(t: &T, key: &str, field: &str) {
    rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db"))
        .unwrap()
        .execute(
            "UPDATE kv SET value = json_set(value, ?1, 0) WHERE key = ?2",
            [field, key],
        )
        .unwrap();
}

#[test]
fn a_repaired_main_recovers_from_machine_trouble_by_itself() {
    let (t, b) = pushed("repairtrouble", "redwith pushed.txt Docs.AreSigned\n");
    t.aiq_cfg(&["tick"]);
    assert!(!t.aiq_cfg(&["status"]).json["main_red"].is_null());
    // Main is repaired, but the machine fails during its first gate.
    // (To a tree of its own: the one before was gated green.)
    t.git(&["rm", "-q", "pushed.txt"]);
    t.write("fixed.txt", "f\n");
    t.git(&["add", "fixed.txt"]);
    t.git(&["commit", "-qm", "take the change back"]);
    std::fs::write(t.ctl(), "machineunless none.txt the database is down\n").unwrap();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["state"], "waiting", "{}", o.stdout);
    let gates = t.gate_calls().len();
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.gate_calls().len(), gates, "it waits first");
    // The machine works again: no new commit is needed.
    std::fs::write(t.ctl(), "").unwrap();
    wait_is_over(&t, "main_trouble", "$.at");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["state"], "published", "{}", o.stdout);
    assert!(t.aiq_cfg(&["status"]).json["main_red"].is_null());
}

#[test]
fn a_branchs_own_failure_is_charged_once_main_is_repaired() {
    let (t, b) = pushed(
        "pushmixed",
        "redwith pushed.txt Docs.AreSigned\nredwith second.txt B.Works\n",
    );
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["state"], "waiting", "{}", o.stdout);
    t.git(&["rm", "-q", "pushed.txt"]);
    t.git(&["commit", "-qm", "take the change back"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &b);
    assert_eq!(r["cause"], "gate-red", "{}", o.stdout);
    let why = r["reason"].as_str().unwrap_or("");
    assert!(why.contains("B.Works") && !why.contains("Docs"), "{why}");
}

#[test]
fn machine_trouble_in_mains_gate_blames_nobody() {
    let (t, b) = pushed(
        "pushmachine",
        "redwith second.txt B.Works\nmachineunless second.txt the database did not start\n",
    );
    for _ in 0..2 {
        let o = t.aiq_cfg(&["tick"]);
        let r = row(&o, &b);
        assert_eq!(r["state"], "waiting", "{}", o.stdout);
        let why = r["reason"].as_str().unwrap_or("");
        assert!(why.contains("the database did not start"), "{why}");
    }
    assert_eq!(t.gate_calls().len(), 3, "main waits before its next gate");
    assert!(t.aiq_cfg(&["status"]).json["main_red"].is_null());
    let bugs = t.ait_ok(&["list", "--type", "bug"])["issues"].to_string();
    assert_eq!(bugs, "[]");
    // It keeps failing: every gate waits, and the owner is told once.
    for _ in 0..2 {
        wait_is_over(&t, "main_trouble", "$.at");
        t.aiq_cfg(&["tick"]);
    }
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(needs.contains("the database did not start"), "{needs}");
    // The machine is fixed: the branch answers for its own red.
    std::fs::write(t.ctl(), "redwith second.txt B.Works\n").unwrap();
    wait_is_over(&t, "env_broken", "$.next");
    let o = t.aiq_cfg(&["tick"]);
    let why = row(&o, &b)["reason"].as_str().unwrap_or("").to_string();
    assert!(why.contains("B.Works failed, but passes on main"), "{why}");
}

#[test]
fn a_green_that_skipped_the_failing_test_does_not_clear_main() {
    // The project has Door.Works, but the gate that passed main left it out.
    let t = T::tenant("skippedtest");
    std::fs::write(t.ctl(), "passkey Door.Works\n").unwrap();
    let (z, _) = t.reviewed("Zero", &[("zero.txt", "z\n")], &["test:Z.Works"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &z)["state"], "published");
    std::fs::write(t.ctl(), "").unwrap();
    let (a, _) = t.reviewed("First", &[("first.txt", "f\n")], &["test:A.Works"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &a)["state"], "published");
    std::fs::write(t.ctl(), "exit 1\nfail Door.Works\n").unwrap();
    let (b, _) = t.reviewed("Second", &[("second.txt", "s\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let why = row(&o, &b)["reason"].as_str().unwrap_or("").to_string();
    assert!(why.contains("main is red (Door.Works)"), "{}", o.stdout);
    assert_eq!(t.issue(&b)["issue"]["state"], "in_review", "not charged");
    let bugs = t.ait_ok(&["list", "--type", "bug"])["issues"].to_string();
    assert!(bugs.contains("Main is red: Door.Works"), "{bugs}");
}

#[test]
fn a_red_mains_repair_landed_without_a_gate_is_gated_once() {
    let (t, _) = pushed("repaironce", "redunless fixed.txt Docs.AreSigned\n");
    t.aiq_cfg(&["tick"]);
    assert!(!t.aiq_cfg(&["status"]).json["main_red"].is_null());
    let (fix, _) = t.reviewed("Repair", &[("fixed.txt", "f\n")], &["test:F.Works"]);
    let o = t.aiq_cfg(&["land-now", &fix]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    t.aiq_cfg(&["tick"]);
    let head = format!("head={}", t.main_sha());
    t.aiq_cfg(&["tick"]);
    let gates = t.gate_calls();
    let of_main = gates.iter().filter(|g| g.starts_with(&head)).count();
    assert_eq!(of_main, 1, "{gates:?}");
}

/// Sets `recheck` to a command that follows `ctl`.
fn with_recheck(t: &T, ctl: &str) {
    let recheck = t.dir.join("recheck.ctl");
    std::fs::write(&recheck, ctl).unwrap();
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "recheck = \"{}\" \"{}\"\n",
        common::testgate().display(),
        recheck.display()
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
}

#[test]
fn a_fresh_green_that_leaves_out_the_red_test_does_not_repair_main() {
    let (t, _) = pushed("stillred", "redwith pushed.txt Docs.AreSigned\n");
    t.aiq_cfg(&["tick"]);
    assert!(!t.aiq_cfg(&["status"]).json["main_red"].is_null());
    with_recheck(&t, "redwith pushed.txt Docs.AreSigned\n");
    let hand = |f: &str| {
        t.write(f, "x\n");
        t.git(&["add", f]);
        t.git(&["commit", "-qm", "another change by hand"]);
    };
    // The gate now skips the test though it is cited: main still fails it.
    hand("more.txt");
    std::fs::write(t.ctl(), "nopass\npasskey Cart.Adds\n").unwrap();
    t.aiq_cfg(&["tick"]);
    let red = t.aiq_cfg(&["status"]).json["main_red"].to_string();
    assert!(red.contains("Docs.AreSigned"), "{red}");
    // It passes there: repaired.
    hand("fixed.txt");
    std::fs::write(t.dir.join("recheck.ctl"), "").unwrap();
    t.aiq_cfg(&["tick"]);
    assert!(t.aiq_cfg(&["status"]).json["main_red"].is_null());
}

#[test]
fn mains_answer_about_one_test_does_not_settle_another() {
    let t = T::tenant("othertest");
    std::fs::write(t.ctl(), "passkey Door.Works\npasskey Win.Works\n").unwrap();
    let (z, _) = t.reviewed("Zero", &[("zero.txt", "z\n")], &["test:Z.Works"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &z)["state"], "published");
    std::fs::write(t.ctl(), "").unwrap();
    let (a, _) = t.reviewed("First", &[("first.txt", "f\n")], &["test:A.Works"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &a)["state"], "published");
    // Main is asked about the door and passes it.
    std::fs::write(t.ctl(), "redwith second.txt Door.Works\n").unwrap();
    let (b, _) = t.reviewed("Second", &[("second.txt", "s\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let why = row(&o, &b)["reason"].as_str().unwrap_or("").to_string();
    assert!(
        why.contains("Door.Works failed, but passes on main"),
        "{why}"
    );
    // The window is another question.
    std::fs::write(t.ctl(), "exit 1\nfail Win.Works\n").unwrap();
    let (c, _) = t.reviewed("Third", &[("third.txt", "t\n")], &["test:C.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let why = row(&o, &c)["reason"].as_str().unwrap_or("").to_string();
    assert!(why.contains("main is red (Win.Works)"), "{}", o.stdout);
}

#[test]
fn a_main_moved_by_hand_answers_for_the_failed_test_alone() {
    // The branch fails its test again when that is rerun; main passes it in
    // the rerun's few seconds, so no whole gate of main is spent.
    let (t, b) = pushed("pushprobe", "redwith second.txt B.Works\n");
    with_recheck(&t, "redwith second.txt B.Works\n");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["cause"], "gate-red", "{}", o.stdout);
    let gates = t.gate_calls();
    assert_eq!(gates.len(), 2, "First, Second: {gates:?}");
    let asked = std::fs::read_to_string(t.dir.join("recheck.ctl.calls")).unwrap();
    let of_main = format!("head={} cited=B.Works", t.main_sha());
    assert!(asked.lines().any(|l| l == of_main), "{asked}");
}
