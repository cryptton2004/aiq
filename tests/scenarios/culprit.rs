//! After a red batch, the change the failure points at is judged first: by
//! reruns of the failed tests when they prove it, else by a gate of itself.

use crate::common::{self, T};

fn tenant(name: &str, gate: &str, recheck: Option<&str>) -> T {
    let t = T::tenant(name);
    if let Some(text) = recheck {
        let ctl = t.dir.join("recheck.ctl");
        std::fs::write(&ctl, text).unwrap();
        let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
        cfg.push_str(&format!(
            "recheck = \"{}\" \"{}\"\n",
            common::testgate().display(),
            ctl.display()
        ));
        std::fs::write(t.cfg(), cfg).unwrap();
    }
    std::fs::write(t.ctl(), gate).unwrap();
    t
}

fn state(o: &common::Out, id: &str) -> String {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))["state"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// What each gate of issues cited, in order (a gate of main itself, asked
/// whether the red is its own, runs on main's commit and is left out).
fn gates(t: &T, main: &str) -> Vec<String> {
    t.gate_calls()
        .iter()
        .filter(|l| !l.contains(&format!("head={main} ")))
        .map(|l| l.split("cited=").nth(1).unwrap_or("").to_string())
        .collect()
}

#[test]
fn a_rerun_that_repeats_the_red_sends_the_change_back_without_a_gate() {
    let red = "redwith c1.txt Cart.Adds\n";
    let t = tenant("culprittests", red, Some(red));
    let main = t.main_sha();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Ok"]);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Ok"]);
    let (c, _) = t.reviewed("C", &[("c1.txt", "c\n")], &["test:C.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(
        gates(&t, &main),
        ["A.Ok B.Ok C.Ok", "A.Ok B.Ok"],
        "{}",
        o.stdout
    );
    assert_eq!(state(&o, &a), "published", "{}", o.stdout);
    assert_eq!(state(&o, &b), "published", "{}", o.stdout);
    assert_eq!(state(&o, &c), "refused", "{}", o.stdout);
    let ev = t.events(&c, "batch", "culprit");
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!(ev[0]["by"], "tests");
    assert_eq!(ev[0]["right"], true);
    let ev = t.events(&c, "batch", "settled");
    assert_eq!(ev[0]["tests"], serde_json::json!(["Cart.Adds"]), "{ev:?}");
    let why = t.events(&c, "integrate", "refused")[0]["reason"].to_string();
    for part in [
        "Cart.Adds",
        "fails in a rerun of the failed tests",
        "passes without it",
        "the batch's gate log is",
    ] {
        assert!(why.contains(part), "{part}: {why}");
    }
}

/// Three reviewed issues, of which the last adds `c1.txt`.
fn three(t: &T) -> [String; 3] {
    ["a1.txt", "b1.txt", "c1.txt"].map(|f| {
        let name = f[..1].to_uppercase();
        t.reviewed(&name, &[(f, "x\n")], &[&format!("test:{name}.Ok")])
            .0
    })
}

/// C, pointed at by the failed test, is not settled by the reruns for
/// `why`: its own gate decides.
fn falls_back(t: &T, why: &str) -> common::Out {
    let main = t.main_sha();
    let [_, _, c] = three(t);
    let o = t.aiq_cfg(&["tick"]);
    let ev = t.events(&c, "batch", "settled");
    assert_eq!(ev[0]["proven"], false, "{ev:?}");
    assert!(ev[0]["reason"].to_string().contains(why), "{ev:?}");
    assert_eq!(gates(t, &main)[1], "C.Ok", "{}", o.stdout);
    o
}

#[test]
fn a_test_that_fails_without_the_change_too_charges_nobody_from_a_rerun() {
    // The rerun fails everywhere, the gate only with C.
    let t = tenant(
        "culpritboth",
        "redwith c1.txt Cart.Adds\n",
        Some("redwith a.txt Cart.Adds\n"),
    );
    let main = t.main_sha();
    let [a, _, c] = three(&t);
    t.aiq_cfg(&["tick"]);
    // The search blames the first merge; the rerun without A is red too.
    let ev = t.events(&a, "batch", "settled");
    assert_eq!(ev[0]["proven"], false, "{ev:?}");
    assert_eq!(gates(&t, &main)[1], "A.Ok");
    assert!(t.events(&a, "integrate", "refused").is_empty());
    assert!(!t.events(&c, "integrate", "refused").is_empty());
}

#[test]
fn a_rerun_that_lists_no_passed_test_leaves_it_to_the_gate() {
    let t = tenant(
        "culpritnopass",
        "redwith c1.txt Cart.Adds\n",
        Some("redwith c1.txt Cart.Adds\nnopass\n"),
    );
    falls_back(&t, "listed as passed without it");
}

#[test]
fn another_row_that_passes_without_the_change_is_no_proof() {
    let t = tenant(
        "culpritrow",
        "redwith c1.txt Cart.Adds(1)\n",
        Some("redwith c1.txt Cart.Adds(1)\nnopass\npasskey Cart.Adds(2)\npasskey Cart.Adds\n"),
    );
    falls_back(&t, "listed as passed without it");
}

#[test]
fn a_rerun_on_a_failing_machine_leaves_it_to_the_gate() {
    let t = tenant(
        "culpritmachine",
        "redwith c1.txt Cart.Adds\n",
        Some("redwith c1.txt Cart.Adds\nmachine no disk space\n"),
    );
    falls_back(&t, "no disk space");
}

#[test]
fn a_rerun_that_runs_out_of_time_leaves_it_to_the_gate() {
    // It reports the failure, then waits for a file that never comes.
    let t = tenant(
        "culpritslow",
        "say FAIL Style (exit 1)\nsay === Style: FAIL\nsay error: c1.txt is wrong\n\
         redwith c1.txt Cart.Adds\n",
        Some("failnow Cart.Adds\nwaitfile never\n"),
    );
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str("gate_timeout_minutes = 10\n");
    std::fs::write(t.cfg(), cfg).unwrap();
    let main = t.main_sha();
    let [_, _, c] = three(&t);
    let o = t.aiq_env(&["tick"], &[("AIQ_TEST_MINUTE_MS", "300")]);
    let ev = t.events(&c, "batch", "settled");
    assert_eq!(
        ev[0]["reason"], "the rerun with it did not end by itself",
        "{ev:?}"
    );
    assert_eq!(gates(&t, &main)[1], "C.Ok", "{}", o.stdout);
}

#[test]
fn a_known_flaky_test_that_fails_again_is_no_proof() {
    let red = "redwith c1.txt Flaky.Test\n";
    let t = tenant("culpritflaky", red, Some(red));
    crate::flake_batch::seed_flaky(&t);
    falls_back(&t, "known to fail without a cause");
}

/// A tick on three changes whose reruns pause until `then` is done.
fn while_rerunning(name: &str, then: impl FnOnce(&T, &[String; 3])) -> (T, [String; 3], String) {
    let red = "redwith c1.txt Cart.Adds\n";
    let t = tenant(name, red, Some(red));
    let go = t.dir.join("go");
    let ctl = t.dir.join("recheck.ctl");
    std::fs::write(&ctl, format!("waitfile {}\n{red}", go.display())).unwrap();
    let main = t.main_sha();
    let ids = three(&t);
    let cfg = t.cfg().to_string_lossy().to_string();
    let tick = common::spawn(
        t.aiq_cmd(&t.repo, &["tick", "--json", "--config", &cfg], &[])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    );
    common::agent::wait_for(|| t.dir.join("recheck.ctl.calls").exists());
    then(&t, &ids);
    std::fs::write(&go, "").unwrap();
    common::wait(tick);
    (t, ids, main)
}

#[test]
fn main_that_moves_during_the_reruns_leaves_it_to_the_gate() {
    let (t, [_, _, c], main) = while_rerunning("culpritmoved", |t, _| {
        let sha = t.branch_commit("other", &[("m1.txt", "m\n")]);
        t.git(&["update-ref", "refs/heads/main", &sha]);
    });
    let ev = t.events(&c, "batch", "settled");
    assert_eq!(ev[0]["reason"], "main moved during the reruns", "{ev:?}");
    assert!(gates(&t, &main).contains(&"C.Ok".to_string()));
}

#[test]
fn a_change_submitted_again_during_the_reruns_is_not_charged() {
    let (t, [_, _, c], _) = while_rerunning("culpritagain", |t, [_, _, c]| {
        let wt = t.dir.join(format!("wt-task-{c}"));
        t.git_in(&wt, &["mv", "c1.txt", "c2.txt"]);
        t.git_in(&wt, &["commit", "-qm", "repair"]);
        let tip = t.git_in(&wt, &["rev-parse", "HEAD"]);
        t.ait_ok(&["state", c, "ready", "--reason", "repair"]);
        t.submit(c, &tip, &["test:C.Ok"]);
    });
    assert_eq!(t.events(&c, "batch", "settled").len(), 1);
    assert!(t.events(&c, "integrate", "refused").is_empty());
    assert_eq!(t.git(&["show", "refs/heads/main:c2.txt"]), "x");
}

#[test]
fn a_file_the_failure_names_points_at_its_change() {
    let t = tenant(
        "culpritfile",
        "say FAIL Style (exit 1)\nsay === Style: FAIL\n\
         say error: src/bad.txt has a line that is too long\nredif src/bad.txt\n",
        None,
    );
    let main = t.main_sha();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Ok"]);
    let (b, _) = t.reviewed("B", &[("src/bad.txt", "b\n")], &["test:B.Ok"]);
    let (c, _) = t.reviewed("C", &[("c1.txt", "c\n")], &["test:C.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(
        gates(&t, &main),
        ["A.Ok B.Ok C.Ok", "B.Ok", "A.Ok C.Ok"],
        "{}",
        o.stdout
    );
    assert_eq!(state(&o, &a), "published", "{}", o.stdout);
    assert_eq!(state(&o, &b), "refused", "{}", o.stdout);
    assert_eq!(state(&o, &c), "published", "{}", o.stdout);
    assert_eq!(t.events(&b, "batch", "culprit")[0]["by"], "file");
}

#[test]
fn a_change_the_search_points_at_wrongly_lands_uncharged() {
    // The test fails only with A and B together: B is pointed at, passes
    // alone and lands. A then fails on a main that holds B.
    let red = "redpair a1.txt b1.txt Cart.Adds\n";
    let t = tenant("culpritpair", red, Some(red));
    let main = t.main_sha();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Ok"]);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Ok"]);
    let (c, _) = t.reviewed("C", &[("c1.txt", "c\n")], &["test:C.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(gates(&t, &main)[..2], ["A.Ok B.Ok C.Ok", "B.Ok"]);
    assert_eq!(state(&o, &b), "published", "{}", o.stdout);
    assert_eq!(state(&o, &a), "refused", "{}", o.stdout);
    assert_eq!(state(&o, &c), "published", "{}", o.stdout);
    assert_eq!(t.events(&b, "batch", "culprit")[0]["right"], false);
    assert_eq!(t.events(&a, "batch", "culprit")[0]["right"], true);
}

#[test]
fn many_failed_tests_still_find_the_change_to_send_back() {
    let red: String = (0..22)
        .map(|n| format!("redwith c1.txt Class{}.T{n}\n", n % 3))
        .collect();
    let t = tenant("culpritmany", &red, Some(&red));
    let main = t.main_sha();
    t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Ok"]);
    t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Ok"]);
    let (c, _) = t.reviewed("C", &[("c1.txt", "c\n")], &["test:C.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(gates(&t, &main)[1], "A.Ok B.Ok", "{}", o.stdout);
    assert_eq!(state(&o, &c), "refused", "{}", o.stdout);
    let ran = std::fs::read_to_string(t.dir.join("recheck.ctl.calls")).unwrap();
    let first = ran.lines().next().unwrap().split("cited=").nth(1).unwrap();
    assert_eq!(first.split(' ').count(), 3, "one test per class: {first}");
}
