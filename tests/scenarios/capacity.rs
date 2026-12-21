//! The dashboard says the limit the scheduler applied: a machine-wide cap
//! below a project's `workers` shows as the binding limit, on the Bridge,
//! the Work queue and the settings page, never as another hold.

use crate::common::T;

#[test]
fn a_machine_cap_below_workers_is_shown_as_the_limit() {
    // Builders "2 / 4, idle: peak hours" with `--now` delegations queued,
    // while a forgotten machine-wide cap of 2 held them (2026-12-21).
    let t = T::tenant("capshown");
    t.with_engine("workers = 4\nframe_when_idle = off\npeak_hours = 00:00-24:00\n");
    let a = t.ready("First", "it works");
    let b = t.ready("Second", "it works too");
    assert_eq!(t.aiq(&["workers", "1"]).json["workers"], 1);
    // Another project's job holds the machine's one slot.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "INSERT INTO jobs(project, kind, issue, state, token, started, data)
         VALUES ('elsewhere', 'build', 'OTHER-1', 'running', 'x', 1, '{}')",
        [],
    )
    .unwrap();
    let o = t.aiq_cfg(&["delegate", &a, &b, "--now"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let o = t.aiq_cfg(&["tick"]);
    let rows = o.json["workers"].as_array().cloned().unwrap_or_default();
    for id in [&a, &b] {
        let r = rows
            .iter()
            .find(|r| r["issue"] == id.as_str() && r["state"] == "queued")
            .unwrap_or_else(|| panic!("{id}: {}", o.stdout));
        let why = r["reason"].as_str().unwrap_or_default();
        assert!(why.contains("the machine's 1 workers are busy"), "{why}");
    }
    assert!(t.engine_calls().is_empty(), "{:?}", t.engine_calls());

    let srv = t.serve();
    let p = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    // Bridge: the slots this project really has, and the cap as the limit.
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
    // Work: each queued delegation carries the tick's own reason.
    let work = srv.json(&format!("/api/{p}/work"));
    assert_eq!(work["workers"], 0, "{work}");
    for q in work["queue"].as_array().unwrap() {
        let why = q["reason"].as_str().unwrap_or_default();
        assert!(why.contains("the machine's 1 workers are busy"), "{q}");
    }
    // Settings: the cap is shown, with a warning, and can be changed there.
    let s = srv.json(&format!("/api/{p}/settings"));
    assert_eq!(s["machine_cap"], 1, "{s}");
    let warn = s["workers_warning"].as_str().unwrap_or_default();
    assert!(warn.contains("machine-wide cap is 1"), "{warn}");
    let (code, r) = srv.act(&p, r#"{"do":"machine_workers","value":"off"}"#);
    assert_eq!(code, 200, "{r}");
    assert!(r["machine_cap"].is_null(), "{r}");
    let s = srv.json(&format!("/api/{p}/settings"));
    assert!(s["workers_warning"].is_null(), "{s}");
    let n: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'setting' AND to_state = 'machine_workers'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(n >= 1, "no setting event for the machine cap");
    drop(srv);
    // With the cap off, `--now` passes the peak hours: both start.
    t.tick_until(&[], |_| t.engine_calls().len() >= 2);
}
