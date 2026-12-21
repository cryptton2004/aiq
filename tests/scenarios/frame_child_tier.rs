//! A planner picks each child's build tier and risk label.

use crate::common::T;

/// In one project's week, 116 of 134 done issues had no agent tier, so
/// all built on the default tier, though planners named one in prose
/// (2026-12-21). A child line's `tier:` and `risk:` fields are now filed
/// as the child's ait agent and label, and a name aiq cannot file is
/// ignored without losing the plan.
#[test]
fn a_child_builds_on_the_tier_its_planner_named() {
    let t = T::tenant("childtier");
    t.with_engine("workers = 1\nframe_jobs = on\nneeds_you_max = 100\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "frame plan child: Part one | one is there | it reads one; it reads it fast \
         | risk: high | review: deep | tier: light\n\
         frame plan child: Part two | two is there | it reads two | tier: huge | risk: spicy\n\
         build write a.txt alpha\nbuild commit\n",
    )
    .unwrap();
    let p = t.ait_ok(&["add", "APP", "Big work", "--state", "planned"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let kids = || -> Vec<String> {
        t.ait_ok(&["list", "--parent", &p])["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i["id"].as_str().map(str::to_string))
            .collect()
    };
    t.tick_until(&[], |_| kids().len() == 2);
    let (a, b) = (kids()[0].clone(), kids()[1].clone());
    let one = t.issue(&a);
    assert_eq!(one["issue"]["title"], "Part one", "{one}");
    assert_eq!(one["issue"]["agent"], "light", "{one}");
    assert_eq!(one["issue"]["reviewer"], "deep", "{one}");
    assert_eq!(
        one["issue"]["labels"],
        serde_json::json!(["risk-high"]),
        "{one}"
    );
    // Names that are no tier or risk leave the defaults; the plan is filed.
    let two = t.issue(&b);
    assert_ne!(two["issue"]["agent"], "light", "{two}");
    assert_eq!(two["issue"]["labels"], serde_json::json!([]), "{two}");
    // The child's build runs on the light tier's model.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let model = || -> Option<String> {
        let d: String = db
            .query_row(
                "SELECT data FROM jobs WHERE kind = 'build' AND issue = ?1 ORDER BY id LIMIT 1",
                [&a],
                |r| r.get(0),
            )
            .ok()?;
        let d: serde_json::Value = serde_json::from_str(&d).ok()?;
        d["model"].as_str().map(str::to_string)
    };
    t.tick_until(&[], |_| model().is_some());
    assert_eq!(model().as_deref(), Some("haiku"));
    // The planner's brief offered the fields.
    let brief =
        std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{p}.1"))).unwrap_or_default();
    assert!(brief.contains("| tier: light|standard|deep"), "{brief}");
}
