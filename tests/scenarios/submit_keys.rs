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
    let cited = &t.gate_calls()[0];
    assert!(cited.ends_with("cited=DoorTests.Opens"), "{cited}");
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

/// Runs one issue whose build cites `cite`, to its first refusal or its end.
fn cites(t: &T, title: &str, file: &str, cite: &str) -> String {
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "build write {file} Locks\nbuild commit\nbuild check test:{cite}\nverify verdict pass\n"
        ),
    )
    .unwrap();
    let id = t.ready(title, "it holds");
    t.tick_until(&[], |o| {
        t.issue(&id)["issue"]["state"] == "done"
            || o.json["workers"].as_array().into_iter().flatten().any(|w| {
                w["issue"] == id.as_str()
                    && w["reason"]
                        .as_str()
                        .is_some_and(|r| r.contains("is not a name"))
            })
    });
    id
}

fn evidence(t: &T, id: &str) -> String {
    let e = t.issue(id)["criteria"][0]["evidence"].clone();
    e.as_str().unwrap().to_string()
}

/// A listing that breaks used to switch the check off, so a wrong name cost
/// a review and a gate. The names it last printed stand in for it.
#[test]
fn a_broken_listing_still_checks_names_against_the_last_good_one() {
    let t = T::tenant("keptnames");
    let list = t.dir.join("keys.txt");
    std::fs::write(&list, "DoorTests.Opens\nDoorTests.Shuts\n").unwrap();
    t.with_engine(&format!(
        "workers = 1\nneeds_you_max = 100\ntest_keys = \"{}\" --list \"{}\"\n",
        common::testgate().display(),
        list.display()
    ));
    let a = cites(&t, "Door", "a.txt", "DoorTests.Opens");
    assert_eq!(t.issue(&a)["issue"]["state"], "done");
    std::fs::remove_file(&list).unwrap();

    // More namespace than the kept name: stored short, one gate.
    let gates = t.gate_calls().len();
    let b = cites(&t, "Shut", "b.txt", "Shop.Ui.DoorTests.Shuts");
    assert_eq!(evidence(&t, &b), "test:DoorTests.Shuts");
    assert_eq!(t.gate_calls().len(), gates + 1);

    // A test the change itself writes goes on.
    let c = cites(&t, "Lock", "c.txt", "DoorTests.Locks");
    assert_eq!(t.issue(&c)["issue"]["state"], "done");
}

/// A name nothing knows goes back before a review or a gate.
#[test]
fn a_broken_listing_sends_back_a_name_nothing_knows() {
    let t = T::tenant("keptghost");
    let list = t.dir.join("keys.txt");
    std::fs::write(&list, "DoorTests.Opens\n").unwrap();
    t.with_engine(&format!(
        "workers = 1\nneeds_you_max = 100\ntest_keys = \"{}\" --list \"{}\"\n",
        common::testgate().display(),
        list.display()
    ));
    cites(&t, "Door", "a.txt", "DoorTests.Opens");
    std::fs::remove_file(&list).unwrap();
    let gates = t.gate_calls().len();
    let id = cites(&t, "Ghost", "b.txt", "DoorTests.NeverRuns");
    assert_ne!(t.issue(&id)["issue"]["state"], "done");
    assert_eq!(t.gate_calls().len(), gates);
    let reviews = t.ait_ok(&["list", "--parent", &id, "--all"]);
    assert_eq!(reviews["issues"].as_array().map_or(0, Vec::len), 0);
}

/// A row copied exactly as the listing prints it was cut at its comma and
/// refused. It is one key, and only that row proves it.
#[test]
fn a_parameterised_row_is_cited_as_it_is_printed() {
    let t = T::tenant("rows");
    let list = t.dir.join("keys.txt");
    std::fs::write(&list, "CartTests.Act(0,False)\nCartTests.Act(1,True)\n").unwrap();
    t.with_engine(&format!(
        "workers = 1\nneeds_you_max = 100\ntest_keys = \"{}\" --list \"{}\"\n",
        common::testgate().display(),
        list.display()
    ));
    std::fs::write(t.ctl(), "nopass\npasskey CartTests.Act(0,False)\n").unwrap();
    let a = cites(&t, "Row", "a.txt", "CartTests.Act(0,False)");
    assert_eq!(evidence(&t, &a), "test:CartTests.Act(0,False)");
    assert!(t.gate_calls()[0].ends_with("cited=CartTests.Act"));

    std::fs::write(t.ctl(), "nopass\npasskey CartTests.Act(1,True)\n").unwrap();
    let ctl = t.dir.join("engine.ctl");
    let script = std::fs::read_to_string(&ctl).unwrap();
    std::fs::write(&ctl, script.replace("a.txt", "b.txt")).unwrap();
    t.ready("Other row", "it holds");
    let o = t.tick_until(&[], |o| o.stdout.contains("a name this gate passed"));
    assert!(
        o.stdout.contains("test:CartTests.Act(0,False) is not"),
        "{}",
        o.stdout
    );
}
