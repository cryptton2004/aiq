//! A build that waits on a command it left running in the background is
//! working, not stalled; it is stopped only once that wait is too long.

use crate::common::{Out, T};

/// A minute lasts 300 ms.
const FAST: [(&str, &str); 1] = [("AIQ_TEST_MINUTE_MS", "300")];

fn row(o: &Out, id: &str) -> (String, String) {
    let rows = o.json["workers"].as_array().cloned().unwrap_or_default();
    let r = rows.iter().find(|r| r["issue"] == id);
    let text = |k: &str| {
        r.and_then(|r| r[k].as_str())
            .unwrap_or_default()
            .to_string()
    };
    (text("state"), text("reason"))
}

#[test]
fn a_build_waiting_on_a_background_command_is_not_stopped_as_stalled() {
    let t = T::tenant("bgwait");
    t.with_engine("stall_minutes = 2\n");
    // Silent for 10 minutes while the command runs, then it ends.
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build background the pre-gate check\nbuild sleep 3\nbuild background\n\
         build write bg.txt x\nbuild commit\nbuild check test:Bg.Works\n",
    )
    .unwrap();
    let a = t.ready("Waits", "it works");
    let o = t.tick_until(&FAST, |o| {
        !matches!(row(o, &a).0.as_str(), "" | "started" | "building")
    });
    let (state, why) = row(&o, &a);
    assert_eq!(state, "submitted", "{why}: {}", o.stdout);
    let built = t.engine_calls();
    let builds = built.iter().filter(|c| c.contains("aiq-build-")).count();
    assert_eq!(builds, 1, "{built:?}");
}

#[test]
fn a_background_command_that_never_ends_still_stops_the_build() {
    let t = T::tenant("bghang");
    t.with_engine("stall_minutes = 2\nstall_tool_minutes = 6\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build background a server\non 1 build sleep 30\non 2 build exit 3\n",
    )
    .unwrap();
    let a = t.ready("Hangs", "it works");
    let o = t.tick_until(&FAST, |o| row(o, &a).0 == "resumed");
    let why = row(&o, &a).1;
    assert!(
        why.contains("no new output") && why.contains("with background work still running"),
        "{why}"
    );
}

#[test]
fn silence_after_the_background_command_ended_is_a_stall() {
    let t = T::tenant("bgdone");
    t.with_engine("stall_minutes = 2\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build background the pre-gate check\non 1 build background\n\
         on 1 build sleep 30\non 2 build exit 3\n",
    )
    .unwrap();
    let a = t.ready("Stuck", "it works");
    let o = t.tick_until(&FAST, |o| row(o, &a).0 == "resumed");
    let why = row(&o, &a).1;
    assert!(why.contains("no new output"), "{why}");
    assert!(!why.contains("still running"), "{why}");
}
