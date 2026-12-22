//! A build that waits on a command it left running in the background is
//! working, not stalled; it is stopped only once that wait is too long.

use crate::common::{Out, T, agent};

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
    t.with_engine("stall_minutes = 5\n");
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

/// The engine left a command running that never ends, and would submit only
/// after 40 minutes: past the limits set here, within the default of 90.
const HANGS: &str = "on 1 build background a server\non 1 build sleep 12\n\
     on 1 build write bg.txt x\non 1 build commit\non 1 build check test:Bg.Works\n\
     on 2 build exit 3\n";

#[test]
fn a_background_command_that_never_ends_still_stops_the_build() {
    let t = T::tenant("bghang");
    t.with_engine("stall_minutes = 5\nstall_tool_minutes = 10\n");
    std::fs::write(t.dir.join("engine.ctl"), HANGS).unwrap();
    let a = t.ready("Hangs", "it works");
    let o = t.tick_until(&FAST, |o| {
        matches!(row(o, &a).0.as_str(), "resumed" | "submitted")
    });
    let (state, why) = row(&o, &a);
    assert_eq!(state, "resumed", "{why}");
    assert!(
        why.contains("no new output for 10 min")
            && why.contains("with background work still running"),
        "{why}"
    );
}

#[test]
fn silence_after_the_background_command_ended_is_a_stall() {
    let t = T::tenant("bgdone");
    t.with_engine("stall_minutes = 5\n");
    // The command outlasts the ordinary limit, then ends; the engine would
    // submit 40 minutes later.
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build background the pre-gate check\non 1 build sleep 3\non 1 build background\n\
         on 1 build sleep 12\non 1 build write bg.txt x\non 1 build commit\n\
         on 1 build check test:Bg.Works\non 2 build exit 3\n",
    )
    .unwrap();
    let a = t.ready("Stuck", "it works");
    let o = t.tick_until(&FAST, |o| {
        matches!(row(o, &a).0.as_str(), "resumed" | "submitted")
    });
    let (state, why) = row(&o, &a);
    assert_eq!(state, "resumed", "{why}");
    assert!(why.contains("no new output for 5 min"), "{why}");
    assert!(!why.contains("still running"), "{why}");
}

#[test]
fn asking_the_same_thing_while_a_background_command_runs_is_still_a_loop() {
    let t = T::tenant("bgpoll");
    t.with_engine("stall_minutes = 5\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build background the pre-gate check\non 1 build tool Bash git status\n\
         on 1 build tool Bash git status\non 1 build tool Bash git status\n\
         on 1 build sleep 12\non 2 build exit 3\n",
    )
    .unwrap();
    let a = t.ready("Polls", "it works");
    let o = t.tick_until(&FAST, |o| row(o, &a).0 == "resumed");
    let why = row(&o, &a).1;
    assert!(why.contains("the same Bash call 3 times"), "{why}");
}

#[test]
fn an_agent_pc_uses_its_own_limit_for_background_work() {
    let t = T::tenant("bgagent");
    t.with_engine("workers = 0\nstall_minutes = 5\n");
    std::fs::write(t.dir.join("engine.ctl"), HANGS).unwrap();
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
    let own = laptop.clone_dir().join("tools").join("aiq");
    std::fs::create_dir_all(&own).unwrap();
    let was = std::fs::read_to_string(own.join("default.cfg")).unwrap_or_default();
    std::fs::write(
        own.join("default.cfg"),
        format!("{was}\nstall_tool_minutes = 10\n"),
    )
    .unwrap();
    let _agent = laptop.start_env(&[], &FAST);
    agent::wait_for(|| {
        t.aiq(&["machines"]).json["machines"]
            .as_array()
            .is_some_and(|m| m.iter().any(|m| m["online"] == true))
    });
    let a = t.ready("Hangs", "it works");
    let o = t.tick_until(&FAST, |o| {
        matches!(row(o, &a).0.as_str(), "resumed" | "submitted")
    });
    let (state, why) = row(&o, &a);
    assert_eq!(state, "resumed", "{why}");
    assert!(why.contains("no new output for 10 min"), "{why}");
}
