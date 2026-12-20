//! A review refusal whose findings are all comments gets one more round.

use crate::common::T;

/// Four review refusals woke the owner for one sentence in a comment or a
/// few comment edits after the last allowed round (2026-12-15).
#[test]
fn comment_only_findings_get_one_more_round_then_wait_on_the_owner() {
    let t = T::tenant("commentround");
    t.with_engine("workers = 1\nneeds_you_max = 100\nreview_rounds = 1\n");
    let a = t.ready("Add a", "a is there");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write a.rs // adds a\non 2 build write a.rs // adds a, says why\n\
         build commit\nbuild check test:Read.Works\n\
         verify verdict fail tests a.rs:1 say what it returns\n",
    )
    .unwrap();
    // Past review_rounds = 1, the comment-only refusal goes back to its
    // builder instead of the owner.
    t.tick_until(&[], |_| {
        t.issue(&a)["notes"]
            .to_string()
            .contains("the findings are all comments or docs: one more automatic round")
    });
    assert_ne!(t.issue(&a)["issue"]["state"], "blocked", "{}", t.issue(&a));
    // The second such refusal waits on the owner, without that promise.
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "blocked");
    let reason = t.issue(&a)["issue"]["reason"].as_str().unwrap().to_string();
    assert!(reason.starts_with("finish refused [review]"), "{reason}");
    assert!(!reason.contains("one more automatic round"), "{reason}");
    assert!(reason.ends_with("wake: owner"), "{reason}");
}
