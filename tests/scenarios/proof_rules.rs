//! Every brief that writes or advises proof says what proof aiq accepts,
//! and aiq stops advice and criteria that its own proof rules refuse
//! before they cost builds.

use crate::common::{self, T};

#[test]
fn a_criterion_only_a_failing_test_proves_asks_before_building() {
    // An issue asked for a test that reproduces a bug; the test failed, so
    // the gate never passed it, and eight builds were refused (2026-12-19).
    let t = T::tenant("unprovable");
    t.with_engine("workers = 2\nneeds_you_max = 100\n");
    let bad = t.ready("Lost update", "A test reproduces the bug (it fails today)");
    let good = t.ready("Cart", "the cart adds tax");
    crate::workers::tick_starting_a_build(&t);
    let calls = t.engine_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let issue = t.issue(&bad);
    assert_eq!(issue["issue"]["state"], "blocked", "{issue}");
    let why = issue["issue"]["reason"].as_str().unwrap();
    assert!(
        why.contains("cannot be proven") && why.contains("reproduces the bug"),
        "{why}"
    );
    assert!(issue["claim"]["status"] != "live", "{issue}");
    // The build that did start reads the proof rules.
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{good}.1"))).unwrap();
    assert!(brief.contains("## What proof aiq accepts"), "{brief}");
}

#[test]
fn triage_advice_the_proof_rules_refuse_goes_to_the_owner() {
    // Triage told the builders to cite a file for a criterion that had to
    // keep a test; two more builds were refused before it blocked.
    let t = T::tenant("triageproof");
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    t.with_engine("needs_you_max = 100\ndecisions = DECISIONS.md\ntriage_jobs = on\n");
    t.write("DECISIONS.md", "- Colours come from the palette file.\n");
    t.git(&["add", "DECISIONS.md"]);
    t.git(&["commit", "-q", "-m", "owner decisions"]);
    std::fs::write(
        t.dir.join("engine.ctl"),
        "triage plan action: decided\ntriage plan why: a file proves it\n\
         triage plan rule: Colours come from the palette file.\n\
         triage plan answer: Cite criterion 1 as file:shade.txt\n",
    )
    .unwrap();
    let q = t.ready("Shade", "the shade is set");
    t.ait_ok(&["note", &q, "question: which proof?"]);
    // Criterion 1 cited a test that did not hold: it must keep a test.
    let project = t.aiq_cfg(&["status"]).json["project"]
        .as_str()
        .unwrap()
        .to_string();
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "INSERT INTO kv(project, key, value) VALUES (?1, ?2, '1')",
        rusqlite::params![project, format!("test_cited:{q}")],
    )
    .unwrap();
    let triage = |o: &common::Out| {
        o.json["workers"].as_array().and_then(|a| {
            a.iter()
                .find(|r| r["issue"] == q.as_str() && r["kind"] == "triage")
                .cloned()
        })
    };
    t.tick_until(&fast, |o| {
        triage(o).is_some_and(|r| r["state"] == "started")
    });
    // Paused, so nothing builds it whatever triage says.
    t.aiq_cfg(&["pause", "--reason", "triage scene"]);
    let o = t.tick_until(&fast, |o| triage(o).is_some_and(|r| r["state"] == "owner"));
    let r = triage(&o).unwrap();
    assert!(
        r["reason"]
            .as_str()
            .unwrap()
            .contains("triage advised proof the gate refuses"),
        "{r}"
    );
    let issue = t.issue(&q);
    assert_eq!(issue["issue"]["state"], "blocked", "{issue}");
    assert!(
        !issue["notes"].to_string().contains("file:shade.txt"),
        "{issue}"
    );
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{q}.1"))).unwrap();
    assert!(brief.contains("## What proof aiq accepts"), "{brief}");
}
