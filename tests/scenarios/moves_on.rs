//! Finished work moves on: a pass reads again between its gates, and only
//! the member with the problem steps out of a batch.

use crate::common::{self, T};
use std::process::{Child, Stdio};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

/// Starts a tick and waits until its gate has begun and holds (`waitfile`).
fn tick_in_gate(t: &T) -> Child {
    let before = t.gate_calls().len();
    let c = t.cfg().to_string_lossy().to_string();
    let child = common::spawn(
        t.aiq_cmd(&t.repo, &["tick", "--json", "--config", &c], &[])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    common::agent::wait_for(|| t.gate_calls().len() > before);
    child
}

#[test]
fn a_commit_that_waited_for_the_full_run_lands_before_the_next_gate() {
    let t = T::tenant("drained");
    let (a, _) = t.reviewed("Hotfix", &[("fix.txt", "x\n")], &["test:A.Ok"]);
    let o = t.aiq_cfg(&["land-now", &a]);
    assert_eq!(o.json["state"], "published", "{}", o.stdout);
    let main = t.main_sha();
    // The full run main owes holds this one back.
    let doc = t.branch_commit("doc", &[("doc.md", "d\n")]);
    let o = t.aiq_cfg(&["land", &doc]);
    assert_eq!(t.main_sha(), main, "{}", o.stdout);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["state"], "published", "{}", o.stdout);
    let gates = t.gate_calls();
    assert_eq!(gates.len(), 2, "main, then B on the new main: {gates:?}");
    assert!(gates[0].starts_with(&format!("head={main} ")));
    let gated = gates[1].split([' ', '=']).nth(1).unwrap();
    t.git(&["merge-base", "--is-ancestor", &doc, gated]);
}

#[test]
fn a_red_of_a_commit_replaced_during_its_gate_charges_nobody() {
    let t = T::tenant("replaced");
    let go = t.dir.join("go.txt");
    std::fs::write(
        t.ctl(),
        format!("waitfile {}\nredunless repaired.txt A.Ok\n", go.display()),
    )
    .unwrap();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Ok"]);
    let tick = tick_in_gate(&t);
    // Its builder repairs it and submits again while the gate runs.
    let wt = t.dir.join(format!("wt-task-{a}"));
    std::fs::write(wt.join("repaired.txt"), "r\n").unwrap();
    t.git_in(&wt, &["add", "-A"]);
    t.git_in(&wt, &["commit", "-qm", "repair"]);
    let tip = t.git_in(&wt, &["rev-parse", "HEAD"]);
    t.ait_ok(&["state", &a, "ready", "--reason", "repair"]);
    t.submit(&a, &tip, &["test:A.Ok"]);
    std::fs::write(&go, "").unwrap();
    let o = common::wait(tick);
    assert_eq!(row(&o, &a)["state"], "published", "{}", o.stdout);
    assert!(t.events(&a, "integrate", "refused").is_empty());
    assert_eq!(t.gate_calls().len(), 2);
}

#[test]
fn one_member_that_left_review_does_not_send_the_batch_to_the_next_tick() {
    let t = T::tenant("stepsout");
    let go = t.dir.join("go.txt");
    std::fs::write(t.ctl(), format!("waitfile {}\n", go.display())).unwrap();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Ok"]);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Ok"]);
    let (c, _) = t.reviewed("C", &[("c1.txt", "c\n")], &["test:C.Ok"]);
    let tick = tick_in_gate(&t);
    t.ait_ok(&["state", &a, "blocked", "--reason", "wait. wake: owner"]);
    std::fs::write(&go, "").unwrap();
    let o = common::wait(tick);
    assert_eq!(row(&o, &a)["state"], "waiting", "{}", o.stdout);
    for id in [&b, &c] {
        assert_eq!(row(&o, id)["state"], "published", "{}", o.stdout);
    }
    let gates = t.gate_calls();
    assert_eq!(gates.len(), 2, "{gates:?}");
    assert!(gates[1].ends_with("cited=B.Ok C.Ok"), "{gates:?}");
}

#[test]
fn a_full_claim_limit_does_not_hold_finished_work() {
    let t = T::tenant("claimsfull");
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Ok"]);
    for n in ["One", "Two"] {
        let id = t.ready(n, "it works");
        t.ait_ok(&["claim", &id, "--as", &format!("someone-{n}")]);
    }
    let lane = t.dir.join("ait.cfg");
    std::fs::write(&lane, "wip.in_progress = 2\n").unwrap();
    let lane = lane.to_string_lossy().to_string();
    let c = t.cfg().to_string_lossy().to_string();
    let o = t.aiq_env(&["tick", "--config", &c], &[("AIT_CONFIG", lane.as_str())]);
    assert_eq!(row(&o, &a)["state"], "published", "{}", o.stdout);
}

#[test]
fn a_red_not_charged_yet_keeps_its_commit_out_of_the_next_batch() {
    // Main was moved by hand and its own gate hits machine trouble, so B's
    // red cannot be charged yet.
    let t = T::tenant("staysalone");
    let (z, _) = t.reviewed("Zero", &[("zero.txt", "z\n")], &["test:Z.Ok"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &z)["state"], "published");
    t.write("pushed.txt", "p\n");
    t.git(&["add", "pushed.txt"]);
    t.git(&["commit", "-qm", "a change by hand"]);
    std::fs::write(
        t.ctl(),
        "redwith bad.txt B.Ok\nmachineunless bad.txt the database did not start\n",
    )
    .unwrap();
    let (b, _) = t.reviewed("B", &[("bad.txt", "b\n")], &["test:B.Ok"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &b)["state"], "waiting");
    std::fs::write(t.ctl(), "redwith bad.txt B.Ok\n").unwrap();
    let (c, _) = t.reviewed("C", &[("c1.txt", "c\n")], &["test:C.Ok"]);
    let (d, _) = t.reviewed("D", &[("d1.txt", "d\n")], &["test:D.Ok"]);
    let gates = t.gate_calls().len();
    let o = t.aiq_cfg(&["tick"]);
    for id in [&c, &d] {
        assert_eq!(row(&o, id)["state"], "published", "{}", o.stdout);
    }
    let calls = t.gate_calls()[gates..].to_vec();
    assert_eq!(calls.len(), 1, "C and D together, without B: {calls:?}");
    assert!(calls[0].ends_with("cited=C.Ok D.Ok"), "{calls:?}");
}
