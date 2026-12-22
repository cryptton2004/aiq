//! A red gate's failed tests are run again before anyone is blamed, and
//! only a gate that proved the rest was fine turns green from it.

use crate::common::{self, T};

/// A tenant whose gate follows `gate` and whose recheck and holdout follow
/// `recheck.ctl` and `holdout.ctl`.
fn tenant(name: &str, gate: &str, recheck: &str) -> T {
    let t = T::tenant(name);
    let exe = common::testgate();
    let line = |f: &str| format!("\"{}\" \"{}\"", exe.display(), t.dir.join(f).display());
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "recheck = {}\nholdout = {}\n",
        line("recheck.ctl"),
        line("holdout.ctl")
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
    std::fs::write(t.ctl(), gate).unwrap();
    std::fs::write(t.dir.join("recheck.ctl"), recheck).unwrap();
    t
}

fn calls(t: &T, name: &str) -> usize {
    std::fs::read_to_string(t.dir.join(format!("{name}.ctl.calls")))
        .unwrap_or_default()
        .lines()
        .count()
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

#[test]
fn a_failed_test_that_passes_again_costs_no_second_gate() {
    let t = tenant("rerungreen", "exit 1\nfail Door.Opens\nreport\n", "");
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(state(&o, &a), "published", "{}", o.stdout);
    assert_eq!(state(&o, &b), "published", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 1);
    assert_eq!(calls(&t, "recheck"), 1);
    assert_eq!(calls(&t, "holdout"), 1, "the holdout still ran");
    // The flip is on record for the Gate page.
    let s = t.serve();
    let p = s.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let v = s.json(&format!("/api/{p}/page/gate?range=24h"));
    let flaky = v["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == "Confirmed flaky tests")
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(flaky["rows"][0][0], "Door.Opens", "{flaky}");
}

#[test]
fn a_holdout_that_fails_after_a_rerun_still_blocks() {
    let t = tenant("rerunholdout", "exit 1\nfail Door.Opens\nreport\n", "");
    std::fs::write(t.dir.join("holdout.ctl"), "exit 1\nfail Hidden.Case\n").unwrap();
    let main = t.main_sha();
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_ne!(state(&o, &a), "published", "{}", o.stdout);
    assert_eq!(t.main_sha(), main);
    assert_eq!(
        calls(&t, "recheck"),
        1,
        "a holdout failure is not run again"
    );
}

#[test]
fn without_a_whole_report_a_passing_rerun_only_gates_again() {
    // No report, one of an earlier run, and one naming another failed step.
    for (name, how) in [
        ("none", ""),
        ("old", "report old\n"),
        ("step", "report step\n"),
    ] {
        let gate = format!("redtimes 1 Door.Opens\n{how}");
        let t = tenant(&format!("rerun{name}"), &gate, "");
        let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
        let (b, _) = t.reviewed("B", &[("b1.txt", "b\n")], &["test:B.Works"]);
        let o = t.aiq_cfg(&["tick"]);
        assert_eq!(state(&o, &a), "published", "{name}: {}", o.stdout);
        assert_eq!(state(&o, &b), "published", "{name}: {}", o.stdout);
        assert_eq!(t.gate_calls().len(), 2, "{name}: gated again, not split");
    }
}

#[test]
fn a_test_that_keeps_failing_is_charged_even_when_it_was_flaky_before() {
    let t = tenant(
        "rerunred",
        "redwith a1.txt Door.Opens\nreport\n",
        "redwith a1.txt Door.Opens\n",
    );
    // Known flaky from an earlier gate.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    for (i, (to, failed)) in [("red", vec!["Door.Opens"]), ("green", vec![])]
        .iter()
        .enumerate()
    {
        let data = serde_json::json!({"members": ["APP-9-01"], "failed": failed, "tree": "seed"});
        db.execute(
            "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
             VALUES (?1, 'demo', NULL, 'gate', ?2, ?3)",
            rusqlite::params![now - 3_600_000 + i as i64, to, data.to_string()],
        )
        .unwrap();
    }
    let (a, _) = t.reviewed("A", &[("a1.txt", "a\n")], &["test:A.Works"]);
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.issue(&a)["issue"]["state"], "ready", "sent back");
    let reason = t.issue(&a)["issue"]["reason"].to_string();
    assert!(reason.contains("Door.Opens"), "{reason}");
    assert_eq!(calls(&t, "recheck"), 3);
}

#[test]
fn a_test_the_change_touches_must_pass_every_time() {
    // It fails in the gate, passes once, then fails: a change that makes
    // its own test flaky does not land.
    let t = tenant("rerunstrict", "exit 1\nfail Door.Opens\nreport\n", "");
    let (a, _) = t.reviewed("A", &[("tests/Door.cs", "d\n")], &["test:A.Works"]);
    // The recheck passes the first time only.
    std::fs::write(t.dir.join("recheck.ctl"), "redafter 1 Door.Opens\n").unwrap();
    let main = t.main_sha();
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.main_sha(), main);
    assert_eq!(calls(&t, "recheck"), 2);
    assert_eq!(t.issue(&a)["issue"]["state"], "ready", "sent back");
}
