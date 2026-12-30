//! The Gate page says what a gate's time went to: aiq times the steps a
//! gate names while it runs, and says which one got slower.

use crate::common::{self, T};
use serde_json::{Value, json};

const STEPS: &str = "say   start  Lint\nsay   start  Build (Release)\nsleep 1\n\
    say   ok     Lint (0:01)\nsay   start  Unit tests\nsay   ok     Build (Release) (0:01)\nsleep 1\n";

fn gate_page(t: &T) -> Value {
    let s = t.serve();
    let p = s.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    s.json(&format!("/api/{p}/page/gate?range=24h"))
}

#[test]
fn a_gates_steps_are_timed_as_it_runs_and_shown() {
    let t = T::tenant("gatesteps");
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}gate_budget_minutes = 8\n")).unwrap();
    std::fs::write(t.ctl(), format!("{STEPS}say   ok     Unit tests (0:01)\n")).unwrap();
    let (id, _) = t.reviewed("Timed", &[("w.txt", "w\n")], &["test:Read.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert!(o.stdout.contains("published"), "{}", o.stdout);
    let ev = &t.events(&id, "gate", "green")[0];
    let steps = ev["steps"].as_array().unwrap();
    let names: Vec<&str> = steps.iter().filter_map(|s| s["name"].as_str()).collect();
    assert_eq!(names, ["Lint", "Build (Release)", "Unit tests"], "{ev}");
    assert_eq!(steps[2]["after"], "Lint", "{ev}");
    // Its start is the time its line came, not a sum of the others.
    let at = steps[2]["start"].as_f64().unwrap();
    assert!((0.7..5.0).contains(&at), "{ev}");
    assert_eq!(ev["steps_exact"], true, "{ev}");
    assert_eq!(ev["steps_open"], json!([]));
    let v = gate_page(&t);
    let run = &v["steps"]["runs"][0];
    assert_eq!(run["members"], json!([id]), "{v}");
    assert_eq!(run["steps"], ev["steps"]);
    assert_eq!(v["steps"]["budget_minutes"], 8);
    assert_eq!(
        v["steps"]["days"].as_array().unwrap().last().unwrap()["landed"],
        1
    );
    let s = t.aiq_cfg(&["stats"]);
    let trend = &s.json["projects"][0]["gate_steps"];
    assert_eq!(trend["runs"], 1, "{}", s.stdout);
    assert_eq!(
        trend["steps"][0]["before"],
        Value::Null,
        "too few to compare"
    );
}

/// The failing step, its error and the blame are read as before, and the
/// steps the red gate stopped are kept as cut short.
#[test]
fn a_red_gate_keeps_its_steps_and_is_read_as_before() {
    let t = T::tenant("gatestepsred");
    std::fs::write(
        t.ctl(),
        format!(
            "{STEPS}say   start  Browser\nsay   FAIL   Unit tests (0:01, exit 1)\n\
             say === Unit tests: FAIL\nsay error: the total is wrong\nsay start inner\nexit 1\n"
        ),
    )
    .unwrap();
    let (id, _) = t.reviewed("Red", &[("w.txt", "w\n")], &["test:Read.Works"]);
    t.aiq_cfg(&["tick"]);
    let ev = &t.events(&id, "gate", "red")[0];
    assert_eq!(ev["step"], "Unit tests", "{ev}");
    assert_eq!(ev["errors"][0], "error: the total is wrong", "{ev}");
    assert_eq!(ev["class"], "branch", "{ev}");
    assert_eq!(ev["steps"][2]["ok"], false, "{ev}");
    assert_eq!(ev["steps_open"][0]["name"], "Browser", "{ev}");
    assert_eq!(ev["steps_open"].as_array().unwrap().len(), 1, "{ev}");
}

/// A holdout's output replaces the gate's log on the event; its lines are
/// not the gate's steps.
#[test]
fn a_red_holdout_leaves_the_gates_own_steps() {
    let t = T::tenant("gatestepsholdout");
    let hold = t.dir.join("holdout.ctl");
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(
        t.cfg(),
        format!(
            "{cfg}holdout = \"{}\" \"{}\"\n",
            common::testgate().display(),
            hold.display()
        ),
    )
    .unwrap();
    std::fs::write(t.ctl(), format!("{STEPS}say   ok     Unit tests (0:01)\n")).unwrap();
    std::fs::write(
        &hold,
        "say start Secret A\nsay ok Secret A (0:00)\nsay start Secret B\n\
         say ok Secret B (0:00)\nexit 1\nfail Secret.Check\n",
    )
    .unwrap();
    let (id, _) = t.reviewed("Held", &[("w.txt", "w\n")], &["test:Read.Works"]);
    t.aiq_cfg(&["tick"]);
    let ev = &t.events(&id, "gate", "red")[0];
    assert_eq!(ev["steps"].as_array().unwrap().len(), 3, "{ev}");
    assert!(!ev["steps"].to_string().contains("Secret"), "{ev}");
}

/// A gate that names no steps, and gates from before aiq timed them, leave
/// the page as it was.
#[test]
fn a_gate_that_names_no_steps_still_has_its_page() {
    let t = T::tenant("gatestepsnone");
    let (id, _) = t.reviewed("Plain", &[("w.txt", "w\n")], &["test:Read.Works"]);
    t.aiq_cfg(&["tick"]);
    let ev = &t.events(&id, "gate", "green")[0];
    assert!(ev["steps"].is_null(), "{ev}");
    let v = gate_page(&t);
    assert_eq!(v["steps"]["runs"], json!([]), "{v}");
    assert_eq!(v["steps"]["trend"]["runs"], 0);
    assert!(v["steps"]["budget_minutes"].is_null());
    assert!(!v["tables"].as_array().unwrap().is_empty());
}

/// A step that grew hides in a gate's total time: the step and the gate it
/// was first seen in are named, without reading logs.
#[test]
fn stats_and_the_page_name_the_step_that_got_slower() {
    let t = T::tenant("gateslower");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    t.aiq_cfg(&["stats"]);
    let project = t.aiq_cfg(&["stats"]).json["projects"][0]["project"]
        .as_str()
        .unwrap_or("demo")
        .to_string();
    let seed = |i: i64, unit: f64, scope: &str| {
        let data = json!({"members": [format!("APP-9-{i:02}")], "seconds": unit as i64, "gate_seconds": unit as i64,
            "scope": scope, "steps_exact": true, "steps_open": [], "steps": [
                {"name": "Lint", "start": 0.0, "seconds": 60.0, "ok": true, "after": null},
                {"name": "Unit tests", "start": 0.0, "seconds": unit, "ok": true, "after": null}]});
        db.execute(
            "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
             VALUES (?1, ?2, NULL, 'gate', 'green', ?3)",
            rusqlite::params![now - (40 - i) * 3_600_000, project, data.to_string()],
        )
        .unwrap();
    };
    (0..10).for_each(|i| seed(i, 600.0, "full"));
    // A gate of some tests only says nothing about a full one.
    seed(10, 2900.0, "affected");
    (11..16).for_each(|i| seed(i, 2800.0, "full"));
    let s = t.aiq_cfg(&["stats"]);
    let step = &s.json["projects"][0]["gate_steps"]["steps"][0];
    assert_eq!(step["step"], "Unit tests", "{}", s.stdout);
    assert_eq!(step["slower"], true, "{step}");
    assert_eq!(step["first"]["members"], json!(["APP-9-11"]), "{step}");
    let text = t.aiq_text(&["stats"], &[]);
    assert!(
        text.stdout
            .contains("Unit tests got slower: 47 min, 10 min the week before"),
        "{}",
        text.stdout
    );
    let v = gate_page(&t);
    assert_eq!(v["steps"]["trend"]["steps"][0]["slower"], true, "{v}");
    assert_eq!(v["steps"]["runs"][0]["members"], json!(["APP-9-15"]));
}

/// On another PC the log is not here while the gate runs; the steps it
/// timed there come back with the result, with the PC they were timed on.
#[test]
fn a_gate_on_another_pc_brings_its_steps_back() {
    let t = T::tenant("gatestepsagent");
    common::agent::lan_certs(&t);
    let token = t.aiq(&["remote", "add", "laptop"]).json["token"]
        .as_str()
        .unwrap()
        .to_string();
    let srv = t.serve_with(&["--lan"]);
    let laptop = common::agent::Laptop::new(&t, &srv, &token);
    laptop.register(
        t.aiq_cfg(&["stats"]).json["projects"][0]["project"]
            .as_str()
            .unwrap(),
    );
    let _agent = laptop.start();
    common::agent::wait_for(|| {
        t.aiq(&["machines"]).json["machines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "laptop" && m["online"] == true)
    });
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}gate_machines = agents\n")).unwrap();
    std::fs::write(t.ctl(), format!("{STEPS}say   ok     Unit tests (0:01)\n")).unwrap();
    let (id, _) = t.reviewed("Far", &[("w.txt", "w\n")], &["test:Read.Works"]);
    t.tick_until(&[], |_| !t.events(&id, "gate", "green").is_empty());
    let ev = &t.events(&id, "gate", "green")[0];
    assert_eq!(ev["machine"], "laptop", "{ev}");
    assert_eq!(ev["steps"].as_array().unwrap().len(), 3, "{ev}");
}

/// A gate whose printed times do not match when its lines came is drawn
/// from their order, never left as a bare list.
#[test]
fn a_gate_whose_lines_come_late_is_still_drawn() {
    let t = T::tenant("gatestepslate");
    std::fs::write(
        t.ctl(),
        "say start Build\nsay ok Build (1:00)\nsay start Unit tests\nsay ok Unit tests (4:00)\n",
    )
    .unwrap();
    let (id, _) = t.reviewed("Late", &[("w.txt", "w\n")], &["test:Read.Works"]);
    t.aiq_cfg(&["tick"]);
    let ev = &t.events(&id, "gate", "green")[0];
    assert_eq!(ev["steps_exact"], false, "{ev}");
    let v = gate_page(&t);
    let run = &v["steps"]["runs"][0];
    assert_eq!(run["steps_placed"], "order", "{v}");
    assert_eq!(run["steps"][1]["start"], 60.0, "{v}");
    assert_eq!(v["steps"]["trend"]["runs"], 1, "its times still count: {v}");
}

/// The page does not start empty after an update: gates from before aiq
/// timed steps are read from their logs, once, and a run aiq 1.2 kept with
/// one late line is drawn too.
#[test]
fn gates_from_before_the_update_have_their_steps_read_from_their_logs() {
    let t = T::tenant("gatestepspast");
    t.aiq_cfg(&["stats"]);
    let log = t.dir.join("gate.log");
    std::fs::write(
        &log,
        "start Build\nok Build (1:00)\nstart Unit tests\nok Unit tests (4:00)\n",
    )
    .unwrap();
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let seed = |ago: i64, data: Value| {
        db.execute(
            "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
             VALUES (?1, 'demo', NULL, 'gate', 'green', ?2)",
            rusqlite::params![now - ago * 60_000, data.to_string()],
        )
        .unwrap();
    };
    seed(
        30,
        json!({"members": ["APP-1-01"], "seconds": 310, "scope": "full", "log": log}),
    );
    seed(
        20,
        json!({"members": ["APP-1-02"], "seconds": 310, "scope": "full", "log": t.dir.join("gone").join("gate.log")}),
    );
    seed(
        10,
        json!({"members": ["APP-1-03"], "seconds": 300, "gate_seconds": 300, "scope": "full",
            "steps_exact": false, "steps_open": [], "steps": [
                {"name": "Build", "start": 0.0, "seconds": 60.0, "ok": true, "after": null},
                {"name": "Unit tests", "start": 75.0, "seconds": 220.0, "ok": true, "after": "Build"}]}),
    );
    let check = || {
        let v = gate_page(&t);
        let runs = v["steps"]["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2, "a gone log has no steps: {v}");
        assert_eq!(runs[0]["steps_placed"], "measured", "{v}");
        assert_eq!(runs[1]["members"], json!(["APP-1-01"]));
        assert_eq!(runs[1]["steps_placed"], "order", "{v}");
        assert_eq!(runs[1]["steps"][1]["start"], 60.0, "{v}");
        assert_eq!(v["steps"]["trend"]["runs"], 2, "{v}");
    };
    check();
    // Kept: the log is not read a second time.
    std::fs::remove_file(&log).unwrap();
    check();
}
