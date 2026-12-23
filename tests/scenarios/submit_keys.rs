//! A cited test no gate passed and the change does not add goes back at
//! submit, before a review or a gate is spent on it.

use crate::common::{self, T};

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

/// Builds one issue that cites `Shop.Ui.DoorTests.Opens` in a project whose
/// `test_keys` prints `listed`, and returns the evidence it landed with.
fn landed_with(name: &str, listed: &str, gate: &str) -> String {
    let t = T::tenant(name);
    std::fs::write(t.dir.join("keys.txt"), format!("{listed}\n")).unwrap();
    std::fs::write(t.ctl(), gate).unwrap();
    t.with_engine(&format!(
        "workers = 1\ntest_keys = \"{}\" --list \"{}\"\n",
        common::testgate().display(),
        t.dir.join("keys.txt").display()
    ));
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write a.txt x\nbuild commit\n\
         build check test:Shop.Ui.DoorTests.Opens\nverify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Door", "it opens");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let builds = t
        .engine_calls()
        .iter()
        .filter(|c| c.contains("session=aiq-build"))
        .count();
    assert_eq!(builds, 1, "never sent back");
    assert_eq!(t.gate_calls().len(), 1);
    assert_eq!(t.events(&a, "evidence", "repointed").len(), 1);
    t.issue(&a)["criteria"][0]["evidence"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn a_namespace_in_front_of_a_listed_test_is_cut_at_submit() {
    let kept = landed_with("nssubmit", "DoorTests.Opens", "");
    assert_eq!(kept, "test:DoorTests.Opens");
}

#[test]
fn a_namespace_in_front_of_a_passed_test_does_not_throw_a_green_gate_away() {
    // The listing writes the name longer than the gate does.
    let gate = "nopass\npasskey DoorTests.Opens\n";
    let kept = landed_with("nsgate", "Shop.Ui.DoorTests.Opens", gate);
    assert_eq!(kept, "test:DoorTests.Opens");
}
