//! A rework whose fix is a note, or a new commit, is progress.

use crate::common::T;

/// A measure-only issue (its outcome forbids code changes) was refused by
/// review, its builder corrected its notes, and aiq stopped the rework
/// twice as "no progress" because no named file changed (2026-12-09).
#[test]
fn a_rework_that_fixes_its_notes_is_reviewed_again() {
    let t = T::tenant("reworknotes");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    let a = t.ready("Measure A", "A is measured");
    // Its first review child, then the one after the rework.
    let (first, second) = (a.replace("-00", "-01"), a.replace("-00", "-02"));
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "on 1 build write built.txt yes\non 1 build commit\nbuild check test:Built.Works\n\
             on 2 build note the measurement is corrected in this note: 12 ms\n\
             for {first} verify verdict fail tests built.txt:1 the measurement is wrong\n\
             for {second} verify verdict pass\n"
        ),
    )
    .unwrap();
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let notes = t.issue(&a)["notes"].to_string();
    assert!(notes.contains("finish refused [review]"), "{notes}");
    assert!(!notes.contains("no progress"), "{notes}");
}
