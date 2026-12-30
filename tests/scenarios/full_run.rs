//! `gate_scope = affected`: gates before merging run only what the change
//! can reach, and a full run on main follows before too much rests on them.

use crate::common::{self, T};

fn tenant(name: &str, gate: &str, more: &str) -> T {
    let t = T::tenant(name);
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!("gate_scope = affected\n{more}"));
    std::fs::write(t.cfg(), cfg).unwrap();
    std::fs::write(t.ctl(), gate).unwrap();
    t
}

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

/// The scope each gate was asked for, in order.
fn scopes(t: &T) -> Vec<String> {
    std::fs::read_to_string(t.dir.join("gate.ctl.scopes"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn verified(t: &T) -> String {
    t.git(&["rev-parse", "refs/aiq/verified"])
}

/// Reviews one issue that adds `file` and lands it.
fn land(t: &T, file: &str) -> String {
    let (id, _) = t.reviewed(file, &[(file, "x\n")], &["test:A.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["state"], "published", "{}", o.stdout);
    id
}

#[test]
fn landings_run_affected_tests_and_main_gets_its_full_run() {
    let t = tenant("fullrun", "", "full_run_landings = 2\n");
    // The baseline is a full run of main, with nothing in review.
    let base = t.main_sha();
    t.aiq_cfg(&["tick"]);
    assert_eq!(scopes(&t), ["full"]);
    assert_eq!(verified(&t), base);
    t.aiq_cfg(&["tick"]);
    assert_eq!(scopes(&t), ["full"], "main did not move: no second run");

    land(&t, "one.txt");
    land(&t, "two.txt");
    assert_eq!(scopes(&t), ["full", "affected", "affected"]);
    assert_eq!(verified(&t), base);
    let s = t.aiq_cfg(&["status"]);
    assert_eq!(s.json["full_run"]["pending"], 2, "{}", s.stdout);
    assert!(s.json["full_run"]["owed"].is_string(), "{}", s.stdout);

    // Owed now: it goes before the next issue's gate.
    let id = land(&t, "three.txt");
    assert_eq!(scopes(&t)[3..], ["full", "affected"]);
    assert_eq!(verified(&t), t.git(&["rev-parse", "main~1"]));
    assert_eq!(t.issue(&id)["issue"]["state"], "done");
}

#[test]
fn a_change_to_a_wide_path_gets_the_whole_gate() {
    let t = tenant("fullwide", "", "gate_full_paths = build/**\n");
    t.aiq_cfg(&["tick"]);
    land(&t, "build/common.txt");
    assert_eq!(scopes(&t), ["full", "full"]);
    // That gate proved main's own tree: nothing is owed for it.
    t.aiq_cfg(&["tick"]);
    assert_eq!(verified(&t), t.main_sha());
    assert_eq!(scopes(&t).len(), 2);
}

#[test]
fn a_break_only_the_full_run_sees_holds_all_but_its_fix() {
    let t = tenant(
        "fullred",
        "redfull one.txt Far.Away\n",
        "full_run_landings = 1\n",
    );
    let base = t.main_sha();
    t.aiq_cfg(&["tick"]);
    land(&t, "one.txt");
    let (b, _) = t.reviewed("B", &[("two.txt", "x\n")], &["test:B.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["state"], "waiting", "{}", o.stdout);
    let why = row(&o, &b)["reason"].as_str().unwrap();
    assert!(why.contains("main is red (Far.Away)"), "{why}");
    assert_eq!(t.issue(&b)["issue"]["state"], "in_review", "not charged");
    assert_eq!(verified(&t), base);
    let n = scopes(&t).len();
    t.aiq_cfg(&["tick"]);
    assert_eq!(scopes(&t).len(), n, "a red main is not run again");
}

#[test]
fn nothing_is_published_while_a_full_run_is_owed() {
    let t = tenant("fullhold", "", "full_run_landings = 1\n");
    t.aiq_cfg(&["tick"]);
    land(&t, "one.txt");
    let main = t.main_sha();
    let sha = t.branch_commit("hand", &[("hand.txt", "h\n")]);
    let o = t.aiq_cfg(&["land", &sha]);
    assert_eq!(o.json["state"], "held", "{}", o.stdout);
    assert_eq!(o.json["cause"], "full-run", "{}", o.stdout);
    assert_eq!(t.main_sha(), main);
    // The run passes, and the commit lands by itself.
    t.aiq_cfg(&["tick"]);
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.main_sha(), sha);
}

#[test]
fn a_gate_that_ran_some_tests_is_no_full_proof() {
    let t = tenant("fullpart", "report\nranscope affected\n", "");
    let main = t.main_sha();
    let (a, _) = t.reviewed("A", &[("one.txt", "x\n")], &["test:A.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert!(o.stdout.contains("GATE_SCOPE"), "{}", o.stdout);
    let n = scopes(&t).len();
    t.aiq_cfg(&["tick"]);
    assert_eq!(scopes(&t).len(), n, "no gate runs again for nothing");
    assert_eq!(t.main_sha(), main);
    assert_eq!(t.issue(&a)["issue"]["state"], "in_review");
}
