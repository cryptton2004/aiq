//! `aiq approve <ID>` is enough on its own to get an issue built or
//! planned (2026-12-14): a project whose approvals file did not cover its
//! tooling issues saw them never listed, and an approve that changed
//! nothing, because ait never offered them.

use crate::common::{self, T};
use serde_json::Value;

fn row<'a>(o: &'a common::Out, id: &str) -> Option<&'a Value> {
    o.json["workers"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
}

fn started(o: &common::Out, id: &str) -> bool {
    row(o, id).is_some_and(|r| r["state"] == "started")
}

/// A tenant whose ait reads `approvals.json` (one build entry per id in
/// `covered`), with the scripted engine.
fn with_approvals(t: &T, covered: &[&str]) {
    let entries: Vec<String> = covered
        .iter()
        .map(|id| format!("{{\"match\": \"{id}\", \"scope\": \"build\"}}"))
        .collect();
    let file = t.dir.join("approvals.json");
    std::fs::write(
        &file,
        format!("{{\"approvals\": [{}]}}", entries.join(", ")),
    )
    .unwrap();
    let ait_cfg = t.dir.join("ait.cfg");
    std::fs::write(&ait_cfg, format!("approvals = {}\n", file.display())).unwrap();
    let cfg = std::fs::read_to_string(t.cfg()).unwrap().replacen(
        &format!("ait = \"{}\"", common::ait_exe()),
        &format!(
            "ait = \"{}\" --config \"{}\"",
            common::ait_exe(),
            ait_cfg.display()
        ),
        1,
    );
    std::fs::write(t.cfg(), cfg).unwrap();
}

fn add(t: &T, args: &[&str]) -> String {
    t.ait_ok(args)["issue"]["id"].as_str().unwrap().to_string()
}

fn approve(t: &T, id: &str) -> common::Out {
    let a = t.aiq_cfg(&["approve", id]);
    assert_eq!(a.json["approved"], true, "{}", a.stdout);
    a
}

#[test]
fn an_uncovered_issue_is_held_until_approved_and_only_tooling_is_listed() {
    let t = T::tenant("approvestart");
    t.with_engine("workers = 4\nneeds_you_max = 100\n");
    std::fs::write(t.dir.join("engine.ctl"), "build sleep 3\n").unwrap();
    let covered = t.ready("Covered work", "it works");
    let tool = add(
        &t,
        &[
            "add",
            "APP",
            "Speed up the checks",
            "--criteria",
            "x",
            "--labels",
            "tooling",
        ],
    );
    let plain = add(
        &t,
        &["add", "APP", "Plain uncovered work", "--criteria", "x"],
    );
    for id in [&tool, &plain] {
        t.ait_ok(&["state", id, "ready"]);
    }
    with_approvals(&t, &[&covered]);

    // A covered issue starts as before; the uncovered ones do not.
    let o = t.aiq_cfg(&["tick"]);
    assert!(started(&o, &covered), "{}", o.stdout);
    assert!(!started(&o, &tool) && !started(&o, &plain), "{}", o.stdout);
    for id in [&tool, &plain] {
        assert!(t.issue(id)["claim"].is_null(), "{id}");
    }
    // Only the tooling one is listed for the owner.
    assert_eq!(t.events(&tool, "tooling", "waiting").len(), 1);
    assert!(t.events(&plain, "tooling", "waiting").is_empty());
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", "demo"]).code, 0);
    let s = t.serve();
    let w = s.json("/api/demo/waits");
    let listed: Vec<&str> = w["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["kind"] == "Tooling to approve")
        .filter_map(|i| i["id"].as_str())
        .collect();
    assert_eq!(listed, [tool.as_str()], "{w}");
    drop(s);

    // One approve each, and each says it will be built.
    for id in [&tool, &plain] {
        let a = approve(&t, id);
        assert_eq!(a.json["then"], "build", "{}", a.stdout);
        assert!(
            a.json["text"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{id} will be built")),
            "{}",
            a.stdout
        );
    }
    let o = t.aiq_cfg(&["tick"]);
    assert!(started(&o, &tool), "{}", o.stdout);
    assert!(started(&o, &plain), "{}", o.stdout);
}

#[test]
fn an_approved_issue_still_waits_for_its_needs_and_a_parents_go_starts_its_child() {
    let t = T::tenant("approveneeds");
    t.with_engine("workers = 3\nneeds_you_max = 100\nframe_when_idle = off\n");
    std::fs::write(t.dir.join("engine.ctl"), "build sleep 3\n").unwrap();
    let first = add(&t, &["add", "APP", "Groundwork", "--state", "planned"]);
    let needy = add(
        &t,
        &[
            "add",
            "APP",
            "Built on the groundwork",
            "--criteria",
            "x",
            "--needs",
            &first,
        ],
    );
    t.ait_ok(&["state", &needy, "ready"]);
    let feature = add(
        &t,
        &[
            "add",
            "APP",
            "A feature",
            "--type",
            "feature",
            "--state",
            "planned",
        ],
    );
    let child = add(
        &t,
        &[
            "add",
            "APP",
            "Its first step",
            "--criteria",
            "x",
            "--parent",
            &feature,
        ],
    );
    t.ait_ok(&["state", &child, "ready"]);
    with_approvals(&t, &[]);

    let a = approve(&t, &needy);
    assert_eq!(a.json["then"], "waits", "{}", a.stdout);
    let waits = a.json["waits_for"].to_string();
    assert!(waits.contains(&first), "{}", a.stdout);
    // The parent's go: its child is built; the parent, framed by its child
    // already, has nothing of its own to start.
    let f = approve(&t, &feature);
    assert_eq!(f.json["then"], "none", "{}", f.stdout);
    let o = t.aiq_cfg(&["tick"]);
    assert!(started(&o, &child), "{}", o.stdout);
    assert!(!started(&o, &needy), "{}", o.stdout);
    assert!(t.issue(&needy)["claim"].is_null());
}

#[test]
fn an_approved_uncovered_plan_is_planned_on_a_free_worker() {
    let t = T::tenant("approveplan");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "frame plan child: First step | it works | a test shows it\n",
    )
    .unwrap();
    let p = add(&t, &["add", "APP", "Faster search", "--state", "planned"]);
    with_approvals(&t, &[]);
    // Not offered for planning before the go.
    t.aiq_cfg(&["tick"]);
    assert!(t.engine_calls().is_empty(), "{:?}", t.engine_calls());
    let a = approve(&t, &p);
    assert_eq!(a.json["then"], "plan", "{}", a.stdout);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &p).unwrap_or_else(|| panic!("{}", o.stdout));
    assert_eq!(r["kind"], "frame", "{}", o.stdout);
}
