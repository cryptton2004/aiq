//! A review belongs to one submission: an older one is dropped, never
//! judged by, and a gated merge lands only what was reviewed.

use crate::common::T;

/// `id` built (or changed again) by session me-1 through aiq, with `text`
/// as its file (`None`: the commit it has), then submitted. Returns the
/// review of this submission.
fn submit(t: &T, id: &str, text: Option<&str>) -> String {
    if t.issue(id)["issue"]["state"] != "ready" {
        t.ait_ok(&["reopen", id, "--reason", "one more change"]);
    }
    let o = t.aiq_cfg(&["start", id, "--as", "me-1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let g = o.json["generation"].as_str().unwrap();
    if let Some(text) = text {
        let dir = std::path::PathBuf::from(o.json["dir"].as_str().unwrap());
        std::fs::write(dir.join("s.txt"), text).unwrap();
        t.git_in(&dir, &["add", "s.txt"]);
        t.git_in(&dir, &["commit", "-qm", text]);
    }
    #[rustfmt::skip]
    t.ait_ok(&["criteria", id, "--check", "1", "--evidence", "test:S.Works", "--gen", g, "--as", "me-1"]);
    let o = t.aiq_cfg(&["submit", id, "--as", "me-1"]);
    assert_eq!(o.json["state"], "submitted", "{}", o.stdout);
    o.json["review"].as_str().unwrap().to_string()
}

fn state(t: &T, id: &str) -> String {
    t.issue(id)["issue"]["state"].as_str().unwrap().to_string()
}

fn engine(t: &T, script: &str) {
    t.with_engine("workers = 1\n");
    std::fs::write(t.dir.join("engine.ctl"), script).unwrap();
}

/// The reviews an engine ran, in order.
fn reviewed(t: &T) -> Vec<String> {
    let id = |c: &String| c.split_whitespace().next().unwrap()["issue=".len()..].to_string();
    t.engine_calls().iter().map(id).collect()
}

fn refusals(t: &T, id: &str) -> usize {
    t.events(id, "integrate", "refused").len()
}

/// Two in nine reviews read a commit that another review had passed.
#[test]
fn a_second_submission_leaves_one_review_to_run() {
    let t = T::tenant("subtwice");
    engine(&t, "verify verdict pass\n");
    let id = t.ready("Story", "it works");
    let first = submit(&t, &id, Some("one"));
    let second = submit(&t, &id, Some("two"));
    assert_ne!(first, second);
    t.tick_until(&[], |_| state(&t, &id) == "done");
    assert_eq!(reviewed(&t), [second]);
    let old = t.issue(&first);
    assert_eq!(old["issue"]["state"], "dropped", "{old}");
    assert!(
        old["issue"]["reason"]
            .as_str()
            .unwrap()
            .starts_with("superseded by the submission"),
        "{old}"
    );
    assert_eq!(t.read("s.txt"), "two");
}

#[test]
fn the_same_commit_submitted_again_needs_its_own_pass() {
    let t = T::tenant("subsame");
    engine(&t, "verify verdict pass\n");
    let id = t.ready("Story", "it works");
    let first = submit(&t, &id, Some("one"));
    t.tick_until(&[], |_| state(&t, &first) == "done");
    let second = submit(&t, &id, None);
    assert_ne!(first, second);
    t.tick_until(&[], |_| state(&t, &id) == "done");
    assert_eq!(reviewed(&t), [first, second]);
}

#[test]
fn a_reviewer_on_the_old_commit_does_not_judge_the_new_one() {
    let t = T::tenant("subrunning");
    let id = t.ready("Story", "it works");
    engine(&t, "");
    let first = submit(&t, &id, Some("one"));
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "for {first} verify verdict lines verdict: fail ;; summary: wrong ;; \
             finding: correctness | s.txt:1 | it is one ;; \
             followup: s.txt:1 | rename it later\n\
             for {first} verify sleep 60\nverify verdict pass\n"
        ),
    )
    .unwrap();
    crate::workers::tick_unread(&t);
    t.engine_calls_at_least(1);
    // The verdict is there before the reviewer is stopped.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let second = submit(&t, &id, Some("two"));
    t.tick_until(&[], |_| state(&t, &id) == "done");
    assert_eq!(reviewed(&t), [first.clone(), second]);
    assert_eq!(state(&t, &first), "dropped");
    assert_eq!(refusals(&t, &id), 0);
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let (job, cause): (String, String) = db
        .query_row(
            "SELECT state, json_extract(data, '$.fail_cause') FROM jobs WHERE issue = ?1",
            [&first],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (job.as_str(), cause.as_str()),
        ("interrupted", "superseded")
    );
    let kept = t.events(&id, "review", "point");
    assert_eq!(kept.len(), 1, "its remark is kept: {kept:?}");
}

#[test]
fn a_review_a_person_added_is_never_dropped_and_must_pass() {
    let t = T::tenant("subperson");
    engine(&t, "verify verdict pass\n");
    let id = t.ready("Story", "it works");
    submit(&t, &id, Some("one"));
    #[rustfmt::skip]
    let mine = t.ait_ok(&["add", "APP", "I want to look", "--type", "review", "--parent", &id])
        ["issue"]["id"].as_str().unwrap().to_string();
    t.ait_ok(&["claim", &mine, "--as", "r1"]);
    let second = submit(&t, &id, Some("two"));
    t.tick_until(&[], |_| state(&t, &second) == "done");
    let o = t.aiq_cfg(&["tick"]);
    assert!(
        o.stdout.contains(&format!("open reviews: {mine}")),
        "{}",
        o.stdout
    );
    assert_ne!(state(&t, &mine), "dropped");
    assert_eq!(state(&t, &id), "in_review");
    #[rustfmt::skip]
    t.ait_ok(&["done", &mine, "--summary", "fine", "--gen", "1", "--ran", "me", "--as", "r1"]);
    t.tick_until(&[], |_| state(&t, &id) == "done");
}

#[test]
fn a_crash_while_a_review_is_added_heals() {
    let t = T::tenant("subcrash");
    engine(&t, "verify verdict pass\n");
    let id = t.ready("Story", "it works");
    submit(&t, &id, Some("one"));
    t.ait_ok(&["reopen", &id, "--reason", "one more change"]);
    let o = t.aiq_cfg(&["start", &id, "--as", "me-1"]);
    let dir = std::path::PathBuf::from(o.json["dir"].as_str().unwrap());
    std::fs::write(dir.join("s.txt"), "two").unwrap();
    t.git_in(&dir, &["commit", "-qam", "two"]);
    let c = t.cfg().to_string_lossy().to_string();
    let o = t.aiq_env(
        &["submit", &id, "--as", "me-1", "--config", &c],
        &[("AIQ_FAULT", "before_review_record")],
    );
    assert_eq!(o.code, 9, "{}", o.stdout);
    // The review nobody recorded runs as a person's would; the submission
    // still gets its own, and the older one's is dropped.
    t.tick_until(&[], |_| state(&t, &id) == "done");
    assert_eq!(reviewed(&t).len(), 2, "{:?}", reviewed(&t));
    assert_eq!(t.read("s.txt"), "two");
}

#[test]
fn a_gated_merge_does_not_land_once_its_issue_is_submitted_again() {
    let t = T::tenant("subqueued");
    engine(&t, "verify verdict pass\n");
    let id = t.ready("Story", "it works");
    submit(&t, &id, Some("one"));
    // The owner's own file of that name holds the merge in the queue.
    t.write("s.txt", "mine");
    let queued = |o: &crate::common::Out| {
        o.json["issues"].as_array().is_some_and(|a| {
            a.iter()
                .any(|r| r["issue"] == id.as_str() && r["state"] == "queued")
        })
    };
    t.tick_until(&[], queued);
    let before = t.main_sha();
    let second = submit(&t, &id, Some("two"));
    std::fs::remove_file(t.path("s.txt")).unwrap();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.json["results"][0]["state"], "dropped", "{}", o.stdout);
    assert_eq!(
        o.json["results"][0]["cause"], "submission-changed",
        "{}",
        o.stdout
    );
    assert_eq!(t.main_sha(), before, "the first submission did not land");
    t.tick_until(&[], |_| state(&t, &id) == "done");
    assert_eq!(state(&t, &second), "done");
    assert_eq!(t.read("s.txt"), "two");
}

#[test]
fn a_merge_an_older_aiq_queued_does_not_land_for_a_replaced_submission() {
    let t = T::tenant("subolder");
    engine(&t, "verify verdict pass\n");
    let id = t.ready("Story", "it works");
    submit(&t, &id, Some("one"));
    t.write("s.txt", "mine");
    t.tick_until(&[], |o| {
        o.json["issues"].as_array().is_some_and(|a| {
            a.iter()
                .any(|r| r["issue"] == id.as_str() && r["state"] == "queued")
        })
    });
    // It kept no record of what a queued merge is for.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let n = db
        .execute("DELETE FROM kv WHERE key LIKE 'queued:%'", [])
        .unwrap();
    assert_eq!(n, 1);
    let before = t.main_sha();
    submit(&t, &id, Some("two"));
    std::fs::remove_file(t.path("s.txt")).unwrap();
    let o = t.aiq_cfg(&["tick"]);
    let r = &o.json["results"][0];
    assert_eq!(r["state"], "dropped", "{}", o.stdout);
    assert_eq!(r["cause"], "submission-changed", "{}", o.stdout);
    assert_eq!(t.main_sha(), before);
}
