//! The dashboard's reads: what a page shows comes from the project as it
//! is registered now.

use crate::common::T;

/// 2026-12-14: the dashboard keeps where a project's repository is for a
/// minute (git is slow to start on Windows); the project's registration
/// must still apply at the very next request.
#[test]
fn a_re_registered_project_is_shown_under_its_new_name_at_once() {
    let t = T::tenant("reregister");
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", "demo"]).code, 0);
    let s = t.serve();
    let core = s.json("/api/demo/bridge_core");
    assert_eq!(core["project"], "demo", "{core}");
    // The same folder, registered again under another name.
    assert_eq!(t.aiq(&["project", "remove", "demo"]).code, 0);
    let o = t.aiq(&["project", "add", &root, "--name", "shop"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let core = s.json("/api/shop/bridge_core");
    assert_eq!(core["project"], "shop", "{core}");
}

/// 2026-12-14: the owner could not tell what an Over time chart showed
/// (no scale, no unit, values under the wrong time). Every chart now says
/// the time each value covers: its bucket edges run from the window's
/// start to its end, one more than its values, and each series has a unit.
#[test]
fn every_over_time_chart_says_when_and_in_what_unit() {
    let t = T::tenant("charts");
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", "demo"]).code, 0);
    let s = t.serve();
    for (page, buckets) in [("machines", 96), ("gate", 24), ("cost", 24)] {
        let p = s.json(&format!("/api/demo/page/{page}?range=24h"));
        let ch = &p["series"];
        let edges = ch["edges_ms"].as_array().cloned().unwrap_or_default();
        // A window that does not start on a bucket boundary has a partial
        // first and last bucket; one on the boundary has no extra one.
        let n = edges.len() - 1;
        assert!(
            n == buckets || n == buckets + 1,
            "{page}: {n} buckets: {ch}"
        );
        assert_eq!(edges[0], ch["from_ms"], "{page}");
        assert_eq!(edges[n], ch["to_ms"], "{page}");
        assert!(
            edges.windows(2).all(|w| w[1].as_i64() > w[0].as_i64()),
            "{page}"
        );
        for se in ch["series"].as_array().into_iter().flatten() {
            assert_eq!(
                se["values"].as_array().map(Vec::len),
                Some(n),
                "{page} {se}"
            );
            assert!(se["unit"].is_string(), "{page} {se}");
        }
    }
    let m = s.json("/api/demo/page/machines?range=24h");
    let names: Vec<&str> = m["series"]["series"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["name"].as_str())
        .collect();
    // Names programs may select by stay as they were.
    for k in ["CPU", "memory %", "commit %", "worker processes", "tick ms"] {
        assert!(names.contains(&k), "{names:?}");
    }
    // An hour with nothing landed has no minutes per landed issue.
    let g = s.json("/api/demo/page/gate?range=24h");
    let per = &g["series"]["series"][2];
    assert_eq!(per["unit"], "min/issue", "{per}");
    assert!(
        per["values"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|v| v.is_null()),
        "{per}"
    );
}

/// 2026-12-17 audit: a web page that points its own name at 127.0.0.1
/// (DNS rebinding) could read the dashboard's API. Only this PC's own
/// names are answered.
#[test]
fn the_dashboard_answers_only_under_this_pcs_own_name() {
    let t = T::tenant("hostcheck");
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", "demo"]).code, 0);
    let s = t.serve();
    let (code, body) = s.http_as("evil.test", "GET", "/api/demo/bridge_core", "", "");
    assert_eq!(code, 421, "{body}");
    assert!(!body.contains("\"project\""), "{body}");
    // A write under another name is refused before it does anything.
    let (code, _) = s.http_as(
        "evil.test",
        "POST",
        "/api/demo/action",
        "X-Aiq: 1\r\nContent-Type: application/json\r\n",
        r#"{"do": "set", "key": "batch_max", "value": "7"}"#,
    );
    assert_eq!(code, 421);
    let all = s.json("/api/demo/settings");
    assert!(!all.to_string().contains("\"7\""), "{all}");
    let (code, _) = s.http_as(
        &format!("localhost:{}", s.port),
        "GET",
        "/api/demo/bridge_core",
        "",
        "",
    );
    assert_eq!(code, 200);
}

/// "All time" covers the whole record on every page with a range: from the
/// project's first event, in buckets that stay few, with the start said.
#[test]
fn all_time_starts_at_the_projects_first_event() {
    let t = T::tenant("alltime");
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", "demo"]).code, 0);
    let day = 86_400_000i64;
    let first = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        - 400 * day;
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    for (at, seconds) in [(first, 60), (first + 200 * day, 120)] {
        db.execute(
            "INSERT INTO events(at_ms, project, kind, to_state, data)
             VALUES (?1, 'demo', 'gate', 'green', ?2)",
            rusqlite::params![at, format!("{{\"seconds\": {seconds}, \"members\": []}}")],
        )
        .unwrap();
    }
    let s = t.serve();
    // The PC has older samples than the project has events.
    db.execute(
        "INSERT INTO samples(at_ms, project, data) VALUES (?1, '*', '{\"cpu\": 5}')",
        [first - 30 * day],
    )
    .unwrap();
    let near = |v: &serde_json::Value| v.as_i64() == Some(first);
    let m = s.json("/api/demo/page/machines?range=all");
    assert_eq!(m["from_ms"], first - 30 * day, "{}", m["from_ms"]);
    assert_eq!(m["series"]["from_ms"], m["from_ms"]);
    let pages = ["builders", "ship", "gate", "agents", "cost", "dora"];
    for page in pages {
        let p = s.json(&format!("/api/demo/page/{page}?range=all"));
        assert_eq!(p["range"], "all", "{page}");
        assert!(near(&p["from_ms"]), "{page}: {}", p["from_ms"]);
    }
    let g = s.json("/api/demo/page/gate?range=all");
    assert!(
        g["cards"][0]["note"]
            .as_str()
            .unwrap()
            .starts_with("2 run(s)"),
        "{g}"
    );
    let g = &g["series"];
    let n = g["edges_ms"].as_array().unwrap().len();
    assert!((57..=60).contains(&n), "weeks: {n}");
    let g30 = s.json("/api/demo/page/gate?range=30d");
    assert!(
        g30["cards"][0]["note"]
            .as_str()
            .unwrap()
            .starts_with("0 run(s)"),
        "{g30}"
    );
    let b = s.json("/api/demo/bridge_core?range=all");
    assert!(near(&b["charts"]["from_ms"]), "{}", b["charts"]["from_ms"]);
    let d = s.json("/api/demo/page/dora?range=all");
    let rows = d["tables"][0]["rows"].as_array().unwrap();
    assert_eq!(rows[2][0], "All time", "{d}");

    // A project two hours old is not given a day it did not have, and one
    // with no record at all still answers.
    let ago = first + 400 * day - 2 * 3_600_000;
    db.execute("DELETE FROM events WHERE project = 'demo'", [])
        .unwrap();
    db.execute(
        "INSERT INTO events(at_ms, project, kind, to_state, data)
         VALUES (?1, 'demo', 'gate', 'green', '{}')",
        [ago],
    )
    .unwrap();
    let b = s.json("/api/demo/bridge_core?range=all");
    assert_eq!(b["charts"]["from_ms"], ago);
    db.execute("DELETE FROM events WHERE project = 'demo'", [])
        .unwrap();
    for page in ["builders", "gate", "cost", "dora"] {
        let p = s.json(&format!("/api/demo/page/{page}?range=all"));
        assert!(p["from_ms"].as_i64() > Some(ago), "{page}: {p}");
    }
}
