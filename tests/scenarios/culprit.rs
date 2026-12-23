//! After a red batch, the change the failure points at is gated alone first;
//! it is still charged only for a red gate of itself.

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
fn the_failed_tests_find_the_change_to_gate_first() {
    let red = "redwith c1.txt Cart.Adds\n";
    let t = tenant("culprittests", red, Some(red));
    let main = t.main_sha();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Ok"]);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Ok"]);
    let (c, _) = t.reviewed("C", &[("c1.txt", "c\n")], &["test:C.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(
        gates(&t, &main),
        ["A.Ok B.Ok C.Ok", "C.Ok", "A.Ok B.Ok"],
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
fn many_failed_tests_still_find_the_change_to_gate_first() {
    let red: String = (0..22)
        .map(|n| format!("redwith c1.txt Class{}.T{n}\n", n % 3))
        .collect();
    let t = tenant("culpritmany", &red, Some(&red));
    let main = t.main_sha();
    t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Ok"]);
    t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Ok"]);
    let (c, _) = t.reviewed("C", &[("c1.txt", "c\n")], &["test:C.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(gates(&t, &main)[1], "C.Ok", "{}", o.stdout);
    assert_eq!(state(&o, &c), "refused", "{}", o.stdout);
    let ran = std::fs::read_to_string(t.dir.join("recheck.ctl.calls")).unwrap();
    let first = ran.lines().next().unwrap().split("cited=").nth(1).unwrap();
    assert_eq!(first.split(' ').count(), 3, "one test per class: {first}");
}
