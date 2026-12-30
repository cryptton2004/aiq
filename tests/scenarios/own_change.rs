//! What a branch changes on main, when it merged main and another branch
//! that landed since: main's own work is never counted as the branch's.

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

fn commit(t: &T, file: &str, text: &str) {
    t.write(file, text);
    t.git(&["add", "-A"]);
    t.git(&["commit", "-qm", &format!("write {file}")]);
}

/// Main and `task/<id>` with two equally good common ancestors: the branch
/// merged a sibling (which edits a protected script) and main; then the
/// sibling landed. `on_top` is what the branch itself writes. Returns the
/// branch's tip.
fn crossed(t: &T, id: &str, on_top: &[(&str, &str)], sibling_lands: bool) -> String {
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}protected_paths = guard/\n")).unwrap();
    commit(t, "guard/check.txt", "one\n");
    t.git(&["checkout", "-qb", "sibling"]);
    commit(t, "guard/check.txt", "one\ntwo\n");
    t.git(&["checkout", "-q", "main"]);
    // Of two equal ancestors git takes the newest first: main's, so the
    // sibling's work would look like the branch's.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    commit(t, "other.txt", "main's\n");
    let task = format!("task/{id}");
    t.git(&["checkout", "-qb", &task, "sibling"]);
    t.git(&["merge", "-q", "--no-edit", "main"]);
    for (f, text) in on_top {
        commit(t, f, text);
    }
    let tip = t.git(&["rev-parse", "HEAD"]);
    t.git(&["checkout", "-q", "main"]);
    if sibling_lands {
        t.git(&["merge", "-q", "--no-ff", "--no-edit", "sibling"]);
        let all = t.git(&["merge-base", "--all", "main", &tip]);
        assert_eq!(all.lines().count(), 2, "two common ancestors");
        let plain = t.git(&["diff", "--name-only", &format!("main...{tip}")]);
        assert!(plain.contains("guard/check.txt"), "{plain}");
    }
    tip
}

fn submitted(t: &T, id: &str, tip: &str) {
    t.submit(id, tip, &["test:S.Works"]);
    t.review_passes(id);
}

#[test]
fn a_protected_change_main_already_has_does_not_hold_the_branch() {
    let t = T::tenant("ownchange");
    let id = t.ready("Story", "it works");
    let tip = crossed(&t, &id, &[("mine.txt", "m\n")], true);
    submitted(&t, &id, &tip);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["state"], "published", "{}", o.stdout);
}

#[test]
fn its_own_protected_change_still_waits_and_an_allow_covers_that_only() {
    let t = T::tenant("ownguard");
    let id = t.ready("Story", "it works");
    let tip = crossed(&t, &id, &[("guard/mine.txt", "m\n")], true);
    submitted(&t, &id, &tip);
    let o = t.aiq_cfg(&["tick"]);
    let why = row(&o, &id)["reason"].to_string();
    assert_eq!(row(&o, &id)["state"], "held", "{}", o.stdout);
    assert!(why.contains("guard/mine.txt"), "{why}");
    assert!(!why.contains("guard/check.txt"), "{why}");
    assert_eq!(t.aiq_cfg(&["allow", &id]).code, 0);
    // Main moves on, and the allow still covers the same change.
    commit(&t, "later.txt", "l\n");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["state"], "published", "{}", o.stdout);
}

#[test]
fn a_siblings_protected_change_that_has_not_landed_still_waits() {
    let t = T::tenant("ownsibling");
    let id = t.ready("Story", "it works");
    let tip = crossed(&t, &id, &[("mine.txt", "m\n")], false);
    submitted(&t, &id, &tip);
    let o = t.aiq_cfg(&["tick"]);
    let why = row(&o, &id)["reason"].to_string();
    assert!(why.contains("guard/check.txt"), "{}", o.stdout);
}

/// The owner allowed the sibling's protected change with the branch's own;
/// then the sibling landed, and only the branch's is left.
#[test]
fn an_allow_holds_when_main_gets_a_part_of_what_was_allowed() {
    let t = T::tenant("ownpart");
    let id = t.ready("Story", "it works");
    let tip = crossed(&t, &id, &[("guard/mine.txt", "m\n")], false);
    submitted(&t, &id, &tip);
    assert_eq!(t.aiq_cfg(&["allow", &id]).code, 0);
    t.git(&["merge", "-q", "--no-ff", "--no-edit", "sibling"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["state"], "published", "{}", o.stdout);
}

#[test]
fn an_allow_never_covers_a_protected_line_it_was_not_given_for() {
    let t = T::tenant("ownmore");
    let id = t.ready("Story", "it works");
    let tip = crossed(&t, &id, &[("guard/mine.txt", "m\n")], true);
    assert_eq!(t.aiq_cfg(&["allow", &id]).code, 0);
    let task = format!("task/{id}");
    t.git(&["checkout", "-q", &task]);
    commit(&t, "guard/mine.txt", "m\nmore\n");
    let more = t.git(&["rev-parse", "HEAD"]);
    t.git(&["checkout", "-q", "main"]);
    assert_ne!(tip, more);
    submitted(&t, &id, &more);
    let o = t.aiq_cfg(&["tick"]);
    let why = row(&o, &id)["reason"].to_string();
    assert!(
        why.contains("it changed since you allowed it"),
        "{}",
        o.stdout
    );
}

#[test]
fn the_reviewer_reads_only_what_the_branch_wrote() {
    let t = T::tenant("ownreview");
    // The first reviewer leaves no verdict, so a second round reads the
    // same change.
    t.with_engine("workers = 1\n");
    std::fs::write(t.dir.join("engine.ctl"), "on 2 verify verdict pass\n").unwrap();
    let id = t.ready("Story", "it works");
    let tip = crossed(&t, &id, &[("mine.txt", "m\n")], true);
    t.submit(&id, &tip, &["test:S.Works"]);
    let brief = |rev: &str, n: u32| {
        std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.{n}"))).unwrap()
    };
    t.tick_until(&[], |_| !t.engine_calls().is_empty());
    // Git's cleaning between the rounds leaves the base there.
    t.git(&["reflog", "expire", "--expire=now", "--all"]);
    t.git(&["gc", "-q", "--prune=now"]);
    t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "done");
    let calls = t.engine_calls();
    let rev = calls[0].split_whitespace().next().unwrap()["issue=".len()..].to_string();
    let base = |b: &str| {
        let (_, b) = b.split_once("Its base on main is `").unwrap();
        b.split('`').next().unwrap().to_string()
    };
    for n in [1, 2] {
        let b = brief(&rev, n);
        assert!(b.contains("mine.txt"), "{b}");
        assert!(
            !b.contains("guard/check.txt") && !b.contains("other.txt"),
            "{b}"
        );
    }
    assert_eq!(base(&brief(&rev, 1)), base(&brief(&rev, 2)));
    // Let go once the issue is closed.
    t.tick_until(&[], |_| {
        t.git(&["for-each-ref", "refs/aiq/base/"]).is_empty()
    });
}
