//! A gate's result counts only while the gate is the one that gave it: a
//! changed command or script outside the repository gates again, before
//! anything lands on the old word, and charges nobody.

use crate::common::{Out, T, testgate};
use std::path::Path;

fn line(ctl: &Path) -> String {
    format!("\"{}\" \"{}\"", testgate().display(), ctl.display())
}

/// A tenant with a holdout outside the repository, and `extra` lines.
fn tenant(name: &str, extra: &str) -> T {
    let t = T::tenant(name);
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    let h = t.dir.join("holdout.ctl");
    std::fs::write(&h, "").unwrap();
    std::fs::write(t.ctl(), "").unwrap();
    cfg.push_str(&format!("holdout = {}\n{extra}", line(&h)));
    std::fs::write(t.cfg(), cfg).unwrap();
    t
}

fn state(o: &Out, id: &str) -> String {
    o.json["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["issue"] == id && r["job"].is_null())
        .and_then(|r| r["state"].as_str())
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
        .to_string()
}

fn refusals(t: &T, id: &str) -> usize {
    t.events(id, "integrate", "refused").len()
}

/// The gate went green, then aiq stopped before it could publish.
fn green_then_killed(t: &T, file: &str) -> String {
    let (id, _) = t.reviewed("One", &[(file, "x\n")], &["test:One"]);
    let o = t.aiq_env(&["tick"], &[("AIQ_FAULT", "after_gate")]);
    assert_eq!(o.code, 9, "{}", o.stdout);
    id
}

#[test]
fn a_changed_holdout_outside_the_repository_gates_again() {
    let t = tenant("expireholdout", "");
    let id = green_then_killed(&t, "a.txt");
    // It would fail this change now; the old green said nothing of that.
    std::fs::write(t.dir.join("holdout.ctl"), "exit 1\nfail Hidden.Case\n").unwrap();
    let main = t.main_sha();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(t.gate_calls().len(), 2, "{}", o.stdout);
    assert_ne!(state(&o, &id), "published", "{}", o.stdout);
    assert_eq!(t.main_sha(), main);
}

/// Two issues gated together wait in the queue behind a local edit.
fn queued_batch(t: &T) -> (String, String) {
    let (a, _) = t.reviewed("One", &[("one.txt", "a\n")], &["test:One"]);
    let (b, _) = t.reviewed("Two", &[("two.txt", "b\n")], &["test:Two"]);
    t.write("one.txt", "in the way\n");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(state(&o, &a), "queued", "{}", o.stdout);
    assert_eq!(state(&o, &b), "queued", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 1, "one gate for both");
    std::fs::write(t.dir.join("holdout.ctl"), "say stricter\n").unwrap();
    std::fs::remove_file(t.repo.join("one.txt")).unwrap();
    (a, b)
}

#[test]
fn a_queued_batch_is_gated_again_after_the_gate_changed() {
    let t = tenant("expirebatch", "");
    let (a, b) = queued_batch(&t);
    let o = t.tick_until(&[], |_| {
        [&a, &b]
            .iter()
            .all(|i| t.issue(i)["issue"]["state"] == "done")
    });
    assert_eq!(t.gate_calls().len(), 2, "{}", o.stdout);
    assert_eq!(refusals(&t, &a) + refusals(&t, &b), 0, "charged to nobody");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let said: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'publish' AND to_state = 'gate-changed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(said, 1);
}

#[test]
fn what_the_owner_lands_by_hand_needs_no_new_gate() {
    let t = tenant("expirehand", "");
    let (a, b) = queued_batch(&t);
    let tip = t.git(&["for-each-ref", "--format=%(objectname)", "refs/aiq/queue/"]);
    let o = t.aiq_cfg(&["land", tip.trim()]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(t.main_sha(), tip.trim());
    t.tick_until(&[], |_| {
        [&a, &b]
            .iter()
            .all(|i| t.issue(i)["issue"]["state"] == "done")
    });
    assert_eq!(t.gate_calls().len(), 1);
}

/// `gate_fingerprint` only decides whether an earlier green is used again:
/// one that never says the same costs gates and stops nothing.
#[test]
fn a_fingerprint_that_always_changes_still_lands_work() {
    let t = tenant("expireprint", "");
    let says = t.dir.join("print.txt");
    std::fs::write(&says, "compiler 1\n").unwrap();
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "gate_fingerprint = \"{}\" --list \"{}\"\n",
        testgate().display(),
        says.display()
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
    let id = green_then_killed(&t, "a.txt");
    std::fs::write(&says, "compiler 2\n").unwrap();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(state(&o, &id), "published", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 2, "the old green was not used");
    // One that cannot answer blocks nothing either.
    std::fs::remove_file(&says).unwrap();
    let (b, _) = t.reviewed("Two", &[("b.txt", "b\n")], &["test:Two"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(state(&o, &b), "published", "{}", o.stdout);
}

#[test]
fn a_fingerprint_that_prints_nothing_vouches_for_no_green() {
    let t = tenant("expiresilent", "");
    let says = t.dir.join("print.txt");
    std::fs::write(&says, "\n").unwrap();
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "gate_fingerprint = \"{}\" --list \"{}\"\n",
        testgate().display(),
        says.display()
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
    let id = green_then_killed(&t, "a.txt");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(state(&o, &id), "published", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 2, "the old green was not used");
}

#[test]
fn a_green_used_again_checks_the_evidence_again() {
    let t = T::tenant("expireevidence");
    let e = t.dir.join("evidence.ctl");
    std::fs::write(&e, "").unwrap();
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!("evidence_check = {}\n", line(&e)));
    std::fs::write(t.cfg(), cfg).unwrap();
    let id = green_then_killed(&t, "a.txt");
    let calls = || {
        std::fs::read_to_string(t.dir.join("evidence.ctl.calls"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    let before = calls();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(state(&o, &id), "published", "{}", o.stdout);
    assert_eq!(calls(), before + 1);
    assert_eq!(t.gate_calls().len(), 1, "the gate itself is not run again");
}
