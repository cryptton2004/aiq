//! A build starts only when it can go on: a parent waits for its
//! children, and a builder that gives the issue back twice in a row with
//! no question, wait or commit is not started a third time.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> Option<&'a serde_json::Value> {
    o.json["workers"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
}

#[test]
fn a_parent_is_not_built_before_its_children() {
    let t = T::tenant("parentwait");
    t.with_engine("workers = 1\nframe_when_idle = off\n");
    let p = t.ready("Parent", "it all works");
    let c = t.ait_ok(&["add", "APP", "Child", "--parent", &p, "--criteria", "c"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &p).unwrap_or_else(|| panic!("{}", o.stdout));
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    let why = r["reason"].as_str().unwrap_or_default();
    assert!(
        why.contains(&format!("children to be done first: {c}")),
        "{why}"
    );
    // The child is built instead; the parent never is.
    let calls = t.engine_calls_at_least(1);
    assert!(
        calls.iter().all(|l| !l.contains(&format!("issue={p} "))),
        "{calls:?}"
    );
}

#[test]
fn a_second_plain_give_back_goes_to_the_owner() {
    // An issue was started and gave itself back 13 times, each within a
    // couple of minutes, waiting on another issue it never named in a
    // wait note (2026-12-19).
    let t = T::tenant("giveback");
    t.with_engine("workers = 1\nframe_when_idle = off\n");
    std::fs::write(t.dir.join("engine.ctl"), "build release\n").unwrap();
    let id = t.ready("Gives back", "it works");
    t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "blocked");
    assert_eq!(t.engine_calls().len(), 2, "{:?}", t.engine_calls());
    let why = t.issue(&id)["issue"]["reason"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(why.contains("gave it back twice in a row"), "{why}");
    assert_eq!(t.events(&id, "build", "gave-back").len(), 1);
}

#[test]
fn rework_waits_for_an_issue_it_needs() {
    // Rework (an issue back to ready, still claimed by its builder) does
    // not come through `ait next`, which applies needs: aiq checks them.
    let t = T::tenant("reworkneeds");
    t.with_engine("workers = 1\nframe_when_idle = off\n");
    let x = t.ait_ok(&["add", "APP", "Needed", "--criteria", "x"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = t.ready("Rework", "it works");
    t.ait_as(&format!("aiq-build-{r}"), &["claim", &r]);
    t.ait_ok(&["link", &r, "needs", &x]);
    let o = t.aiq_cfg(&["tick"]);
    let w = row(&o, &r).unwrap_or_else(|| panic!("{}", o.stdout));
    assert_eq!(w["state"], "waiting", "{}", o.stdout);
    assert!(
        w["reason"].as_str().unwrap_or_default().contains(&x),
        "{}",
        o.stdout
    );
}
