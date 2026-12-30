//! A review that has not started says why, in the scheduler's own words.

use crate::common::T;

/// An issue in review whose review child nobody started, opened an hour
/// ago; returns the issue and the review.
fn waiting(t: &T) -> (String, String) {
    let id = t.ready("Story", "it works");
    t.git(&["branch", &format!("task/{id}"), "main"]);
    let sha = t.main_sha();
    t.submit(&id, &sha, &["test:S.Works"]);
    let rev = t.ait_ok(&[
        "add",
        "APP",
        "Review it",
        "--type",
        "review",
        "--parent",
        &id,
    ])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let db = t.repo.join(".git").join("ait").join("tracker.db");
    rusqlite::Connection::open(db)
        .unwrap()
        .execute(
            "UPDATE issues SET created_at = created_at - 3600000 WHERE type = 'review'",
            [],
        )
        .unwrap();
    (id, rev)
}

#[test]
fn a_review_with_nothing_to_read_leaves_its_slot_to_the_next() {
    // The first review's issue has no `submitted` note, so it cannot start;
    // with one slot, the second one does.
    let t = T::tenant("reviewidle");
    t.with_engine("workers = 1\n");
    std::fs::write(t.dir.join("engine.ctl"), "verify sleep 5\n").unwrap();
    let bare = t.ready("Bare", "it works");
    t.ait_ok(&["claim", &bare, "--as", "w1"]);
    t.ait_ok(&["state", &bare, "in_review", "--as", "w1", "--force"]);
    t.ait_ok(&[
        "add",
        "APP",
        "Review it",
        "--type",
        "review",
        "--parent",
        &bare,
    ]);
    let (_, rev) = waiting(&t);
    let o = t.aiq_cfg(&["tick"]);
    let started = o.json["workers"].as_array().is_some_and(|w| {
        w.iter()
            .any(|r| r["issue"] == rev.as_str() && r["state"] == "started")
    });
    assert!(started, "{}", o.stdout);
}

/// The Bridge's stall line and the Work page's text for `rev`.
fn shown(t: &T, rev: &str) -> (String, String) {
    let stalled = t.aiq_cfg(&["status"]).json["stalled"].to_string();
    let srv = t.serve();
    let p = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let work = srv.json(&format!("/api/{p}/work"));
    let will = work["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == rev)
        .unwrap_or_else(|| panic!("{work}"))["will"]
        .as_str()
        .unwrap()
        .to_string();
    (stalled, will)
}

#[test]
fn a_review_whose_start_fails_shows_the_error() {
    // Reviews sat unclaimed for up to 20 hours; aiq logged the same start
    // error every two minutes, and the page said only "no reviewer started
    // it" (2026-12-20).
    let t = T::tenant("reviewerr");
    t.with_engine("workers = 1\ntier.deep = opus:medium\n");
    let (_, rev) = waiting(&t);
    t.aiq_cfg(&["tick"]);
    let (stalled, will) = shown(&t, &rev);
    for text in [&stalled, &will] {
        assert!(text.contains("engine.opus is not set"), "{text}");
    }
    assert!(stalled.contains("no reviewer started it"), "{stalled}");
}

#[test]
fn a_held_review_shows_what_holds_it() {
    let t = T::tenant("reviewheld");
    t.with_engine("workers = 1\n");
    let (_, rev) = waiting(&t);
    t.aiq_cfg(&["pause", "--reason", "moving house"]);
    t.aiq_cfg(&["tick"]);
    let (stalled, will) = shown(&t, &rev);
    for text in [&stalled, &will] {
        assert!(text.contains("moving house"), "{text}");
    }
}
