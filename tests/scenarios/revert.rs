//! Main's full run is red and one landed issue is clearly the cause: its
//! merge comes back off main by itself and the issue goes to its builder.

use crate::common::{self, T};
use serde_json::Value;

const RED: &str = "redfull bad.txt Far.Away\n";
/// The recheck fails the test wherever the file is.
const PROBE: &str = "redwith bad.txt Far.Away\n";

fn tenant(name: &str) -> T {
    let t = T::tenant(name);
    let ctl = t.dir.join("recheck.ctl");
    std::fs::write(&ctl, PROBE).unwrap();
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "gate_scope = affected\nfull_run_landings = 3\nrecheck = \"{}\" \"{}\"\n",
        common::testgate().display(),
        ctl.display()
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
    std::fs::write(t.ctl(), RED).unwrap();
    let base = t.main_sha();
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.git(&["rev-parse", "refs/aiq/verified"]), base);
    t
}

fn row<'a>(o: &'a common::Out, id: &str) -> &'a Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

/// Lands one, bad and two in one gate of affected tests; returns their ids.
fn three(t: &T) -> [String; 3] {
    let ids =
        ["one.txt", "bad.txt", "two.txt"].map(|f| t.reviewed(f, &[(f, "x\n")], &["test:A.Ok"]).0);
    let o = t.aiq_cfg(&["tick"]);
    for id in &ids {
        assert_eq!(row(&o, id)["state"], "published", "{}", o.stdout);
    }
    ids
}

/// Main without bad.txt but with the others, its issue ready to rework on
/// a branch that holds the change, and nobody else touched.
fn taken_back(t: &T, ids: &[String; 3]) {
    let files = t.git(&["ls-tree", "--name-only", "main"]);
    assert!(!files.contains("bad.txt"), "{files}");
    assert!(files.contains("one.txt") && files.contains("two.txt"));
    let main = t.main_sha();
    assert_eq!(t.git(&["rev-parse", "refs/aiq/verified"]), main);
    let subject = t.git(&["log", "-1", "--format=%s", "main"]);
    assert_eq!(subject, format!("Revert {}: it broke main", ids[1]));
    let states = ids.clone().map(|id| t.issue(&id)["issue"]["state"].clone());
    assert_eq!(states, ["done", "ready", "done"]);
    let branch = format!("task/{}", ids[1]);
    assert_eq!(t.git(&["rev-parse", &format!("{branch}^")]), main);
    let files = t.git(&["ls-tree", "--name-only", &branch]);
    assert!(files.contains("bad.txt"), "{files}");
    let notes = t.issue(&ids[1])["notes"].to_string();
    assert_eq!(notes.matches("finish refused [gate-red]").count(), 1);
    assert!(notes.contains("Far.Away"), "{notes}");
    assert_eq!(t.events(&ids[1], "main", "reverted").len(), 1);
}

#[test]
fn the_change_that_broke_main_comes_off_it_and_goes_back() {
    let t = tenant("revert");
    let ids = three(&t);
    t.aiq_cfg(&["tick"]);
    taken_back(&t, &ids);
    let bugs = t.ait_ok(&["list", "--type", "bug"])["issues"].to_string();
    assert!(!bugs.contains("Main is red"), "{bugs}");
    // Later ticks do nothing more, and do not close it from its old merge.
    let n = t.gate_calls().len();
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.gate_calls().len(), n);
    assert_eq!(t.issue(&ids[1])["issue"]["state"], "ready");
}

#[test]
fn a_crash_at_any_step_of_the_revert_is_picked_up() {
    let t = tenant("revertcrash");
    let ids = three(&t);
    let c = t.cfg().to_string_lossy().to_string();
    for at in [
        "revert_gated",
        "revert_published",
        "revert_branch",
        "revert_reopened",
    ] {
        let o = common::wait(
            t.aiq_cmd(&t.repo, &["tick", "--config", &c], &[("AIQ_FAULT", at)])
                .spawn()
                .unwrap(),
        );
        assert_eq!(o.code, 9, "{at}: {}", o.stdout);
    }
    let gates = t.gate_calls().len();
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.gate_calls().len(), gates, "the revert is gated once");
    taken_back(&t, &ids);
}

#[test]
fn an_owner_change_in_the_way_is_never_touched() {
    let t = tenant("revertdirty");
    let ids = three(&t);
    t.write("bad.txt", "the owner is editing this\n");
    let main = t.main_sha();
    let (d, _) = t.reviewed("D", &[("d.txt", "x\n")], &["test:D.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(t.main_sha(), main);
    let why = row(&o, &d)["reason"].as_str().unwrap().to_string();
    assert!(why.contains("bad.txt"), "{why}");
    assert_eq!(t.read("bad.txt"), "the owner is editing this\n");
    // Once it is out of the way, the revert lands.
    t.write("bad.txt", "x\n");
    t.aiq_cfg(&["tick"]);
    assert!(
        !t.git(&["ls-tree", "--name-only", "main"])
            .contains("bad.txt")
    );
    assert_eq!(t.issue(&ids[1])["issue"]["state"], "ready");
}

#[test]
fn work_built_on_it_keeps_it_on_main_and_a_fix_is_built() {
    let t = tenant("revertbuilton");
    let bad = t.reviewed("bad", &[("bad.txt", "x\n")], &["test:A.Ok"]).0;
    t.aiq_cfg(&["tick"]);
    for f in ["one.txt", "two.txt"] {
        // Their branches start from main, which has the bad change.
        t.reviewed(f, &[(f, "x\n")], &["test:A.Ok"]);
        t.aiq_cfg(&["tick"]);
    }
    t.aiq_cfg(&["tick"]);
    assert!(t.path("bad.txt").exists());
    assert_eq!(t.issue(&bad)["issue"]["state"], "done");
    let bugs = t.ait_ok(&["list", "--type", "bug"])["issues"].to_string();
    assert!(bugs.contains("Main is red: Far.Away"), "{bugs}");
}

#[test]
fn unlanded_work_built_on_it_waits_until_it_lands_again() {
    let t = tenant("revertheld");
    let ids = three(&t);
    let (d, _) = t.reviewed("D", &[("d.txt", "x\n")], &["test:D.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &d);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    let why = r["reason"].as_str().unwrap();
    assert!(why.contains(&format!("built on {}", ids[1])), "{why}");
}

#[test]
fn the_fixed_change_lands_whole_after_a_full_gate() {
    let t = tenant("revertagain");
    let ids = three(&t);
    t.aiq_cfg(&["tick"]);
    let id = &ids[1];
    // The builder adds its fix on the branch it was given back.
    std::fs::write(t.ctl(), "").unwrap();
    let wt = t.dir.join("wt-again");
    let w = wt.to_string_lossy().to_string();
    t.git(&["worktree", "add", "-q", &w, &format!("task/{id}")]);
    std::fs::write(wt.join("fix.txt"), "fixed\n").unwrap();
    t.git_in(&wt, &["add", "-A"]);
    t.git_in(&wt, &["commit", "-q", "-m", "fix"]);
    let sha = t.git_in(&wt, &["rev-parse", "HEAD"]);
    t.submit(id, &sha, &["test:A.Ok"]);
    let revs = t.ait_ok(&["list", "--parent", id, "--type", "review", "--all"]);
    for r in revs["issues"].as_array().unwrap() {
        let r = r["id"].as_str().unwrap();
        let g = t.ait_ok(&["claim", r, "--as", "r2"])["claim"]["generation"].to_string();
        t.ait_ok(&[
            "done",
            r,
            "--summary",
            "ok",
            "--gen",
            &g,
            "--ran",
            "opus, high",
            "--as",
            "r2",
        ]);
    }
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, id)["state"], "published", "{}", o.stdout);
    let files = t.git(&["ls-tree", "--name-only", "main"]);
    assert!(
        files.contains("bad.txt") && files.contains("fix.txt"),
        "{files}"
    );
    let scopes = std::fs::read_to_string(t.dir.join("gate.ctl.scopes")).unwrap();
    assert_eq!(scopes.lines().last(), Some("full"), "{scopes}");
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.issue(id)["issue"]["state"], "done");
}
