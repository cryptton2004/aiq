//! A refine job's word that the merge does not build counts only with a
//! file and its error; anything less goes to the gate, which builds it.

use crate::common::T;

/// An issue whose change conflicts with main on `shared.txt`; the refine
/// job resolves it and ends with `said`.
fn conflicted(name: &str, said: &str) -> (T, String) {
    let t = T::tenant(name);
    t.with_engine("workers = 1\nneeds_you_max = 100\nframe_when_idle = off\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "build sleep 20\nrefine write shared.txt from main and from A\nrefine say {said}\n"
        ),
    )
    .unwrap();
    let (a, _) = t.reviewed("A", &[("shared.txt", "from A\n")], &["test:A.Works"]);
    t.write("shared.txt", "from main\n");
    t.git(&["add", "shared.txt"]);
    t.git(&["commit", "-qm", "main changes shared.txt"]);
    (t, a)
}

#[test]
fn a_merge_no_one_saw_break_is_gated_and_lands() {
    // 6 of 10 broken-merge refusals were of merges the job had said it saw
    // no break in (2026-12-22): this line, and "BROKEN: none".
    let (t, a) = conflicted(
        "unproven",
        "I found nothing that shows the merge fails to build, so there is no BROKEN: line.",
    );
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let notes = t.issue(&a)["notes"].to_string();
    assert!(!notes.contains("finish refused"), "{notes}");
    assert_eq!(t.read("shared.txt"), "from main and from A\n");
}

#[test]
fn a_broken_line_without_a_file_is_kept_but_never_refuses() {
    let (t, a) = conflicted("brokennone", "BROKEN: not determined (build not run)");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let resolved = t.events(&a, "refine", "resolved");
    assert_eq!(
        resolved[0]["unproven"], "not determined (build not run)",
        "{resolved:?}"
    );
}

#[test]
fn a_named_file_and_error_goes_back_without_a_gate() {
    let (t, a) = conflicted(
        "brokenfile",
        "BROKEN: shared.txt(1,1): error X1: no such name",
    );
    t.tick_until(&[], |_| !t.events(&a, "refine", "broken").is_empty());
    let notes = t.issue(&a)["notes"].to_string();
    assert!(notes.contains("finish refused [broken-merge]"), "{notes}");
    assert!(notes.contains("error X1: no such name"), "{notes}");
    assert!(t.gate_calls().is_empty(), "{:?}", t.gate_calls());
}
