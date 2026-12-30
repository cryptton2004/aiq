//! A handoff as proof: the reviewer sees it only when the proof names it.

use crate::common::{Out, T};

/// `id` built by session me-1, with `proof` for its one criterion.
fn built(t: &T, id: &str, proof: &str) {
    let o = t.aiq_cfg(&["start", id, "--as", "me-1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let g = o.json["generation"].as_str().unwrap();
    let dir = std::path::PathBuf::from(o.json["dir"].as_str().unwrap());
    std::fs::write(dir.join("s.txt"), "s").unwrap();
    t.git_in(&dir, &["add", "s.txt"]);
    t.git_in(&dir, &["commit", "-qm", "s"]);
    #[rustfmt::skip]
    t.ait_ok(&["criteria", id, "--check", "1", "--evidence", proof, "--gen", g, "--as", "me-1"]);
}

fn submit(t: &T, id: &str) -> Out {
    t.aiq_cfg(&["submit", id, "--as", "me-1"])
}

fn engine(t: &T) {
    t.with_engine("workers = 1\n");
    std::fs::write(t.dir.join("engine.ctl"), "verify verdict pass\n").unwrap();
}

/// The brief of the first review an engine read.
fn brief(t: &T) -> String {
    let calls = t.engine_calls();
    let rev = &calls[0].split_whitespace().next().unwrap()["issue=".len()..];
    std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.1"))).unwrap()
}

#[test]
fn the_reviewer_reads_the_handoff_the_proof_names_as_it_was_submitted() {
    let t = T::tenant("claimshown");
    engine(&t);
    let id = t.ready("Story", "the owner can see what was tried");
    built(&t, &id, "review: the runs in the handoff");
    t.ait_ok(&["note", &id, "a private thought", "--as", "me-1"]);
    t.ait_ok(&["handoff", &id, "tried: blue, green", "--as", "me-1"]);
    let o = submit(&t, &id);
    assert_eq!(o.json["state"], "submitted", "{}", o.stdout);
    #[rustfmt::skip]
    t.ait_ok(&["handoff", &id, "written after the submission", "--as", "me-1", "--force"]);
    t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "done");
    let b = brief(&t);
    assert!(b.contains("> tried: blue, green"), "{b}");
    assert!(b.contains("the builder's own claim, not a fact"), "{b}");
    assert!(!b.contains("written after the submission"), "{b}");
    assert!(!b.contains("a private thought"), "{b}");
}

#[test]
fn a_handoff_no_proof_names_stays_hidden() {
    let t = T::tenant("claimhidden");
    engine(&t);
    let id = t.ready("Story", "it reads well");
    built(&t, &id, "review: the wording");
    t.ait_ok(&["handoff", &id, "tried: blue, green", "--as", "me-1"]);
    submit(&t, &id);
    t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "done");
    assert!(!brief(&t).contains("blue"));
}

#[test]
fn a_proof_that_names_a_missing_handoff_is_refused_at_submit() {
    let t = T::tenant("claimmissing");
    let id = t.ready("Story", "the owner can see what was tried");
    built(&t, &id, "review: handoff");
    let o = submit(&t, &id);
    assert_eq!(o.code, 4, "{}", o.stdout);
    assert!(
        o.stdout.contains("criterion 1 names a handoff"),
        "{}",
        o.stdout
    );
    assert_eq!(t.issue(&id)["issue"]["state"], "ready");
    t.ait_ok(&["handoff", &id, "tried: blue, green", "--as", "me-1"]);
    let o = submit(&t, &id);
    assert_eq!(o.json["state"], "submitted", "{}", o.stdout);
}
