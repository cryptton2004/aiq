//! A project's tracker that does not answer, or has nothing to do, costs
//! the other projects nothing: a timed-out tracker is backed off, and an
//! idle project is not scheduled on every tick.

use crate::common::{self, T};

/// Points the tenant's config at slowait (the real ait behind it).
fn slow_tenant(name: &str) -> T {
    let t = T::tenant(name);
    let cfg: String = std::fs::read_to_string(t.cfg())
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("ait ="))
        .map(|l| format!("{l}\n"))
        .collect();
    let slow = format!("ait = \"{}\"\n", common::slowait().display());
    std::fs::write(t.cfg(), slow + &cfg).unwrap();
    t
}

fn env(t: &T) -> Vec<(&'static str, String)> {
    vec![
        ("SLOWAIT_REAL", common::ait_exe()),
        (
            "SLOWAIT_FLAG",
            t.dir.join("ait.slow").to_string_lossy().to_string(),
        ),
        (
            "SLOWAIT_LOG",
            t.dir.join("ait.calls").to_string_lossy().to_string(),
        ),
        ("AIQ_TEST_AIT_ROUTINE_MS", "1500".to_string()),
    ]
}

fn tick(t: &T) -> common::Out {
    let e = env(t);
    let e: Vec<(&str, &str)> = e.iter().map(|(k, v)| (*k, v.as_str())).collect();
    t.aiq_env(&["tick"], &e)
}

#[test]
fn a_tracker_that_times_out_is_backed_off_and_shown_on_waits_on_me() {
    // One project's ait hung up to 120 s on every call while it held the
    // shared dispatch lock, and the other projects' ticks stalled
    // (2026-12-16). After a timeout, its tracker is not asked again for a
    // while: its passes are skipped at once, and Waits on me says so.
    let t = slow_tenant("backoff");
    let (id, _) = t.reviewed("Lands", &[("l.txt", "l\n")], &["test:L.Works"]);
    std::fs::write(t.dir.join("ait.slow"), "").unwrap();
    tick(&t);
    let calls = || {
        std::fs::read_to_string(t.dir.join("ait.calls"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    let before = calls();
    let start = std::time::Instant::now();
    let o = tick(&t);
    assert!(start.elapsed().as_secs() < 10, "the tick did not wait");
    assert_eq!(o.json["error"]["code"], "AIT_BACKOFF", "{}", o.stdout);
    let why = o.json["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", o.stdout));
    assert!(
        why.contains("tracker is not answering (1 ait timeout(s) in a row)"),
        "{why}"
    );
    assert_eq!(calls(), before, "ait was not asked");
    let srv = t.serve();
    let p = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let w = srv.json(&format!("/api/{p}/waits"));
    assert_eq!(w["items"][0]["kind"], "Tracker not answering", "{w}");
    drop(srv);

    // The tracker answers again: once the wait is over, the first call that
    // answers clears it, and the reviewed issue lands.
    std::fs::remove_file(t.dir.join("ait.slow")).unwrap();
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "UPDATE kv SET value = json_set(value, '$.until', 0) WHERE key = 'ait_backoff'",
        [],
    )
    .unwrap();
    let o = tick(&t);
    assert!(o.json["error"].is_null(), "{}", o.stdout);
    assert_eq!(t.issue(&id)["issue"]["state"], "done", "{}", o.stdout);
}

#[test]
fn a_second_timeout_doubles_the_wait() {
    // A tracker that hangs again after its wait is left alone twice as
    // long (at most 2 hours), so a broken tracker costs a few calls a day.
    let t = slow_tenant("backoff2");
    t.reviewed("Waits", &[("w.txt", "w\n")], &["test:W.Works"]);
    std::fs::write(t.dir.join("ait.slow"), "").unwrap();
    tick(&t);
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "UPDATE kv SET value = json_set(value, '$.until', 0, '$.at', 0) WHERE key = 'ait_backoff'",
        [],
    )
    .unwrap();
    tick(&t);
    let o = tick(&t);
    assert_eq!(o.json["error"]["code"], "AIT_BACKOFF", "{}", o.stdout);
    let why = o.json["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", o.stdout));
    assert!(why.contains("(2 ait timeout(s) in a row)"), "{why}");
    let left: i64 = db
        .query_row(
            "SELECT json_extract(value, '$.until') - json_extract(value, '$.at') FROM kv
             WHERE key = 'ait_backoff'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 20 * 60_000);
}

#[test]
fn an_idle_project_is_not_scheduled_on_every_tick() {
    // A project with no workers and no open job was listed on every
    // scheduling pass and held the shared dispatch lock (2026-12-16). It
    // is scheduled only when its sweep is due (every 30 minutes).
    let t = slow_tenant("idle");
    t.with_engine("workers = 0\n");
    tick(&t);
    let log = t.dir.join("ait.calls");
    let _ = std::fs::remove_file(&log);
    tick(&t);
    let idle = std::fs::read_to_string(&log).unwrap_or_default();
    // 30 minutes later the sweep, and the scheduling pass with it, is due.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute("UPDATE kv SET value = '0' WHERE key = 'swept_at'", [])
        .unwrap();
    let _ = std::fs::remove_file(&log);
    tick(&t);
    let due = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        idle.lines().count() < due.lines().count(),
        "idle:\n{idle}\ndue:\n{due}"
    );
}
