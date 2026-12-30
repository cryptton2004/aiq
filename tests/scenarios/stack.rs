//! Branches built on another issue that has not landed: reviewed on their
//! own part, never ahead of what they carry, charged for their own work.

use crate::common::{Out, T};
use serde_json::Value;

fn row(o: &Out, id: &str) -> Value {
    o.json["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["issue"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

fn why(o: &Out, id: &str) -> String {
    row(o, id)["reason"].as_str().unwrap_or("").to_string()
}

/// `task/<id>` started at `on` (or gone on with, `None`), one commit that
/// writes `file`; its tip.
fn commit(t: &T, id: &str, on: Option<&str>, file: &str) -> String {
    let task = format!("task/{id}");
    match on {
        Some(on) => t.git(&["checkout", "-q", "-B", &task, on]),
        None => t.git(&["checkout", "-q", &task]),
    };
    t.write(file, file);
    t.git(&["add", "-A"]);
    t.git(&["commit", "-qm", &format!("write {file}")]);
    let tip = t.git(&["rev-parse", "HEAD"]);
    t.git(&["checkout", "-q", "main"]);
    tip
}

/// Issue `title` built on `on`, submitted, with its review passed.
fn passed(t: &T, title: &str, on: &str, file: &str) -> (String, String) {
    let id = t.ready(title, "it works");
    let tip = commit(t, &id, Some(on), file);
    t.submit(&id, &tip, &[&format!("test:{title}.Ok")]);
    t.review_passes(&id);
    (id, tip)
}

/// `id` submitted again at `tip` after its owner took it back.
fn again(t: &T, id: &str, title: &str, tip: &str) {
    t.submit(id, tip, &[&format!("test:{title}.Ok")]);
    t.review_passes(id);
}

fn state(t: &T, id: &str) -> String {
    t.issue(id)["issue"]["state"].as_str().unwrap().to_string()
}

fn cited(t: &T) -> Vec<String> {
    t.gate_calls()
        .iter()
        .map(|l| l.split("cited=").nth(1).unwrap_or("").to_string())
        .collect()
}

#[test]
fn a_stack_lands_in_one_batch_the_lower_first() {
    let t = T::tenant("stackboth");
    // The upper is first in the tracker's order.
    let up = t.ready("Up", "it works");
    let (low, low_tip) = passed(&t, "Low", "main", "low.txt");
    let tip = commit(&t, &up, Some(&low_tip), "up.txt");
    again(&t, &up, "Up", &tip);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &low)["state"], "published", "{}", o.stdout);
    assert_eq!(row(&o, &up)["state"], "published", "{}", o.stdout);
    assert_eq!(cited(&t), ["Low.Ok Up.Ok"]);
    let log = t.git(&["log", "--first-parent", "--format=%s", "-2", "main"]);
    assert_eq!(log, format!("Merge {up}: Up\nMerge {low}: Low"));
}

#[test]
fn the_upper_waits_uncharged_while_the_lower_is_reworked() {
    let t = T::tenant("stackred");
    std::fs::write(t.ctl(), "redwith low.txt Low.Breaks\n").unwrap();
    let (low, low_tip) = passed(&t, "Low", "main", "low.txt");
    let (up, _) = passed(&t, "Up", &low_tip, "up.txt");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &low)["state"], "refused", "{}", o.stdout);
    assert_eq!(row(&o, &up)["state"], "waiting", "{}", o.stdout);
    assert!(
        why(&o, &up).contains(&format!("waits for {low}, which it builds on (ready)")),
        "{}",
        o.stdout
    );
    assert!(t.events(&up, "integrate", "refused").is_empty());
    let s = t.aiq_cfg(&["status"]);
    assert_eq!(s.json["stacked"][0]["issue"], up.as_str(), "{}", s.stdout);
    assert_eq!(s.json["stacked"][0]["waits_for"], low.as_str());
    // The lower goes on from its commit: the upper needs nothing new.
    std::fs::write(t.ctl(), "").unwrap();
    let fixed = commit(&t, &low, None, "fix.txt");
    again(&t, &low, "Low", &fixed);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &low)["state"], "published", "{}", o.stdout);
    assert_eq!(row(&o, &up)["state"], "published", "{}", o.stdout);
    let s = t.aiq_cfg(&["status"]);
    assert_eq!(s.json["stacked"], serde_json::json!([]), "{}", s.stdout);
}

#[test]
fn a_dropped_lower_sends_the_upper_back_uncharged() {
    let t = T::tenant("stackdrop");
    let (low, low_tip) = passed(&t, "Low", "main", "low.txt");
    let (up, _) = passed(&t, "Up", &low_tip, "up.txt");
    // Known as the lower's before it is dropped.
    std::fs::write(t.ctl(), "redwith low.txt Low.Breaks\n").unwrap();
    t.aiq_cfg(&["tick"]);
    std::fs::write(t.ctl(), "").unwrap();
    #[rustfmt::skip]
    t.ait_ok(&["state", &low, "dropped", "--reason", "not wanted", "--force"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &up);
    assert_eq!(
        (&r["state"], &r["cause"], &r["to"]),
        (&"refused".into(), &"stack".into(), &"ready".into()),
        "{}",
        o.stdout
    );
    assert!(why(&o, &up).contains("was dropped"), "{}", o.stdout);
    assert!(
        !t.git(&["ls-tree", "--name-only", "main"])
            .contains("low.txt")
    );
}

#[test]
fn a_rebased_lower_sends_the_upper_back_with_what_to_merge() {
    let t = T::tenant("stackrebase");
    std::fs::write(t.ctl(), "redwith low.txt Low.Breaks\n").unwrap();
    let (low, low_tip) = passed(&t, "Low", "main", "low.txt");
    let (up, _) = passed(&t, "Up", &low_tip, "up.txt");
    t.aiq_cfg(&["tick"]);
    std::fs::write(t.ctl(), "").unwrap();
    let anew = commit(&t, &low, Some("main"), "other.txt");
    again(&t, &low, "Low", &anew);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &low)["state"], "published", "{}", o.stdout);
    assert_eq!(row(&o, &up)["cause"], "stack", "{}", o.stdout);
    assert!(
        why(&o, &up).contains(&format!("has replaced by {}", &anew[..10])),
        "{}",
        o.stdout
    );
    assert_eq!(state(&t, &up), "ready");
}

#[test]
fn replaced_work_never_lands_beside_what_replaced_it() {
    let t = T::tenant("stackreplaced");
    std::fs::write(t.ctl(), "redwith low.txt Low.Breaks\n").unwrap();
    let (low, first) = passed(&t, "Low", "main", "low.txt");
    t.aiq_cfg(&["tick"]);
    std::fs::write(t.ctl(), "").unwrap();
    let anew = commit(&t, &low, Some("main"), "other.txt");
    again(&t, &low, "Low", &anew);
    // The upper carries both, merged.
    let up = t.ready("Up", "it works");
    commit(&t, &up, Some(&first), "up.txt");
    t.git(&["checkout", "-q", &format!("task/{up}")]);
    t.git(&["merge", "-q", "--no-edit", &anew]);
    let tip = t.git(&["rev-parse", "HEAD"]);
    t.git(&["checkout", "-q", "main"]);
    again(&t, &up, "Up", &tip);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &low)["state"], "published", "{}", o.stdout);
    assert_ne!(row(&o, &up)["state"], "published", "{}", o.stdout);
    let files = t.git(&["ls-tree", "--name-only", "main"]);
    assert!(files.contains("other.txt") && !files.contains("low.txt"));
}

#[test]
fn two_issues_on_one_lower_both_wait_for_it() {
    let t = T::tenant("stacktwo");
    let low = t.ready("Low", "it works");
    let low_tip = commit(&t, &low, Some("main"), "low.txt");
    t.submit(&low, &low_tip, &["test:Low.Ok"]);
    let (a, _) = passed(&t, "A", &low_tip, "a.txt");
    let (b, _) = passed(&t, "B", &low_tip, "b.txt");
    let (plain, _) = passed(&t, "Plain", "main", "p.txt");
    let o = t.aiq_cfg(&["tick"]);
    // Only the lower's review is missing; the plain one lands meanwhile.
    for id in [&a, &b] {
        assert!(why(&o, id).contains("(in review)"), "{}", o.stdout);
    }
    assert_eq!(row(&o, &plain)["state"], "published", "{}", o.stdout);
    assert!(
        !t.git(&["ls-tree", "--name-only", "main"])
            .contains("low.txt")
    );
    t.aiq_cfg(&["tick"]);
    let rev = t.ait_ok(&["list", "--parent", &low, "--type", "review", "--all"]);
    assert!(!rev["issues"].as_array().unwrap().is_empty());
}

#[test]
fn a_stack_longer_than_the_batch_lands_over_several_gates() {
    let t = T::tenant("stacklong");
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}batch_max = 2\n")).unwrap();
    let (a, at) = passed(&t, "A", "main", "a.txt");
    let (b, bt) = passed(&t, "B", &at, "b.txt");
    let (c, _) = passed(&t, "C", &bt, "c.txt");
    let (plain, _) = passed(&t, "Plain", "main", "p.txt");
    for _ in 0..3 {
        t.aiq_cfg(&["tick"]);
    }
    for id in [&a, &b, &c, &plain] {
        assert_eq!(state(&t, id), "done", "{id}");
    }
    assert_eq!(cited(&t), ["A.Ok B.Ok", "C.Ok Plain.Ok"]);
}

#[test]
fn an_upper_marked_to_be_gated_next_lets_its_lower_go_first() {
    let t = T::tenant("stacknext");
    let (plain, _) = passed(&t, "Plain", "main", "p.txt");
    let (low, low_tip) = passed(&t, "Low", "main", "low.txt");
    let (up, _) = passed(&t, "Up", &low_tip, "up.txt");
    assert_eq!(t.aiq_cfg(&["gate-next", &up]).code, 0);
    t.aiq_cfg(&["tick"]);
    assert_eq!(cited(&t), ["Low.Ok", "Up.Ok", "Plain.Ok"]);
    for id in [&plain, &low, &up] {
        assert_eq!(state(&t, id), "done");
    }
}

#[test]
fn two_issues_that_carry_each_other_are_named_and_never_gated() {
    let t = T::tenant("stackcircle");
    std::fs::write(t.ctl(), "redwith a.txt A.Breaks\n").unwrap();
    let (a, at) = passed(&t, "A", "main", "a.txt");
    let (b, bt) = passed(&t, "B", &at, "b.txt");
    // A is red and goes back; its builder merges B and submits again.
    t.aiq_cfg(&["tick"]);
    assert_eq!(state(&t, &a), "ready");
    let gates = t.gate_calls().len();
    t.git(&["checkout", "-q", &format!("task/{a}")]);
    t.git(&["merge", "-q", "--no-ff", "--no-edit", &bt]);
    let both = t.git(&["rev-parse", "HEAD"]);
    t.git(&["checkout", "-q", "main"]);
    again(&t, &a, "A", &both);
    let o = t.aiq_cfg(&["tick"]);
    for (id, other) in [(&a, &b), (&b, &a)] {
        assert_eq!(row(&o, id)["state"], "waiting", "{}", o.stdout);
        let why = why(&o, id);
        assert!(
            why.contains(other.as_str()) && why.contains("carry each other's commits"),
            "{why}"
        );
    }
    assert_eq!(t.gate_calls().len(), gates);
    let srv = t.serve();
    let w = srv.json("/api/demo/waits");
    assert!(w.to_string().contains("carry each other's commits"), "{w}");
}

#[test]
fn a_lower_closed_without_landing_holds_the_upper() {
    let t = T::tenant("stackclosed");
    std::fs::write(t.ctl(), "redwith low.txt Low.Breaks\n").unwrap();
    let (low, low_tip) = passed(&t, "Low", "main", "low.txt");
    let (up, _) = passed(&t, "Up", &low_tip, "up.txt");
    t.aiq_cfg(&["tick"]);
    std::fs::write(t.ctl(), "").unwrap();
    let g = t.ait_ok(&["claim", &low, "--as", "w2"])["claim"]["generation"].to_string();
    #[rustfmt::skip]
    t.ait_ok(&["done", &low, "--summary", "by hand", "--ran", "opus, high", "--gen", &g, "--as", "w2", "--force"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &up)["state"], "waiting", "{}", o.stdout);
    assert!(
        why(&o, &up).contains("is marked done, but main does not have"),
        "{}",
        o.stdout
    );
}

#[test]
fn landing_an_upper_by_hand_names_the_lower_first() {
    let t = T::tenant("stackland");
    let (low, low_tip) = passed(&t, "Low", "main", "low.txt");
    let (up, _) = passed(&t, "Up", &low_tip, "up.txt");
    // The branches are known from a pass that gated nothing.
    std::fs::write(t.ctl(), "redwith low.txt Low.Breaks\n").unwrap();
    t.aiq_cfg(&["tick"]);
    let o = t.aiq_cfg(&["land-now", &up]);
    assert_ne!(o.code, 0);
    assert!(
        o.stdout.contains(&format!("NEXT: aiq land-now {low}"))
            || o.stdout.contains(&format!("\"aiq land-now {low}\"")),
        "{}",
        o.stdout
    );
}

#[test]
fn a_commit_its_issue_never_submitted_is_refused_at_submit() {
    let t = T::tenant("stackunsent");
    let low = t.ready("Low", "it works");
    let task = format!("task/{low}");
    t.git(&["checkout", "-qb", &task]);
    t.write("low.txt", "l");
    t.git(&["add", "-A"]);
    t.git(&["commit", "-qm", &format!("low\n\nIssue-ID: {low}")]);
    t.git(&["checkout", "-q", "main"]);
    let up = t.ready("Up", "it works");
    commit(&t, &up, Some(&task), "up.txt");
    let o = t.aiq_cfg(&["start", &up, "--as", "me-1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let g = o.json["generation"].as_str().unwrap();
    #[rustfmt::skip]
    t.ait_ok(&["criteria", &up, "--check", "1", "--evidence", "test:Up.Ok", "--gen", g, "--as", "me-1"]);
    let o = t.aiq_cfg(&["submit", &up, "--as", "me-1"]);
    assert_ne!(o.code, 0, "{}", o.stdout);
    assert!(
        o.stdout.contains(&format!("which {low} never submitted")),
        "{}",
        o.stdout
    );
}

#[test]
fn the_upper_is_reviewed_on_its_own_part() {
    let t = T::tenant("stackreview");
    t.with_engine("workers = 1\n");
    std::fs::write(t.dir.join("engine.ctl"), "verify verdict pass\n").unwrap();
    let (low, low_tip) = passed(&t, "Low", "main", "low.txt");
    let up = t.ready("Up", "it works");
    let tip = commit(&t, &up, Some(&low_tip), "up.txt");
    // Other work, copied from the lower: read in full.
    t.git(&["checkout", "-q", "-B", "copied", "main"]);
    t.git(&["cherry-pick", "-x", &low_tip]);
    let copy = t.ready("Copy", "it works");
    let copied = commit(&t, &copy, Some("copied"), "copy.txt");
    std::fs::write(t.ctl(), "redwith low.txt Low.Breaks\n").unwrap();
    t.submit(&up, &tip, &["test:Up.Ok"]);
    t.submit(&copy, &copied, &["test:Copy.Ok"]);
    t.tick_until(&[], |_| t.engine_calls().len() >= 2);
    let briefs: Vec<String> = t
        .engine_calls()
        .iter()
        .map(|c| {
            let rev = &c.split_whitespace().next().unwrap()["issue=".len()..];
            std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.1"))).unwrap()
        })
        .collect();
    let of = |f: &str| {
        let hit = briefs.iter().find(|b| b.contains(f));
        hit.unwrap_or_else(|| panic!("no brief shows {f}"))
    };
    let b = of("up.txt");
    assert!(!b.contains("low.txt"), "{b}");
    assert!(b.contains(&format!("lands before it: {low}")), "{b}");
    let b = of("copy.txt");
    assert!(b.contains("low.txt"), "{b}");
}

#[test]
fn a_lower_whose_proof_fails_after_the_gate_keeps_the_upper_off_main() {
    let t = T::tenant("stackproof");
    std::fs::write(t.ctl(), "nopass\npasskey Up.Ok\n").unwrap();
    let (low, low_tip) = passed(&t, "Low", "main", "low.txt");
    let (up, _) = passed(&t, "Up", &low_tip, "up.txt");
    let main = t.main_sha();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &low)["state"], "held", "{}", o.stdout);
    assert_eq!(t.main_sha(), main, "{}", o.stdout);
    let last = o.json["issues"].as_array().unwrap().iter().rev();
    let last = last.clone().find(|r| r["issue"] == up.as_str()).unwrap();
    assert_eq!(last["waits_for"], low.as_str(), "{}", o.stdout);
}

#[test]
fn an_allow_for_the_lower_is_enough_for_what_the_upper_carries() {
    let t = T::tenant("stackguard");
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}protected_paths = guard/\n")).unwrap();
    let (low, low_tip) = passed(&t, "Low", "main", "guard/low.txt");
    let (up, _) = passed(&t, "Up", &low_tip, "up.txt");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &low)["state"], "held", "{}", o.stdout);
    assert_eq!(row(&o, &up)["waits_for"], low.as_str(), "{}", o.stdout);
    assert_eq!(t.aiq_cfg(&["allow", &low]).code, 0);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &low)["state"], "published", "{}", o.stdout);
    assert_eq!(row(&o, &up)["state"], "published", "{}", o.stdout);
}

#[test]
fn the_check_before_review_does_not_blame_the_upper_for_the_lower() {
    let t = T::tenant("stackcheck");
    let exe = crate::common::testgate();
    let line = |f: &str| format!("\"{}\" \"{}\"", exe.display(), t.dir.join(f).display());
    t.with_engine(&format!(
        "workers = 1\npregate = {}\nrecheck = {}\n",
        line("check.ctl"),
        line("recheck.ctl")
    ));
    for f in ["check.ctl", "recheck.ctl"] {
        std::fs::write(t.dir.join(f), "redwith low.txt Low.Breaks\n").unwrap();
    }
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write up.txt x\nbuild commit\nbuild check test:Up.Ok\nverify verdict pass\n",
    )
    .unwrap();
    // The lower is submitted, then parked.
    let low = t.ready("Low", "it works");
    let low_tip = commit(&t, &low, Some("main"), "low.txt");
    let o = t.aiq_cfg(&["start", &low, "--as", "me-1"]);
    let g = o.json["generation"].as_str().unwrap();
    #[rustfmt::skip]
    t.ait_ok(&["criteria", &low, "--check", "1", "--evidence", "test:Low.Ok", "--gen", g, "--as", "me-1"]);
    let o = t.aiq_cfg(&["submit", &low, "--as", "me-1"]);
    assert_eq!(o.json["state"], "submitted", "{}", o.stdout);
    #[rustfmt::skip]
    t.ait_ok(&["state", &low, "blocked", "--reason", "a question", "--force"]);
    let up = t.ready("Up", "it works");
    t.git(&["branch", &format!("task/{up}"), &low_tip]);
    t.tick_until(&[], |_| !t.events(&up, "build", "prechecked").is_empty());
    let e = &t.events(&up, "build", "prechecked")[0];
    assert_eq!(e["result"], "undecided", "{e}");
    assert!(e["reason"].as_str().unwrap().contains("Low.Breaks"), "{e}");
}
