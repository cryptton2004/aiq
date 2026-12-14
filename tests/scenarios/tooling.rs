//! Tooling work waits for the owner's go before a worker is spent on it:
//! in two weeks 28 of 268 built issues changed protected paths and waited
//! 238 hours for an allow, most of it work the factory had filed for
//! itself (2026-12-01..14).

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> Option<&'a serde_json::Value> {
    o.json["workers"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
}

fn reason(o: &common::Out, id: &str) -> String {
    row(o, id)
        .filter(|r| r["state"] == "skipped")
        .and_then(|r| r["reason"].as_str())
        .unwrap_or("")
        .to_string()
}

/// A ready issue labelled `tooling`.
fn labelled(t: &T, title: &str) -> String {
    let id = t.ait_ok(&[
        "add",
        "APP",
        title,
        "--criteria",
        "x",
        "--labels",
        "tooling",
    ])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.ait_ok(&["state", &id, "ready"]);
    id
}

#[test]
fn tooling_work_waits_for_the_go_while_other_work_goes_past_it() {
    let t = T::tenant("toolwait");
    // needs_you_max is 1: the 21 tooling items on Waits on me must not
    // count toward that hold, or nothing would start.
    t.with_engine("workers = 3\nneeds_you_max = 1\n");
    std::fs::write(t.dir.join("engine.ctl"), "build sleep 3\n").unwrap();
    // More waiting tooling issues than one ait page held (20): the ready
    // work behind them still starts.
    let tools: Vec<String> = (0..21)
        .map(|n| labelled(&t, &format!("Tool {n}")))
        .collect();
    let plain = t.ready("Plain work", "it works");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &plain).unwrap()["state"], "started", "{}", o.stdout);
    let why = reason(&o, &tools[0]);
    assert!(
        why.starts_with("tooling work waits for the owner's go (labelled tooling)"),
        "{}",
        o.stdout
    );
    assert!(
        why.ends_with(&format!("NEXT: aiq approve {}", tools[0])),
        "{why}"
    );
    // Waiting costs nothing: no claim, no job, no task branch.
    for id in [&tools[0], &tools[20]] {
        assert!(t.issue(id)["claim"].is_null(), "{id}");
        assert!(
            t.git(&["branch", "--list", &format!("task/{id}")])
                .is_empty()
        );
        assert!(!t.engine_calls().iter().any(|c| c.contains(id.as_str())));
    }
    assert_eq!(t.events(&tools[0], "tooling", "waiting").len(), 1);

    // `aiq start` by hand refuses it too, and names the go.
    let s = t.aiq_cfg(&["start", &tools[1], "--as", "someone"]);
    assert_eq!(s.json["error"]["code"], "REFUSED", "{}", s.stdout);
    assert_eq!(s.json["error"]["next"], format!("aiq approve {}", tools[1]));

    // The go is one owner action: a second approve records nothing more.
    let a = t.aiq_cfg(&["approve", &tools[0]]);
    assert_eq!(a.json["approved"], true, "{}", a.stdout);
    assert_eq!(a.json["already"], false);
    assert_eq!(a.json["matched"], "labelled tooling");
    let again = t.aiq_cfg(&["approve", &tools[0]]);
    assert_eq!(again.json["already"], true, "{}", again.stdout);
    assert_eq!(t.events(&tools[0], "owner", "approved").len(), 1);
    // Refused inside a worker.
    let w = t.aiq_env(&["approve", &tools[2]], &[("AIQ_JOB_TOKEN", "x")]);
    assert_eq!(w.json["error"]["code"], "REFUSED", "{}", w.stdout);

    // A delegation is the owner's go as well: it is queued, not refused.
    let d = t.aiq_cfg(&["delegate", &tools[3]]);
    assert_eq!(d.json["delegated"][0]["state"], "queued", "{}", d.stdout);
    // Both start on the next tick, in the two free slots.
    let o = t.aiq_cfg(&["tick"]);
    // The delegated one is launched by the delegation itself.
    assert_eq!(
        row(&o, &tools[3]).unwrap()["state"],
        "building",
        "{}",
        o.stdout
    );
    assert_eq!(
        row(&o, &tools[0]).unwrap()["state"],
        "started",
        "{}",
        o.stdout
    );
}

#[test]
fn agent_filed_work_naming_a_protected_file_is_built_after_one_go() {
    let t = T::tenant("toolagent");
    t.with_engine("workers = 1\nprotected_paths = limits.cfg\n");
    std::fs::write(t.dir.join("engine.ctl"), "build sleep 3\n").unwrap();
    // Filed and made ready by an agent, and the protected file named only
    // in a criterion: the agent guard and the tooling rule both hold it.
    let id = t.ait_as(
        "aiq-build-APP-9-99",
        &[
            "add",
            "APP",
            "Raise the queue limit",
            "--criteria",
            "limits.cfg holds 5",
            "--state",
            "ready",
        ],
    )["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Nothing else is queued, so the tick reports the hold in its refusal.
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.json["error"]["code"], "NOTHING_TO_DO", "{}", o.stdout);
    assert!(o.stdout.contains(&format!("skipped {id}")), "{}", o.stdout);
    let a = t.aiq_cfg(&["approve", &id]);
    assert_eq!(a.json["matched"], "names the protected path limits.cfg");
    // One go releases it past both: the next tick builds it.
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id).unwrap()["state"], "started", "{}", o.stdout);
}

#[test]
fn a_plan_of_only_aiq_needs_files_nothing_and_is_not_planned_again() {
    let t = T::tenant("toolplan");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "frame plan aiq: Recheck failed tests | three reds this week\n",
    )
    .unwrap();
    let p = t.ait_ok(&["add", "APP", "Faster checks", "--state", "planned"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.tick_until(&[], |_| {
        t.issue(&p)["notes"]
            .to_string()
            .contains("framed into no issue")
    });
    let issue = t.issue(&p);
    assert_ne!(issue["issue"]["state"], "blocked", "{issue}");
    let kids = t.ait_ok(&["list", "--parent", &p, "--all"]);
    assert!(kids["issues"].as_array().unwrap().is_empty(), "{kids}");
    // The need is a point for the owner, recorded once, never an issue.
    let plan = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{p}.1"))).unwrap();
    assert!(plan.contains("aiq: <title> | <why>"), "{plan}");
    t.aiq_cfg(&["tick"]);
    t.aiq_cfg(&["tick"]);
    let calls = t
        .engine_calls()
        .iter()
        .filter(|c| c.contains(&format!("issue={p} ")))
        .count();
    assert_eq!(calls, 1, "planned again: {:?}", t.engine_calls());
    assert_eq!(t.events(&p, "aiq", "point").len(), 1);
}
