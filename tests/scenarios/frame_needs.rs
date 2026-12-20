//! A framed issue's children wait for what their parent waits for.

use crate::common::T;

/// A parent that needed an open issue was framed into children that ait
/// offered at once, while that issue was still open (2026-12-20).
#[test]
fn a_framed_childs_needs_are_its_parents() {
    let t = T::tenant("frameneeds");
    t.with_engine("workers = 1\nframe_jobs = on\nneeds_you_max = 100\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "frame plan child: Part one | one is there | it reads one\n",
    )
    .unwrap();
    let dep = t.ait_ok(&["add", "APP", "Open work", "--state", "planned"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let p = t.ait_ok(&[
        "add", "APP", "Big work", "--state", "planned", "--needs", &dep,
    ])["issue"]["id"]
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
    t.tick_until(&[], |_| {
        child().is_some_and(|c| t.issue(&c)["issue"]["state"] == "ready")
    });
    let c = t.issue(&child().unwrap());
    let needs: Vec<&str> = c["links"]["needs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert_eq!(needs, [dep.as_str()], "{c}");
    assert_eq!(c["ready"], false, "{c}");
}
