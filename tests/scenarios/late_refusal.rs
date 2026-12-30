//! The refusal reaches the next builder's brief, however old the last
//! build is and whoever did it, with every failed test.

use crate::common::T;

fn brief(t: &T, id: &str, attempt: u32) -> String {
    let p = t.dir.join(format!("engine.ctl.brief.{id}.{attempt}"));
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[test]
fn a_refusal_past_the_resume_window_is_still_in_the_brief() {
    // Four reworks that started over 24 hours after their last build got a
    // first build's brief, with no word of the refusal (2026-12-12).
    let t = T::tenant("laterefusal");
    t.with_engine("workers = 1\nneeds_you_max = 100\nresume_hours = 0\n");
    let a = t.ready("Late", "it is refused once");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write late.txt l\nbuild commit\nbuild check test:L.Works\n\
         verify verdict fail tests late.txt:1 nothing runs it\n",
    )
    .unwrap();
    t.tick_until(&[], |_| {
        t.dir.join(format!("engine.ctl.brief.{a}.2")).exists()
    });
    let b = brief(&t, &a, 2);
    // Told as the reason for this run, not only among the issue's notes.
    assert!(
        b.contains("your work was sent back: finish refused [review]"),
        "{b}"
    );
    assert!(b.contains("nothing runs it"), "{b}");
    assert!(b.contains("This is a new session"), "{b}");
    assert!(
        !t.engine_calls()
            .iter()
            .any(|c| c.contains("attempt=2 ") && c.contains("--resume")),
        "{:?}",
        t.engine_calls()
    );
}

/// The brief after a red gate that failed seven tests, on work built by
/// hand (aiq has no build of its own to resume); `between` runs before the
/// rework starts.
fn after_seven(name: &str, between: impl Fn(&T)) -> String {
    let t = T::tenant(name);
    t.with_engine("workers = 0\nneeds_you_max = 100\n");
    let fails: String = (1..=7).map(|n| format!("fail Cart.T{n}\n")).collect();
    std::fs::write(t.ctl(), format!("exit 1\n{fails}")).unwrap();
    std::fs::write(t.dir.join("engine.ctl"), "build sleep 1\n").unwrap();
    let (a, _) = t.reviewed("Cart", &[("cart.txt", "c\n")], &["test:Cart.Adds"]);
    t.aiq_cfg(&["tick"]);
    let reason = t.issue(&a)["issue"]["reason"].to_string();
    assert!(reason.contains("and 2 more"), "{reason}");
    between(&t);
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), cfg.replace("workers = 0", "workers = 1")).unwrap();
    t.tick_until(&[], |_| {
        t.dir.join(format!("engine.ctl.brief.{a}.2")).exists()
    });
    let b = brief(&t, &a, 2);
    assert!(b.contains("finish refused [gate-red]"), "{b}");
    b
}

#[test]
fn every_failed_test_of_a_red_gate_is_in_the_brief() {
    // The refusal names five; a builder that saw five of seven fixed five.
    let b = after_seven("alltests", |_| {});
    for n in 1..=7 {
        assert!(b.contains(&format!("- Cart.T{n}\n")), "Cart.T{n}: {b}");
    }
}

#[test]
fn an_older_refusals_tests_are_not_listed_for_this_one() {
    // aiq stopped before it recorded this refusal, and an older one has the
    // same text: its other tests may differ.
    let b = after_seven("oldertests", |t| {
        let n = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db"))
            .unwrap()
            .execute(
                "UPDATE events SET at_ms = at_ms - 60000 WHERE to_state = 'refused'",
                [],
            )
            .unwrap();
        assert_eq!(n, 1);
    });
    assert!(!b.contains("The tests that failed"), "{b}");
}
