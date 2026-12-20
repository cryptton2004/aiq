//! A blocked issue that names the issue it waits for wakes once that
//! issue's work is on main, by git.

use crate::common::T;

/// An issue stayed blocked for days with `wake: <other> done` after the
/// other issue was done: nothing checked the wake again (2026-12-10). And
/// an answer said an issue had landed when its sha was only a task head
/// (2026-12-09): done in ait is not on main.
#[test]
fn a_blocked_issue_wakes_once_what_it_names_is_on_main() {
    let t = T::tenant("wakes");
    t.with_engine("workers = 1\n");
    std::fs::write(t.dir.join("engine.ctl"), "").unwrap();
    let a = t.ait_ok(&["add", "APP", "Dependency"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let b = t.ait_ok(&["add", "APP", "Waits for it"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.ait_ok(&[
        "state",
        &b,
        "blocked",
        "--reason",
        &format!("needs the dependency first wake: {a} done"),
    ]);
    // Done in ait, but its branch is not on main: not landed.
    t.branch_commit(&format!("task/{a}"), &[("dep.txt", "dep\n")]);
    t.ait_ok(&["done", &a, "--summary", "done by hand", "--force"]);
    t.aiq(&["tick"]);
    t.aiq(&["tick"]);
    assert_eq!(t.issue(&b)["issue"]["state"], "blocked", "{}", t.issue(&b));
    // Merged onto main: the next pass wakes it, saying so from git.
    t.git(&[
        "merge",
        "--no-ff",
        "-q",
        "-m",
        &format!("Merge the dependency\n\nIssue-ID: {a}"),
        &format!("task/{a}"),
    ]);
    t.tick_until(&[], |_| t.issue(&b)["issue"]["state"] == "ready");
    let notes = t.issue(&b)["notes"].to_string();
    assert!(
        notes.contains(&format!("woken: {a} is done and landed on main: yes")),
        "{notes}"
    );
    assert_eq!(t.events(&b, "wake", "woken").len(), 1);
}

/// A wake on an issue that was dropped waits for the owner instead.
#[test]
fn a_wake_on_a_dropped_issue_goes_to_the_owner() {
    let t = T::tenant("wakedrop");
    t.with_engine("workers = 1\n");
    std::fs::write(t.dir.join("engine.ctl"), "").unwrap();
    let a = t.ait_ok(&["add", "APP", "Gone"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let b = t.ait_ok(&["add", "APP", "Waits"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.ait_ok(&[
        "state",
        &b,
        "blocked",
        "--reason",
        &format!("wake: {a} done"),
    ]);
    t.ait_ok(&["state", &a, "dropped", "--reason", "not needed"]);
    t.tick_until(&[], |_| {
        t.issue(&b)["issue"]["reason"]
            .as_str()
            .is_some_and(|r| r.ends_with("wake: owner"))
    });
}
