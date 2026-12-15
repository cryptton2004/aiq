//! Rework outcomes the owner sees as time from ready to main.

use crate::common::{self, T};

fn started(o: &common::Out, id: &str) -> bool {
    o.json["workers"].as_array().is_some_and(|w| {
        w.iter().any(|r| {
            r["issue"] == id
                && matches!(r["state"].as_str(), Some("started" | "rework" | "resumed"))
        })
    })
}

#[test]
fn a_refused_issue_goes_before_newer_work_after_its_claim_lapsed() {
    // In one week, 11 refused issues waited 4.6 to 66 hours for a slot
    // while 91 first builds of newer issues started ahead of them: rework
    // went first only while the builder's claim was live, and that lease
    // ran out while it waited (2026-12-15). Now a refusal back to ready
    // keeps its place whatever its claim, even before a higher-priority
    // issue that came ready later.
    let t = T::tenant("line");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write refused.txt r1\nbuild commit\nbuild check test:A.Works\n\
         verify verdict fail tests refused.txt:1 nothing runs it\n",
    )
    .unwrap();
    let a = t.ready("Refused", "it is refused once");
    t.tick_until(&[], |o| {
        o.json["workers"]
            .as_array()
            .is_some_and(|w| w.iter().any(|r| r["kind"] == "verify"))
    });
    // No slot while the review is read back: the refusal waits.
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), cfg.replace("workers = 1", "workers = 0")).unwrap();
    t.tick_until(&[], |_| {
        t.issue(&a)["issue"]["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("finish refused [review]"))
    });
    assert_eq!(t.issue(&a)["issue"]["state"], "ready");
    // Its builder's claim lapses while it waits, and newer, more urgent
    // work comes ready.
    let ks = format!("aiq-build-{a}");
    if t.issue(&a)["claim"]["session"] == ks.as_str() {
        t.ait_as(&ks, &["release", &a]);
    }
    assert!(t.issue(&a)["claim"]["session"].is_null());
    let b = t.ait_ok(&[
        "add",
        "APP",
        "Urgent",
        "--criteria",
        "it is new",
        "--priority",
        "P0",
    ])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.ait_ok(&["state", &b, "ready"]);
    // A slot frees: the refused issue starts, the newer one waits.
    std::fs::write(t.cfg(), cfg).unwrap();
    let o = t.tick_until(&[], |o| started(o, &a) || started(o, &b));
    assert!(started(&o, &a), "{}", o.stdout);
    assert!(!started(&o, &b), "{}", o.stdout);
}

#[test]
fn a_builder_is_asked_to_reread_the_outcome_before_it_finishes() {
    // Over half of one week's failed reviews were the builder's: a place
    // the outcome named left undone, or a test that could not fail
    // (2026-12-15). Every build brief asks for a reread of the outcome's
    // places and the evidence before the work is submitted.
    let t = T::tenant("reread");
    t.with_engine("workers = 1\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write reread.txt r\nbuild commit\nbuild check test:R.Works\n",
    )
    .unwrap();
    let a = t.ready("Reread", "it is read again");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] != "ready");
    let brief = std::fs::read_dir(&t.dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("engine.ctl.brief.")
        })
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .find(|b| b.starts_with(&format!("# Build {a}")))
        .expect("a build brief");
    assert!(
        brief.contains(
            "Before you finish, reread each place the outcome names and verify that the \
             evidence for each criterion shows the requested behaviour."
        ),
        "{brief}"
    );
}

/// Configures `check.labels`: red when the tree it runs on has label.txt.
fn labels_check(t: &T) -> String {
    let ctl = t.dir.join("check.ctl");
    std::fs::write(&ctl, "redif label.txt\n").unwrap();
    format!(
        "check.labels = \"{}\" \"{}\"\n",
        common::testgate().display(),
        ctl.display()
    )
}

#[test]
fn a_cited_check_that_fails_sends_the_work_back_before_any_review() {
    // A quarter of one week's failed reviews were sweeps no reader could
    // finish ("no label remains in these folders"), each round finding more
    // (2026-12-15). A criterion can cite a project check instead; aiq runs
    // it on the committed tip when the builder stops, and a red one goes
    // straight back, before a review is spent.
    let t = T::tenant("checkred");
    t.with_engine(&format!(
        "workers = 1\nneeds_you_max = 100\n{}",
        labels_check(&t)
    ));
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write label.txt left\nbuild commit\nbuild check check:labels\n",
    )
    .unwrap();
    let a = t.ready("Sweep", "no label is left");
    let o = t.tick_until(&[], |o| o.stdout.contains("check labels failed"));
    assert!(
        o.stdout
            .contains("it stopped before its criteria were proven: check labels failed"),
        "{}",
        o.stdout
    );
    assert!(
        !t.engine_calls().iter().any(|c| c.contains("verify")),
        "a review ran: {:?}",
        t.engine_calls()
    );
    assert!(t.issue(&a)["issue"]["state"] != "in_review");
}

#[test]
fn a_passed_check_is_named_in_the_review_brief() {
    // A criterion a project check proves is not judged again by reading the
    // whole tree: the reviewer is told the check passed on that change.
    let t = T::tenant("checkok");
    t.with_engine(&format!(
        "workers = 1\nneeds_you_max = 100\n{}",
        labels_check(&t)
    ));
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write clean.txt clean\nbuild commit\nbuild check check:labels\n\
         verify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Sweep", "no label is left");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let review = std::fs::read_dir(&t.dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("engine.ctl.brief.")
        })
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .find(|b| b.contains("## Proved by the project's checks"))
        .expect("a review brief naming the check");
    assert!(
        review.contains("- criterion 1: check `labels` passed on this change"),
        "{review}"
    );
}
