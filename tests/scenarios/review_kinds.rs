//! What becomes of a review's remarks: wrong behaviour goes to the owner,
//! a promise the parent does not keep yet holds the parent open, and
//! tidying is only stored.

use crate::common::{self, Out, T};
use serde_json::{Value, json};

const CHECK: &str = "Check what reviews said is still missing from ";

fn add(t: &T, args: &[&str]) -> String {
    let mut a = vec!["add", "APP"];
    a.extend(args);
    t.ait_ok(&a)["issue"]["id"].as_str().unwrap().to_string()
}

/// A planned parent, and the note that lets ait close it by itself.
fn parent(t: &T) -> String {
    let p = add(
        t,
        &["Cart", "--state", "planned", "--body", "The cart adds tax."],
    );
    t.ait_ok(&["note", &p, "framed into its children by frame job 1"]);
    p
}

/// A reviewed issue under `p`, ready to land.
fn child(t: &T, p: &str, title: &str, file: &str) -> String {
    let (id, _) = t.reviewed(title, &[(file, title)], &["test:Cart.Works"]);
    t.ait_ok(&["edit", &id, "--parent", p, "--force"]);
    id
}

/// Records a remark on `issue` as a review job of aiq's would.
fn remark(t: &T, issue: &str, data: Value) {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let project: String = db
        .query_row("SELECT project FROM kv LIMIT 1", [], |r| r.get(0))
        .unwrap_or_else(|_| "demo".into());
    db.execute(
        "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
         VALUES (1, ?1, ?2, 'review', 'point', ?3)",
        rusqlite::params![project, issue, data.to_string()],
    )
    .unwrap();
}

fn gap(t: &T, issue: &str, p: &str, what: &str) {
    remark(
        t,
        issue,
        json!({"point": format!("cart.rs:1 | the cart adds tax | {what}"), "class": "gap",
            "holds": p, "parent": issue, "job": 0}),
    );
}

/// The check issues under `p`.
fn checks(t: &T, p: &str) -> Vec<Value> {
    t.ait_ok(&["list", "--parent", p, "--all"])["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["title"].as_str().unwrap().starts_with(CHECK))
        .cloned()
        .collect()
}

fn state(t: &T, id: &str) -> String {
    t.issue(id)["issue"]["state"].as_str().unwrap().to_string()
}

fn tick(t: &T) -> Out {
    t.aiq_cfg(&["tick"])
}

fn points(t: &T) -> Value {
    let srv = t.serve();
    let p = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    srv.json(&format!("/api/{p}/waits"))["points"].clone()
}

fn engine(t: &T, ctl: &str) {
    std::fs::write(t.dir.join("engine.ctl"), ctl).unwrap();
}

fn job<'a>(o: &'a Out, id: &str) -> Option<&'a Value> {
    o.json["workers"]
        .as_array()?
        .iter()
        .find(|w| w["issue"] == id)
}

#[test]
fn only_wrong_behaviour_waits_for_the_owner() {
    let t = T::tenant("kinds");
    t.with_engine("workers = 1\nneeds_you_max = 100\ncheck.words = \"true\"\n");
    engine(
        &t,
        "build write k.txt k\nbuild commit\nbuild check test:Cart.Works\n\
         verify verdict lines verdict: pass ;; summary: ok ;; finding: none ;; \
         bug: k.txt:1 | the cart is empty | the total is wrong ;; \
         gap: k.txt:1 | the cart adds tax | tax is never added ;; \
         tidy: k.txt:1 | name it better ;; tidy: none ;; scope: none\n",
    );
    let p = parent(&t);
    let other = add(&t, &["Later work", "--parent", &p, "--state", "planned"]);
    let id = add(&t, &["Build K", "--parent", &p, "--criteria", "K is built"]);
    t.ait_ok(&["state", &id, "ready"]);
    t.tick_until(&[], |_| state(&t, &id) == "done");
    let w = points(&t);
    assert_eq!(w["waiting"], 1, "{w}");
    assert_eq!(w["headline"], "the total is wrong", "{w}");
    assert_eq!(w["says"], "wrong behaviour", "{w}");
    let classes: Vec<Value> = t
        .events(&id, "review", "point")
        .iter()
        .map(|e| e["class"].clone())
        .collect();
    assert_eq!(classes, ["bug", "gap", "tidy"]);
    // The reviewer saw the promise, who else builds it, and the checks.
    let rev = t.ait_ok(&["list", "--parent", &id, "--type", "review", "--all"]);
    let rev = rev["issues"][0]["id"].as_str().unwrap();
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.1"))).unwrap();
    for want in [
        format!("## What {p} promises\n\nThe cart adds tax."),
        format!("- {other} (planned): Later work"),
        "The project's own checks (words)".to_string(),
    ] {
        assert!(brief.contains(&want), "{want}: {brief}");
    }
}

#[test]
fn missing_promises_hold_the_parent_until_they_are_checked() {
    let t = T::tenant("gapheld");
    let p = parent(&t);
    let a = child(&t, &p, "A", "a1.txt");
    gap(&t, &a, &p, "tax is never added");
    let b = add(&t, &["B", "--parent", &p, "--state", "planned"]);
    assert_eq!(tick(&t).code, 0);
    assert_eq!(state(&t, &a), "done");
    assert!(checks(&t, &p).is_empty(), "B is still open");
    let c = child(&t, &p, "C", "c1.txt");
    gap(&t, &c, &p, "tax is not shown");
    t.ait_ok(&["state", &b, "dropped", "--reason", "not needed"]);
    assert_eq!(tick(&t).code, 0);
    assert_eq!(state(&t, &c), "done");
    let ks = checks(&t, &p);
    assert_eq!(ks.len(), 1, "{ks:?}");
    assert_eq!(ks[0]["state"], "ready", "{ks:?}");
    assert_eq!(state(&t, &p), "planned", "the parent stays open");
    let k = t.issue(ks[0]["id"].as_str().unwrap());
    let crit = k["criteria"].to_string();
    assert_eq!(k["criteria"].as_array().unwrap().len(), 2, "{crit}");
    assert!(
        crit.contains("tax is never added") && crit.contains("tax is not shown"),
        "{crit}"
    );
    assert_eq!(points(&t)["waiting"], 0, "nothing for the owner");
}

/// A parent held by one check issue, whose last other child landed with
/// `test:Cart.Works` passed on main. Returns the parent and the check.
fn held(t: &T) -> (String, String) {
    let p = parent(t);
    let a = child(t, &p, "A", "a1.txt");
    gap(t, &a, &p, "tax is never added");
    assert_eq!(tick(t).code, 0);
    let ks = checks(t, &p);
    assert_eq!(ks.len(), 1, "{ks:?}");
    (p, ks[0]["id"].as_str().unwrap().to_string())
}

#[test]
fn a_promise_main_already_keeps_needs_no_change() {
    let t = T::tenant("gapkept");
    let (p, k) = held(&t);
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    engine(&t, "build check test:Cart.Works\n");
    let main = t.main_sha();
    t.tick_until(&[], |_| state(&t, &k) == "done");
    assert_eq!(state(&t, &p), "done", "the parent closes after its check");
    assert_eq!(t.main_sha(), main, "nothing was committed");
    assert_eq!(t.events(&k, "gap", "kept").len(), 1);
}

#[test]
fn an_unproven_promise_is_not_closed_without_a_change() {
    let t = T::tenant("gapunproven");
    let (p, k) = held(&t);
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    engine(&t, "build check test:Never.Ran\n");
    let o = t.tick_until(&[], |o| {
        job(o, &k).is_some_and(|w| w["state"] == "resumed" || w["state"] == "blocked")
    });
    let why = job(&o, &k).unwrap()["reason"].as_str().unwrap().to_string();
    assert!(
        why.contains("criterion 1 is not proven on main: test Never.Ran did not pass"),
        "{why}"
    );
    assert_ne!(state(&t, &k), "done");
    assert_eq!(state(&t, &p), "planned");
}

#[test]
fn dropping_the_last_child_does_not_lose_a_promise() {
    let t = T::tenant("gapdrop");
    let p = parent(&t);
    let a = add(&t, &["A", "--parent", &p, "--state", "planned"]);
    gap(&t, &a, &p, "tax is never added");
    let srv = t.serve();
    let name = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, r) = srv.act(&name, &format!(r#"{{"do":"drop","id":"{a}"}}"#));
    assert_eq!(code, 200, "{r}");
    assert_eq!(checks(&t, &p).len(), 1);
    assert_eq!(state(&t, &p), "planned");
    let w = srv.json(&format!("/api/{name}/work")).to_string();
    assert!(w.contains("kept open: 1 promise(s) to check"), "{w}");
}

#[test]
fn a_parent_closed_by_hand_tells_the_owner_what_is_missing() {
    let t = T::tenant("gaphand");
    t.with_engine("workers = 1\n");
    engine(&t, "");
    let p = parent(&t);
    let a = add(&t, &["A", "--parent", &p, "--state", "planned"]);
    gap(&t, &a, &p, "tax is never added");
    t.ait_ok(&["state", &a, "dropped", "--reason", "by hand"]);
    t.ait_ok(&["done", &p, "--summary", "by hand", "--force"]);
    tick(&t);
    let w = points(&t);
    assert_eq!(w["waiting"], 1, "{w}");
    assert_eq!(w["says"], "promise not kept", "{w}");
    assert!(
        w["why"].as_str().unwrap().contains(&format!("{p} is done")),
        "{w}"
    );
}

#[test]
fn children_landing_in_one_gate_file_one_check() {
    let t = T::tenant("gapbatch");
    let p = parent(&t);
    let a = child(&t, &p, "A", "a1.txt");
    let b = child(&t, &p, "B", "b1.txt");
    gap(&t, &a, &p, "tax is never added");
    gap(&t, &b, &p, "tax is not shown");
    assert_eq!(tick(&t).code, 0);
    assert_eq!(t.gate_calls().len(), 1, "one gate for both");
    assert_eq!(
        (state(&t, &a), state(&t, &b)),
        ("done".into(), "done".into())
    );
    assert_eq!(checks(&t, &p).len(), 1);
    assert_eq!(state(&t, &p), "planned");
}

/// The tick that filed it stopped before it recorded or readied it.
#[test]
fn a_half_filed_check_is_finished_not_filed_again() {
    let t = T::tenant("gaphalf");
    let p = parent(&t);
    let a = child(&t, &p, "A", "a1.txt");
    gap(&t, &a, &p, "tax is never added");
    // Raised after that tick wrote the criteria: the check does not ask it.
    gap(&t, &a, &p, "tax is not shown");
    let k = add(
        &t,
        &[
            &format!("{CHECK}{p}"),
            "--parent",
            &p,
            "--state",
            "planned",
            "--criteria",
            "Holds on main, proved by a test: cart.rs:1 | the cart adds tax | tax is never added",
            "--body",
            &format!("aiq check: promises reviews said are missing from {p}\n"),
        ],
    );
    assert_eq!(tick(&t).code, 0);
    assert_eq!(state(&t, &a), "done");
    let ks = checks(&t, &p);
    assert_eq!(ks.len(), 1, "{ks:?}");
    assert_eq!(ks[0]["id"], k.as_str());
    assert_eq!(ks[0]["state"], "ready");
    let w = points(&t);
    assert_eq!(w["waiting"], 1, "{w}");
    assert_eq!(w["headline"], "tax is not shown", "{w}");
}

/// Lets the tenant's config run the ait stand-in, which refuses each `add`
/// and `state` call holding `text` when started with the returned environment.
fn refusing(t: &T, text: &str) -> [(&'static str, String); 2] {
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    let cfg = cfg.replacen(
        &common::ait_exe(),
        &common::slowait().display().to_string(),
        1,
    );
    std::fs::write(t.cfg(), cfg).unwrap();
    [
        ("SLOWAIT_REAL", common::ait_exe()),
        ("SLOWAIT_REFUSE", text.to_string()),
    ]
}

/// Lands the last child of a parent with a gap while ait refuses the calls
/// that hold `text`. Returns the parent once the owner was told.
fn refused(t: &T, text: &str) -> String {
    let env = refusing(t, text);
    let env = [(env[0].0, env[0].1.as_str()), (env[1].0, env[1].1.as_str())];
    let p = parent(t);
    let a = child(t, &p, "A", "a1.txt");
    gap(t, &a, &p, "tax is never added");
    t.aiq_env(&["tick"], &env);
    t.aiq_env(&["tick"], &env);
    assert_ne!(state(t, &a), "done", "held while aiq still tries");
    t.tick_until(&env, |_| state(t, &a) == "done");
    let e = t.events(&p, "gap", "owner");
    assert_eq!(e.len(), 1, "{e:?}");
    let why = e[0]["reason"].as_str().unwrap();
    assert!(why.contains("refused by the test"), "{why}");
    p
}

#[test]
fn a_check_ait_refuses_goes_to_the_owner() {
    let t = T::tenant("gaprefused");
    let p = refused(&t, CHECK);
    assert!(checks(&t, &p).is_empty());
}

#[test]
fn a_check_that_never_gets_ready_does_not_hold_its_parent() {
    let t = T::tenant("gapunready");
    let p = refused(&t, "filed by aiq before its parent could close");
    let ks = checks(&t, &p);
    assert_eq!(ks.len(), 1, "filed once, then tried again: {ks:?}");
    assert_eq!(ks[0]["state"], "dropped", "{ks:?}");
}

#[test]
fn a_drop_waits_until_the_promise_is_safe() {
    let t = T::tenant("gapdropwait");
    let env = refusing(&t, CHECK);
    let env = [(env[0].0, env[0].1.as_str()), (env[1].0, env[1].1.as_str())];
    let p = parent(&t);
    let a = add(&t, &["A", "--parent", &p, "--state", "planned"]);
    gap(&t, &a, &p, "tax is never added");
    let srv = t.serve_env(&[], &env);
    let name = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let drop = format!(r#"{{"do":"drop","id":"{a}"}}"#);
    for _ in 0..2 {
        let (code, r) = srv.act(&name, &drop);
        assert_ne!(code, 200, "{r}");
        assert!(r.to_string().contains("is not dropped"), "{r}");
        assert_eq!(state(&t, &a), "planned");
    }
    let (code, r) = srv.act(&name, &drop);
    assert_eq!(code, 200, "the owner has the promise now: {r}");
    assert_eq!(state(&t, &a), "dropped");
    assert_eq!(t.events(&p, "gap", "owner").len(), 1);
}

#[test]
fn passes_at_the_same_time_file_one_check() {
    let t = T::tenant("gaprace");
    let p = parent(&t);
    let a = add(&t, &["A", "--parent", &p, "--state", "planned"]);
    gap(&t, &a, &p, "tax is never added");
    let servers: Vec<_> = (0..3).map(|_| t.serve()).collect();
    let name = servers[0].json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let drop = format!(r#"{{"do":"drop","id":"{a}"}}"#);
    std::thread::scope(|s| {
        for srv in &servers {
            s.spawn(|| srv.act(&name, &drop));
        }
    });
    assert_eq!(state(&t, &a), "dropped");
    assert_eq!(checks(&t, &p).len(), 1);
    assert_eq!(t.events(&p, "gap", "filed").len(), 1);
}

#[test]
fn an_issue_that_copies_the_mark_still_needs_a_commit() {
    let t = T::tenant("gapcopy");
    let (p, _) = held(&t);
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    engine(&t, "build check test:Cart.Works\n");
    let copy = add(
        &t,
        &[
            "Copy",
            "--parent",
            &p,
            "--priority",
            "P0",
            "--criteria",
            "tax is added",
            "--body",
            &format!("aiq check: promises reviews said are missing from {p}\n"),
        ],
    );
    t.ait_ok(&["state", &copy, "ready"]);
    t.tick_until(&[], |o| {
        job(o, &copy).is_some_and(|w| w["state"] == "resumed" || w["state"] == "blocked")
    });
    assert_ne!(state(&t, &copy), "done");
}

#[test]
fn a_promise_missed_after_the_check_was_filed_goes_to_the_owner() {
    let t = T::tenant("gaplate");
    let (_, k) = held(&t);
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    engine(
        &t,
        "build write k.txt k\nbuild commit\nbuild check test:Cart.Works\n\
         verify verdict lines verdict: pass ;; \
         gap: k.txt:1 | the cart adds tax | tax is still not shown\n",
    );
    t.tick_until(&[], |_| state(&t, &k) == "done");
    let w = points(&t);
    assert_eq!(w["waiting"], 1, "{w}");
    assert_eq!(w["says"], "promise not kept", "{w}");
}

#[test]
fn a_bug_in_a_verdict_that_does_not_count_is_kept() {
    let t = T::tenant("kindslost");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    engine(
        &t,
        "build write k.txt k\nbuild commit\nbuild check test:Cart.Works\n\
         on 1 verify verdict lines bug: k.txt:1 | the cart is empty | the total is wrong\n\
         on 2 verify verdict lines verdict: pass ;; \
         bug: k.txt:1 | the cart is empty | the total is wrong\n",
    );
    let id = t.ready("Build K", "K is built");
    t.tick_until(&[], |_| state(&t, &id) == "done");
    let w = points(&t);
    assert_eq!(w["waiting"], 1, "once, not twice: {w}");
    // The second review was told what the first had written down.
    let rev = t.ait_ok(&["list", "--parent", &id, "--type", "review", "--all"]);
    let rev = rev["issues"][0]["id"].as_str().unwrap();
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.2"))).unwrap();
    assert!(
        brief.contains("## Already remarked") && brief.contains("- bug: k.txt:1"),
        "{brief}"
    );
}

#[test]
fn a_fail_that_names_nothing_is_reviewed_again() {
    let t = T::tenant("kindsnone");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    engine(
        &t,
        "build write k.txt k\nbuild commit\nbuild check test:Cart.Works\n\
         on 1 verify verdict lines verdict: fail ;; finding: none ;; followup: None. ;; bug: -\n\
         on 2 verify verdict pass\n",
    );
    let id = t.ready("Build K", "K is built");
    t.tick_until(&[], |_| state(&t, &id) == "done");
    let builds = t
        .engine_calls()
        .iter()
        .filter(|c| c.starts_with(&format!("issue={id} ")))
        .count();
    assert_eq!(builds, 1, "the builder was not sent back");
    assert!(t.events(&id, "review", "point").is_empty());
}

#[test]
fn remarks_on_one_file_show_together_and_file_as_one() {
    let t = T::tenant("kindsgroup");
    let a = add(&t, &["A", "--state", "planned"]);
    for (at, what) in [
        ("a.rs:1", "x is wrong"),
        ("b.rs:1", "z"),
        ("a.rs:9", "y is wrong"),
    ] {
        remark(
            &t,
            &a,
            json!({"point": format!("{at} | always | {what}"), "class": "bug"}),
        );
    }
    let w = points(&t);
    assert_eq!(w["waiting"], 3, "{w}");
    assert_eq!(w["group"].as_array().unwrap().len(), 2, "{w}");
    let ids = w["file_group"]["id"].as_str().unwrap();
    // One that came after the page was drawn is not filed with them.
    remark(
        &t,
        &a,
        json!({"point": "a.rs:5 | always | later", "class": "bug"}),
    );
    let srv = t.serve();
    let name = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, r) = srv.act(
        &name,
        &format!(r#"{{"do":"point_file_group","id":"{ids}"}}"#),
    );
    assert_eq!(code, 200, "{r}");
    let f = t.issue(r["issue"].as_str().unwrap()).to_string();
    assert!(
        f.contains("x is wrong") && f.contains("y is wrong") && !f.contains("later"),
        "{f}"
    );
    let w = srv.json(&format!("/api/{name}/waits"))["points"].clone();
    assert_eq!(w["waiting"], 2, "{w}");
}

/// Remarks an older aiq recorded carry no kind.
#[test]
fn remarks_from_before_the_kinds_can_still_be_answered() {
    let t = T::tenant("kindsold");
    let a = add(&t, &["A", "--state", "planned"]);
    remark(&t, &a, json!({"point": "a.rs:1 | name it better"}));
    let srv = t.serve();
    let name = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let w = srv.json(&format!("/api/{name}/waits"))["points"].clone();
    assert_eq!(w["waiting"], 1, "{w}");
    let n = w["options"][2]["id"].as_str().unwrap();
    let (code, r) = srv.act(&name, &format!(r#"{{"do":"point_drop","id":"{n}"}}"#));
    assert_eq!(code, 200, "{r}");
    assert_eq!(
        srv.json(&format!("/api/{name}/waits"))["points"]["waiting"],
        0
    );
}

#[test]
fn an_interrupted_filing_is_asked_again_and_not_filed_twice() {
    let t = T::tenant("kindscrash");
    let a = add(&t, &["A", "--state", "planned"]);
    for at in ["a.rs:1", "a.rs:9"] {
        remark(
            &t,
            &a,
            json!({"point": format!("{at} | always | x is wrong"), "class": "bug"}),
        );
    }
    let srv = t.serve();
    let name = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let waits = || srv.json(&format!("/api/{name}/waits"))["points"].clone();
    let ids = waits()["file_group"]["id"].as_str().unwrap().to_string();
    let act = format!(r#"{{"do":"point_file_group","id":"{ids}"}}"#);
    let (code, first) = srv.act(&name, &act);
    assert_eq!(code, 200, "{first}");
    assert_eq!(waits()["waiting"], 0);
    // As aiq leaves them when it stops before the answer is recorded.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let n = db
        .execute(
            "UPDATE kv SET value = 'filing' WHERE value = ?1 AND key LIKE 'point:%'",
            [first["issue"].as_str().unwrap()],
        )
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(waits()["waiting"], 2, "asked again");
    let (code, again) = srv.act(&name, &act);
    assert_eq!(code, 200, "{again}");
    assert_eq!(again["issue"], first["issue"], "found, not filed twice");
    assert_eq!(waits()["waiting"], 0);
}

#[test]
fn a_remark_a_later_review_calls_a_bug_reaches_the_owner() {
    let t = T::tenant("kindsupgrade");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    engine(
        &t,
        "build write k.txt k\nbuild commit\nbuild check test:Cart.Works\n\
         on 1 verify verdict lines tidy: k.txt:1 | always | the total is wrong\n\
         on 2 verify verdict lines verdict: pass ;; bug: k.txt:1 | always | the total is wrong\n",
    );
    let id = t.ready("Build K", "K is built");
    t.tick_until(&[], |_| state(&t, &id) == "done");
    let w = points(&t);
    assert_eq!(w["waiting"], 1, "{w}");
    assert_eq!(w["says"], "wrong behaviour", "{w}");
}

#[test]
fn a_bug_is_kept_when_the_reviewer_dies() {
    let t = T::tenant("kindsdied");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    engine(
        &t,
        "build write k.txt k\nbuild commit\nbuild check test:Cart.Works\n\
         on 1 verify verdict lines verdict: pass\non 2 verify verdict pass\n",
    );
    let id = t.ready("Build K", "K is built");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
    let ended = || {
        db.query_row(
            "SELECT id, json_extract(data, '$.verdict') FROM jobs
             WHERE kind = 'verify' AND state = 'exited'",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .ok()
    };
    t.tick_until(&[], |_| {
        common::agent::wait_for(|| {
            let open: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM jobs WHERE state IN ('starting', 'running')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            open == 0
        });
        ended().is_some()
    });
    // As a crash leaves it: no end recorded, the process missed once long
    // ago, the last line half written.
    let (n, verdict) = ended().unwrap();
    std::fs::write(
        verdict,
        "bug: k.txt:1 | always | the total is wrong\nbug: k.txt:2 | always | the to",
    )
    .unwrap();
    db.execute(
        "UPDATE jobs SET state = 'running', code = NULL, pid = NULL, started = 1,
         data = json_set(data, '$.gone_seen', 1) WHERE id = ?1",
        [n],
    )
    .unwrap();
    t.tick_until(&[], |_| state(&t, &id) == "done");
    let w = points(&t);
    assert_eq!(w["waiting"], 1, "{w}");
    assert_eq!(w["headline"], "the total is wrong", "{w}");
}
