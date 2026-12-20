//! A cited test no gate passed and the change does not add goes back at
//! submit, before a review or a gate is spent on it.

use crate::common::T;

/// An evidence key the gate never ran was refused only after a build, a
/// review and a gate (2026-12-13).
#[test]
fn a_key_no_gate_passed_and_the_change_does_not_add_goes_back_at_submit() {
    let t = T::tenant("submitkeys");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    let a = t.ready("Add a", "a is there");
    let b = t.ready("Add b", "b is there");
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "for {a} build write a.txt yes\nfor {b} build write b.txt yes\nbuild commit\n\
             for {a} build check test:Read.Works\nfor {b} build check test:Ghost.NeverRuns\n\
             verify verdict pass\n"
        ),
    )
    .unwrap();
    // The first lands, so a green gate's passed list is stored.
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let o = t.tick_until(&[], |o| {
        o.json["workers"].as_array().into_iter().flatten().any(|w| {
            w["issue"] == b.as_str()
                && w["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("no gate of this project passed"))
        })
    });
    assert!(o.stdout.contains("Ghost.NeverRuns"), "{}", o.stdout);
    // No review was opened for it.
    let reviews = t.ait_ok(&["list", "--parent", &b, "--all"]);
    assert_eq!(
        reviews["issues"].as_array().map_or(0, Vec::len),
        0,
        "{reviews}"
    );
}
