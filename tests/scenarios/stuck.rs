//! A build is stopped when it reads on and changes no file, or at a fixed
//! number of tokens, never for reading more than recent builds did.

use crate::common::T;

/// The build's engine calls and stop causes, once `id` landed.
fn landed(name: &str, cfg: &str, script: &str) -> (T, String, Vec<String>, Vec<String>) {
    let t = T::tenant(name);
    t.with_engine(&format!("workers = 1\nneeds_you_max = 100\n{cfg}"));
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!("{script}verify verdict pass\n"),
    )
    .unwrap();
    let id = t.ready("Door", "it opens");
    t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "done");
    let calls = t
        .engine_calls()
        .into_iter()
        .filter(|c| c.contains("session=aiq-build-"))
        .collect();
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let causes = db
        .prepare(
            "SELECT json_extract(data, '$.fail_cause') FROM jobs WHERE kind = 'build'
             AND json_extract(data, '$.fail_cause') IS NOT NULL ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    (t, id, calls, causes)
}

/// Builds that changed files all along were stopped for reading three times
/// the median of the builds before them.
#[test]
fn a_long_build_that_keeps_changing_files_finishes() {
    let (_, _, calls, causes) = landed(
        "longbuild",
        "",
        "build write a.txt x\nbuild usage 4500000\nbuild sleep 1\n\
         build write b.txt x\nbuild usage 4500000\nbuild sleep 1\n\
         build commit\nbuild check test:Door.Opens\n",
    );
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(causes.is_empty(), "{causes:?}");
}

#[test]
fn a_build_that_changes_nothing_is_told_once_then_stopped() {
    let (t, id, calls, causes) = landed(
        "standstill",
        "",
        "on 1 build usage 5500000\non 1 build sleep 30\n\
         on 2 build usage 5500000\non 2 build sleep 30\n\
         on 3 build write a.txt x\non 3 build commit\non 3 build check test:Door.Opens\n",
    );
    assert_eq!(calls.len(), 3, "{calls:?}");
    // Told in its own session, however large that has grown.
    let session = calls[0].split("--session-id ").nth(1).unwrap().trim();
    assert!(
        calls[1].contains(&format!("--resume {session}")),
        "{calls:?}"
    );
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{id}.2"))).unwrap();
    assert!(brief.contains("what blocks you"), "{brief}");
    assert!(!calls[2].contains("--resume"), "{calls:?}");
    assert_eq!(causes, ["stuck", "stuck"]);
    // Only the second one counts against the issue.
    let warned = t.events(&id, "build", "warned");
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0]["charged"].is_null(), "{warned:?}");
    let resumed = t.events(&id, "build", "resumed");
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!(resumed[0]["charged"], true, "{resumed:?}");
}

#[test]
fn a_build_waiting_for_its_background_tests_is_not_stuck() {
    let (_, _, calls, causes) = landed(
        "waiting",
        "",
        "build background the tests\nbuild usage 9000000\nbuild sleep 2\n\
         build write a.txt x\nbuild sleep 1\nbuild background\n\
         build commit\nbuild check test:Door.Opens\n",
    );
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(causes.is_empty(), "{causes:?}");
}

#[test]
fn stuck_tokens_zero_never_stops_a_build() {
    let (_, _, calls, causes) = landed(
        "stuckoff",
        "stuck_tokens = 0\n",
        "build usage 9000000\nbuild sleep 2\nbuild write a.txt x\nbuild commit\n\
         build check test:Door.Opens\n",
    );
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(causes.is_empty(), "{causes:?}");
}

/// The limit is the session's: carrying on after the warning does not
/// start the count again.
#[test]
fn a_build_told_it_is_stuck_still_stops_at_the_fixed_limit() {
    let (_, _, calls, causes) = landed(
        "fixedlimit",
        "",
        "on 1 build usage 8000000\non 1 build sleep 30\n\
         on 2 build write a.txt x\non 2 build usage 8000000\non 2 build sleep 30\n\
         on 3 build write b.txt x\non 3 build commit\non 3 build check test:Door.Opens\n",
    );
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[1].contains("--resume"), "{calls:?}");
    assert!(!calls[2].contains("--resume"), "{calls:?}");
    assert_eq!(causes, ["stuck", "ceiling"]);
}
