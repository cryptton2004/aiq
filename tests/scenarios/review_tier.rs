//! A planner picks the review tier of each child it files.

use crate::common::T;

/// 2026-12-13..15: one project's comment-rule sweeps (no ticket ids or
/// labels left in a folder's comments) were each reviewed on the deep tier
/// at 2-5M tokens, though a reviewer only had to confirm mechanical edits.
/// The planner now marks such a child `review: light`; aiq files it as the
/// child's reviewer, and its review runs on the light tier's model.
#[test]
fn a_child_the_planner_marks_light_is_reviewed_on_the_light_tier() {
    let t = T::tenant("reviewtier");
    t.with_engine("workers = 1\nframe_jobs = on\nneeds_you_max = 100\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "frame plan child: Tidy comments | comments are tidy | no label left | review: light\n\
         build write a.txt alpha\nbuild commit\nbuild check test:Read.Works\n\
         verify verdict pass\n",
    )
    .unwrap();
    let p = t.ait_ok(&["add", "APP", "Tidy the code", "--state", "planned"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let child = || {
        t.ait_ok(&["list", "--parent", &p])["issues"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|i| i["id"].as_str())
            .map(str::to_string)
    };
    t.tick_until(&[], |_| child().is_some());
    let c = child().unwrap();
    assert_eq!(t.issue(&c)["issue"]["reviewer"], "light", "{}", t.issue(&c));
    t.tick_until(&[], |_| t.issue(&c)["issue"]["state"] == "done");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let d: String = db
        .query_row(
            "SELECT data FROM jobs WHERE kind = 'verify' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let d: serde_json::Value = serde_json::from_str(&d).unwrap();
    assert_eq!(
        (&d["tier"], &d["model"]),
        (&"light".into(), &"haiku".into()),
        "{d}"
    );
    // The planner's brief offered the choice.
    let brief =
        std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{p}.1"))).unwrap_or_default();
    assert!(brief.contains("review: light"), "{brief}");
}
