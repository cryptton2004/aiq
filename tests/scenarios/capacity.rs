//! The pages say the limit the scheduler applied, in its own words: a
//! machine-wide cap below a project's `workers` shows as the binding limit
//! on the Bridge, the Work queue and the settings page, never as another
//! hold, and a decision that no longer applies says the next tick decides.

use crate::common::{T, serve::Server};

/// A tenant with `workers = 4`, peak hours all day, a machine-wide cap of
/// 1 that another project's running job fills, and two `--now`
/// delegations; returns them after one tick.
fn capped(name: &str) -> (T, String, String) {
    let t = T::tenant(name);
    t.with_engine("workers = 4\nframe_when_idle = off\npeak_hours = 00:00-24:00\n");
    let a = t.ready("First", "it works");
    let b = t.ready("Second", "it works too");
    assert_eq!(t.aiq(&["workers", "1"]).json["workers"], 1);
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "INSERT INTO jobs(project, kind, issue, state, token, started, data)
         VALUES ('elsewhere', 'build', 'OTHER-1', 'running', 'x', 1, '{}')",
        [],
    )
    .unwrap();
    let o = t.aiq_cfg(&["delegate", &a, &b, "--now"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    (t, a, b)
}

fn project(srv: &Server) -> String {
    srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string()
}

fn events(t: &T, to: &str) -> i64 {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.query_row(
        "SELECT COUNT(*) FROM events WHERE kind = 'setting' AND to_state = ?1",
        [to],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn a_machine_cap_below_workers_is_shown_as_the_limit() {
    // Builders "2 / 4, idle: peak hours" with `--now` delegations queued,
    // while a forgotten machine-wide cap of 2 held them (2026-12-21).
    let (t, a, b) = capped("capshown");
    let o = t.aiq_cfg(&["tick"]);
    let rows = o.json["workers"].as_array().cloned().unwrap_or_default();
    let reason = |id: &str| {
        rows.iter()
            .find(|r| r["issue"] == id && r["state"] == "queued")
            .and_then(|r| r["reason"].as_str())
            .unwrap_or_else(|| panic!("{id}: {}", o.stdout))
            .to_string()
    };
    let said = "the machine's 1 workers are busy (1 in other projects)";
    assert_eq!(reason(&a), said);
    assert_eq!(reason(&b), said);
    assert!(t.engine_calls().is_empty(), "{:?}", t.engine_calls());

    let srv = t.serve();
    let p = project(&srv);
    let bridge = srv.json(&format!("/api/{p}/bridge"));
    let tile = bridge["tiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["label"] == "Builders")
        .cloned()
        .unwrap_or_else(|| panic!("{bridge}"));
    assert_eq!(tile["value"], "0 / 0", "{tile}");
    let note = tile["note"].as_str().unwrap_or_default();
    assert!(note.contains("machine-wide cap is 1"), "{note}");
    assert!(!note.contains("peak"), "{note}");
    // Work: each queued delegation carries the tick's own reason, as said.
    let work = srv.json(&format!("/api/{p}/work"));
    assert_eq!(work["workers"], 0, "{work}");
    assert_eq!(work["capacity"]["limit"], "machine", "{work}");
    let q = work["queue"].as_array().unwrap();
    assert_eq!(q.len(), 2, "{work}");
    for e in q {
        assert_eq!(e["reason"], reason(e["issue"].as_str().unwrap()), "{e}");
    }
}

#[test]
fn a_decision_that_no_longer_applies_says_the_next_tick_decides() {
    // The owner lifts the cap after a tick: the page must not go on
    // showing the tick's "busy" as if it were still true.
    let (t, _, _) = capped("capstale");
    t.aiq_cfg(&["tick"]);
    assert!(t.aiq(&["workers", "off"]).json["workers"].is_null());
    let srv = t.serve();
    let p = project(&srv);
    let work = srv.json(&format!("/api/{p}/work"));
    assert_eq!(work["workers"], 4, "{work}");
    for e in work["queue"].as_array().unwrap() {
        let why = e["reason"].as_str().unwrap_or_default();
        assert!(why.contains("the next scheduling tick decides"), "{e}");
        assert!(!why.contains("busy"), "{e}");
    }
    let idle = srv.json(&format!("/api/{p}/bridge_ait"))["idle"].clone();
    let idle = idle.as_str().unwrap_or_default();
    assert!(idle.starts_with("4 of 4 worker slot(s) idle"), "{idle}");
    assert!(idle.contains("the next scheduling tick decides"), "{idle}");
}

#[test]
fn the_machine_cap_is_shown_and_changed_on_project_settings() {
    let (t, _, _) = capped("capsettings");
    let srv = t.serve();
    let p = project(&srv);
    let s = srv.json(&format!("/api/{p}/settings"));
    assert_eq!(s["machine_cap"], 1, "{s}");
    let warn = s["workers_warning"].as_str().unwrap_or_default();
    assert!(warn.contains("machine-wide cap is 1"), "{warn}");
    // A forgotten cap is listed with the settings changed outside the file.
    let core = srv.json(&format!("/api/{p}/bridge_core"));
    assert!(
        core["settings_changed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["key"] == "machine-wide workers cap" && c["value"] == "1"),
        "{core}"
    );
    let before = events(&t, "machine_workers");
    let (code, r) = srv.act(&p, r#"{"do":"machine_workers","value":"off"}"#);
    assert_eq!(code, 200, "{r}");
    assert!(r["machine_cap"].is_null(), "{r}");
    // One new marker for the project whose dashboard changed it.
    assert_eq!(events(&t, "machine_workers"), before + 1);
    let s = srv.json(&format!("/api/{p}/settings"));
    assert!(s["workers_warning"].is_null(), "{s}");
    let (code, r) = srv.act(&p, r#"{"do":"machine_workers","value":"two"}"#);
    assert_ne!(code, 200, "{r}");
}

#[test]
fn now_delegations_start_in_peak_hours_once_the_cap_is_lifted() {
    let (t, a, b) = capped("caplifted");
    assert!(t.aiq(&["workers", "off"]).json["workers"].is_null());
    t.tick_until(&[], |_| t.engine_calls().len() >= 2);
    let calls = t.engine_calls().join("\n");
    assert!(calls.contains(&format!("issue={a} ")), "{calls}");
    assert!(calls.contains(&format!("issue={b} ")), "{calls}");
}
