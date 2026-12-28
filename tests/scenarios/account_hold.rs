//! The engine refusing the account (its sign-in ended) is no issue's fault:
//! nothing is charged or blocked, one job at a time tests the account, the
//! owner is asked once, and every job goes on once the engine answers.

use crate::common::{self, T, agent};
use serde_json::Value;
use std::path::PathBuf;

/// A minute lasts 60 s here, so a test is never due by itself; with `FAST`
/// one is due every 1.5 s.
const FAST: [(&str, &str); 1] = [("AIQ_TEST_MINUTE_MS", "300")];

const WORKS: &str = "build write built.txt yes\nbuild commit\nbuild check test:Works\n\
                     verify verdict pass\n";

fn signed_out(t: &T) -> PathBuf {
    let f = t.dir.join("engine.ctl.signedout");
    std::fs::write(&f, "").unwrap();
    f
}

fn db(t: &T) -> rusqlite::Connection {
    rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap()
}

fn count(t: &T, sql: &str) -> i64 {
    db(t).query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Ticks at a minute's real length until no job runs and the next test is
/// minutes away. A worker started under `FAST` leaves one due at once.
fn held(t: &T) {
    t.tick_until(&[], |_| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let far = format!(
            "SELECT COUNT(*) FROM kv WHERE key = 'account_hold:claude:'
             AND json_extract(value, '$.next') > {}",
            now + 120_000
        );
        let busy = "SELECT COUNT(*) FROM jobs WHERE state IN ('starting', 'running')";
        count(t, busy) == 0 && count(t, &far) == 1
    });
}

fn account_items(t: &T) -> Vec<Value> {
    let o = t.aiq_cfg(&["status"]);
    let needs = o.json["needs_you"].as_array().cloned().unwrap_or_default();
    needs
        .into_iter()
        .filter(|n| n["kind"] == "account")
        .collect()
}

fn row<'a>(o: &'a common::Out, id: &str) -> &'a Value {
    o.json["workers"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or(&Value::Null)
}

#[test]
fn builds_wait_uncharged_while_signed_out_and_all_go_on_after_it() {
    let t = T::tenant("signedout");
    t.with_engine("workers = 2\nneeds_you_max = 1\nframe_when_idle = off\n");
    std::fs::write(t.dir.join("engine.ctl"), WORKS).unwrap();
    let off = signed_out(&t);
    let ids = [t.ready("One", "done"), t.ready("Two", "done")];
    let third = t.ready("Three", "done");
    // Every try is refused; six tests' time passes.
    t.tick_until(&FAST, |_| {
        count(
            &t,
            "SELECT COUNT(*) FROM jobs WHERE json_extract(data, '$.refused_by') = 'signin'",
        ) >= 5
    });
    for id in ids.iter().chain([&third]) {
        assert_ne!(t.issue(id)["issue"]["state"], "blocked", "{id}");
    }
    assert_eq!(
        count(&t, "SELECT COUNT(*) FROM jobs WHERE kind = 'triage'"),
        0
    );
    // One item, whatever the number of jobs, saying what to run.
    let items = account_items(&t);
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(
        items[0].to_string().contains("claude auth login"),
        "{items:?}"
    );
    // At a minute's real length no test is due: nothing starts, and the
    // idle row says why.
    held(&t);
    let jobs = "SELECT COUNT(*) FROM jobs WHERE kind != 'gate'";
    let before = count(&t, jobs);
    let o = t.aiq_cfg(&["tick"]);
    assert!(
        o.json["workers"].to_string().contains("signed out"),
        "{}",
        o.stdout
    );
    // `--now` passes the owner's own holds, not this one.
    t.aiq_cfg(&["delegate", &third, "--now"]);
    t.aiq_cfg(&["tick"]);
    assert_eq!(count(&t, jobs), before, "a job started while held");
    // Signed in again; `aiq resume` tests at once, and all of them land.
    std::fs::remove_file(off).unwrap();
    assert_eq!(t.aiq_cfg(&["resume"]).code, 0);
    t.tick_until(&[], |_| {
        ids.iter()
            .chain([&third])
            .all(|id| t.issue(id)["issue"]["state"] == "done")
    });
    assert!(account_items(&t).is_empty());
    // A refused try was no attempt: the first real run is attempt 1.
    let calls = t.engine_calls();
    assert!(calls.iter().all(|c| !c.contains("attempt=2")), "{calls:?}");
}

#[test]
fn only_one_job_tests_the_account_at_a_time() {
    let t = T::tenant("onetest");
    t.with_engine("workers = 4\nneeds_you_max = 100\nframe_when_idle = off\n");
    signed_out(&t);
    let first = t.ready("One", "done");
    t.tick_until(&[], |o| row(o, &first)["state"] == "paused");
    for n in ["Two", "Three", "Four"] {
        t.ready(n, "done");
    }
    let calls = t.engine_calls().len();
    // A test is due now: of the four builds that could start, one does.
    t.aiq_cfg(&["resume"]);
    t.aiq_cfg(&["tick"]);
    t.engine_calls_at_least(calls + 1);
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.engine_calls().len(), calls + 1, "{:?}", t.engine_calls());
}

#[test]
fn a_refused_review_is_put_back_and_runs_once_signed_in() {
    let t = T::tenant("signedoutreview");
    t.with_engine("workers = 1\nneeds_you_max = 100\nframe_when_idle = off\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!("{WORKS}build waitfile {}\n", t.dir.join("go").display()),
    )
    .unwrap();
    let a = t.ready("One", "done");
    crate::workers::tick_starting_a_build(&t);
    // The build is under way when the sign-in ends; its review is refused.
    let off = signed_out(&t);
    std::fs::write(t.dir.join("go"), "").unwrap();
    t.tick_until(&FAST, |_| {
        count(
            &t,
            "SELECT COUNT(*) FROM jobs WHERE kind = 'verify' AND state = 'interrupted'",
        ) >= 2
    });
    assert_ne!(t.issue(&a)["issue"]["state"], "blocked");
    let list = t.ait_ok(&["list", "--state", "blocked"]);
    assert_eq!(list["issues"].as_array().unwrap().len(), 0, "{list}");
    assert_eq!(account_items(&t).len(), 1);
    std::fs::remove_file(off).unwrap();
    t.aiq_cfg(&["resume"]);
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    assert!(account_items(&t).is_empty());
}

#[test]
fn a_refused_refine_leaves_no_half_merge_and_is_tried_again() {
    let t = T::tenant("signedoutrefine");
    t.with_engine("workers = 1\nneeds_you_max = 100\nframe_when_idle = off\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "refine write shared.txt from main and from A\nrefine say merged\n",
    )
    .unwrap();
    let off = signed_out(&t);
    let (a, _) = t.reviewed("A", &[("shared.txt", "from A\n")], &["test:A.Works"]);
    t.write("shared.txt", "from main\n");
    t.git(&["add", "shared.txt"]);
    t.git(&["commit", "-qm", "main changes shared.txt"]);
    t.tick_until(&[], |_| !t.events(&a, "refine", "refused").is_empty());
    // The change is still its submission: no refusal, no half merge left.
    assert_eq!(t.issue(&a)["issue"]["state"], "in_review");
    let wt = t.dir.join(format!("wt-task-{a}"));
    assert_eq!(t.git_in(&wt, &["status", "--porcelain"]), "");
    let calls = t.engine_calls().len();
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.engine_calls().len(), calls, "held");
    std::fs::remove_file(off).unwrap();
    t.aiq_cfg(&["resume"]);
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    assert_eq!(t.read("shared.txt"), "from main and from A\n");
}

#[test]
fn an_agent_pc_that_is_signed_out_is_named_and_does_not_hold_this_one() {
    let t = T::tenant("signedoutagent");
    t.with_engine("workers = 0\nneeds_you_max = 100\nframe_when_idle = off\n");
    std::fs::write(t.dir.join("engine.ctl"), "build sleep 20\n").unwrap();
    let off = signed_out(&t);
    agent::lan_certs(&t);
    let token = t.aiq(&["remote", "add", "laptop"]).json["token"]
        .as_str()
        .unwrap()
        .to_string();
    let srv = t.serve_with(&["--lan"]);
    let project = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let laptop = agent::Laptop::new(&t, &srv, &token);
    laptop.register(&project);
    let _agent = laptop.start_env(&[], &[]);
    agent::wait_for(|| {
        t.aiq(&["machines"]).json["machines"]
            .as_array()
            .is_some_and(|m| m.iter().any(|m| m["online"] == true))
    });
    let a = t.ready("One", "done");
    t.tick_until(&[], |o| row(o, &a)["state"] == "paused");
    let items = account_items(&t);
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(
        items[0].to_string().contains("the agent laptop"),
        "{items:?}"
    );
    // Its build waits for that agent, and nothing else goes there.
    let b = t.ready("Two", "done");
    let o = t.aiq_cfg(&["tick"]);
    assert!(
        row(&o, &a)["reason"]
            .as_str()
            .unwrap_or("")
            .contains("agent laptop"),
        "{}",
        o.stdout
    );
    let jobs = |on: &str| {
        count(
            &t,
            &format!(
                "SELECT COUNT(*) FROM jobs WHERE issue = '{b}' AND json_extract(data, '$.machine') {on}"
            ),
        )
    };
    assert_eq!(jobs("IS NULL") + jobs("IS NOT NULL"), 0, "{}", o.stdout);
    // This PC's own account is fine: given a slot, it builds.
    std::fs::remove_file(off).unwrap();
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), cfg.replace("workers = 0", "workers = 2")).unwrap();
    t.tick_until(&[], |_| jobs("IS NULL") > 0);
    assert_eq!(jobs("IS NOT NULL"), 0);
}

#[test]
fn a_review_retried_during_the_hold_never_reaches_the_engine() {
    let t = T::tenant("retryheld");
    t.with_engine("workers = 2\nneeds_you_max = 100\nframe_when_idle = off\n");
    let go = t.dir.join("go");
    let ctl = |verify: &str| {
        format!("build write built.txt yes\nbuild commit\nbuild check test:Works\n{verify}",)
    };
    // The first review ends with no verdict: aiq runs it once more.
    std::fs::write(
        t.dir.join("engine.ctl"),
        ctl(&format!("on 1 verify waitfile {}\n", go.display())),
    )
    .unwrap();
    let a = t.ready("One", "done");
    let verify = "SELECT COUNT(*) FROM jobs WHERE kind = 'verify'";
    // The review keeps running.
    let start = std::time::Instant::now();
    while count(&t, verify) == 0 {
        assert!(start.elapsed().as_secs() < 30, "no review started");
        crate::workers::tick_unread(&t);
    }
    t.engine_calls_at_least(2);
    let off = signed_out(&t);
    let b = t.ready("Two", "done");
    t.tick_until(&[], |o| row(o, &b)["state"] == "paused");
    let calls = t.engine_calls().len();
    std::fs::write(&go, "").unwrap();
    t.tick_until(&[], |_| {
        count(
            &t,
            "SELECT COUNT(*) FROM jobs WHERE kind = 'verify' AND state = 'interrupted'
             AND json_extract(data, '$.refused_by') = 'held'",
        ) == 1
    });
    assert_eq!(t.engine_calls().len(), calls, "the hold was passed");
    let blocked = t.ait_ok(&["list", "--state", "blocked"]);
    assert_eq!(blocked["issues"].as_array().unwrap().len(), 0, "{blocked}");
    // Back where it stood: its second run, still one stop from the owner.
    std::fs::write(t.dir.join("engine.ctl"), ctl("verify verdict pass\n")).unwrap();
    std::fs::remove_file(off).unwrap();
    t.aiq_cfg(&["resume"]);
    t.tick_until(&[], |_| {
        count(
            &t,
            "SELECT COUNT(*) FROM jobs WHERE kind = 'verify' AND state = 'ok' AND attempt = 2
             AND json_extract(data, '$.stops') = 1",
        ) == 1
    });
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
}

#[test]
fn two_engines_are_held_apart() {
    let t = T::tenant("twoengines");
    let spare = t.dir.join("spare.ctl");
    t.with_engine(&format!(
        "workers = 2\nneeds_you_max = 100\nframe_when_idle = off\ntier.light = spare:small\n\
         engine.spare = \"{}\" \"{}\" --model {{model}} --session-id {{session}}\n",
        common::testengine().display(),
        spare.display()
    ));
    // A limit whose reset is not known: the hold of the other engine.
    std::fs::write(&spare, "limit 1\n").unwrap();
    let off = signed_out(&t);
    t.ready("One", "done");
    let b = t.ready("Two", "done");
    t.ait_ok(&["edit", &b, "--agent", "light"]);
    let holds = "SELECT COUNT(*) FROM kv WHERE key LIKE 'account_hold:%'";
    t.tick_until(&[], |_| count(&t, holds) == 2);
    // The limit neither hides the sign-in nor asks the owner anything.
    let items = account_items(&t);
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(items[0].to_string().contains("claude is signed out"));
    // One engine's answer lifts its own hold alone.
    std::fs::write(&spare, "sleep 1\n").unwrap();
    t.aiq_cfg(&["resume"]);
    t.tick_until(&FAST, |_| count(&t, holds) == 1);
    assert_eq!(account_items(&t).len(), 1);
    std::fs::remove_file(off).unwrap();
    t.aiq_cfg(&["resume"]);
    t.tick_until(&FAST, |_| count(&t, holds) == 0);
}

#[test]
fn a_known_usage_limit_holds_a_delegation_now_too() {
    let t = T::tenant("limitnow");
    t.with_engine("workers = 2\nneeds_you_max = 100\nframe_when_idle = off\n");
    let resets = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    std::fs::write(t.dir.join("engine.ctl"), format!("limit {resets}\n")).unwrap();
    let a = t.ready("One", "done");
    t.tick_until(&[], |o| row(o, &a)["state"] == "paused");
    let b = t.ready("Two", "done");
    t.aiq_cfg(&["delegate", &b, "--now"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["state"], "queued", "{}", o.stdout);
    let on_b = format!("SELECT COUNT(*) FROM jobs WHERE issue = '{b}'");
    assert_eq!(count(&t, &on_b), 0);
}

#[test]
fn a_put_back_that_fails_is_tried_again_and_never_blocks_the_issue() {
    let t = T::tenant("putback");
    t.with_engine("workers = 1\nneeds_you_max = 100\nframe_when_idle = off\n");
    let off = signed_out(&t);
    let (a, _) = t.reviewed("A", &[("shared.txt", "from A\n")], &["test:A.Works"]);
    t.write("shared.txt", "from main\n");
    t.git(&["add", "shared.txt"]);
    t.git(&["commit", "-qm", "main changes shared.txt"]);
    t.aiq_cfg(&["tick"]);
    let refused = "SELECT COUNT(*) FROM jobs WHERE kind = 'refine' AND state = 'refused'";
    agent::wait_for(|| count(&t, refused) == 1);
    // Another git command holds the folder: the merge cannot be undone.
    let wt = t.dir.join(format!("wt-task-{a}"));
    let git = t.git_in(&wt, &["rev-parse", "--path-format=absolute", "--git-dir"]);
    let lock = PathBuf::from(git.trim()).join("index.lock");
    std::fs::write(&lock, "").unwrap();
    for _ in 0..4 {
        t.aiq_cfg(&["tick"]);
    }
    assert_eq!(count(&t, refused), 1);
    assert_eq!(t.issue(&a)["issue"]["state"], "in_review");
    std::fs::remove_file(&lock).unwrap();
    t.aiq_cfg(&["tick"]);
    assert_eq!(count(&t, refused), 0);
    assert_eq!(t.git_in(&wt, &["status", "--porcelain"]), "");
    drop(off);
}
