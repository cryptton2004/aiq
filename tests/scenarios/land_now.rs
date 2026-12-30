//! `aiq land-now`: a hotfix lands without its gate, only the owner can do
//! it, and main gets its full run right after.

use crate::common::{self, T};
use serde_json::Value;

/// A tenant with a quick check (`pregate.ctl`), a recheck and `more`.
fn tenant(name: &str, more: &str) -> T {
    let t = T::tenant(name);
    let exe = common::testgate();
    let line = |f: &str| format!("\"{}\" \"ctl:{}\"", exe.display(), t.dir.join(f).display());
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "pregate = {}\nrecheck = {}\n{more}",
        line("pregate.ctl"),
        line("recheck.ctl")
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
    t
}

fn ctl(t: &T, name: &str, text: &str) {
    std::fs::write(t.dir.join(format!("{name}.ctl")), text).unwrap();
}

fn state(t: &T, id: &str) -> Value {
    t.issue(id)["issue"]["state"].clone()
}

fn refused(t: &T, id: &str, why: &str) {
    let main = t.main_sha();
    let o = t.aiq_cfg(&["land-now", id]);
    let e = &o.json["error"];
    assert!(
        e["code"] == "REFUSED" || e["code"] == "CHECK_FAILED",
        "{}",
        o.stdout
    );
    assert!(e["message"].as_str().unwrap().contains(why), "{}", o.stdout);
    assert_eq!(t.main_sha(), main);
}

#[test]
fn a_hotfix_lands_at_once_and_main_is_gated_after() {
    let t = tenant("landnow", "");
    let (a, _) = t.reviewed("A", &[("fix.txt", "x\n")], &["test:A.Ok"]);
    let o = t.aiq_cfg(&["land-now", &a]);
    assert_eq!(o.json["state"], "published", "{}", o.stdout);
    assert_eq!(t.read("fix.txt"), "x\n");
    assert!(t.gate_calls().is_empty());
    assert_eq!(state(&t, &a), "done");
    let notes = t.issue(&a)["notes"].to_string();
    assert!(notes.contains("landed without gate"), "{notes}");
    assert_eq!(t.events(&a, "publish", "published")[0]["by"], "land-now");
    // The quick check ran on exactly what landed.
    let ran = std::fs::read_to_string(t.dir.join("pregate.ctl.calls")).unwrap();
    assert!(ran.contains(&t.main_sha()), "{ran}");
    // Main's full run goes before the next issue's gate.
    let (b, _) = t.reviewed("B", &[("b1.txt", "x\n")], &["test:B.Ok"]);
    let main = t.main_sha();
    t.aiq_cfg(&["tick"]);
    let gates = t.gate_calls();
    assert_eq!(gates.len(), 2, "{gates:?}");
    assert!(gates[0].contains(&main), "{gates:?}");
    assert_eq!(state(&t, &b), "done");
}

#[test]
fn a_hotfix_that_broke_main_comes_back_off_it() {
    let t = tenant("landnowbad", "");
    let red = "redwith bad.txt Far.Away\n";
    let (a, _) = t.reviewed("A", &[("good.txt", "x\n")], &["test:A.Ok"]);
    t.aiq_cfg(&["tick"]);
    assert_eq!(state(&t, &a), "done");
    std::fs::write(t.ctl(), red).unwrap();
    ctl(&t, "recheck", red);
    let (b, _) = t.reviewed("B", &[("bad.txt", "x\n")], &["test:B.Ok"]);
    let o = t.aiq_cfg(&["land-now", &b]);
    assert_eq!(o.json["state"], "published", "{}", o.stdout);
    t.aiq_cfg(&["tick"]);
    assert!(!t.path("bad.txt").exists());
    assert!(t.path("good.txt").exists());
    assert_eq!(state(&t, &b), "ready");
}

#[test]
fn what_makes_it_unsafe_refuses_it() {
    let t = tenant("landnowno", "");
    let (a, _) = t.reviewed("A", &[("s.txt", "mine\n")], &["test:A.Ok"]);
    // Your own uncommitted work is on its path.
    t.write("s.txt", "being edited\n");
    refused(&t, &a, "s.txt");
    assert_eq!(t.read("s.txt"), "being edited\n");
    // Something waits in the publish queue, held by that same path.
    let sha = t.branch_commit("hand", &[("s.txt", "hand\n")]);
    assert_eq!(t.aiq_cfg(&["land", &sha]).json["state"], "held");
    let (b, _) = t.reviewed("B", &[("b1.txt", "x\n")], &["test:B.Ok"]);
    refused(&t, &b, "publish queue");
    std::fs::remove_file(t.path("s.txt")).unwrap();
    t.aiq_cfg(&["land", &sha]);
    // It changes what checks the others.
    let (c, _) = t.reviewed("C", &[("tools/aiq/x.cfg", "x\n")], &["test:C.Ok"]);
    refused(&t, &c, "checks every other change");
    // Its quick check fails.
    ctl(&t, "pregate", "exit 1\nfail Broken.Test\n");
    refused(&t, &b, "quick check failed");
    // A worker asks.
    let cfg = t.cfg().to_string_lossy().to_string();
    let args = ["land-now", &b, "--config", &cfg];
    let o = common::wait(
        t.aiq_cmd(&t.repo, &args, &[("AIQ_JOB_TOKEN", "x")])
            .spawn()
            .unwrap(),
    );
    assert_eq!(o.json["error"]["code"], "REFUSED", "{}", o.stdout);
    // It has no review.
    let id = t.ait_ok(&["add", "APP", "Raw", "--criteria", "it works"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    refused(&t, &id, "cannot land now");
}

#[test]
fn it_allows_a_protected_path_once() {
    let t = tenant("landnowprot", "protected_paths = rules/**\n");
    let (a, _) = t.reviewed("A", &[("rules/a.md", "x\n")], &["test:A.Ok"]);
    ctl(&t, "pregate", "exit 1\n");
    refused(&t, &a, "quick check failed");
    // The word given for that try is gone: the ordinary gate still waits.
    let o = t.aiq_cfg(&["tick"]);
    assert!(o.stdout.contains("protected path"), "{}", o.stdout);
    ctl(&t, "pregate", "");
    let o = t.aiq_cfg(&["land-now", &a]);
    assert_eq!(o.json["state"], "published", "{}", o.stdout);
    assert_eq!(o.json["protected"][0], "rules/a.md");
}

#[test]
fn the_button_lands_it_and_the_page_says_how_it_went() {
    let t = tenant("landnowpage", "");
    let (a, _) = t.reviewed("A", &[("fix.txt", "x\n")], &["test:A.Ok"]);
    let s = t.serve();
    let p = s.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let last = || {
        let v = s.json(&format!("/api/{p}/page/gate?range=24h"));
        v["tables"][0]["rows"][0].clone()
    };
    let until = |done: &dyn Fn() -> bool| {
        let start = std::time::Instant::now();
        while !done() {
            assert!(start.elapsed().as_secs() < 20, "{}", last());
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    ctl(&t, "pregate", "exit 1\n");
    let body = format!(r#"{{"do":"land_now","id":"{a}"}}"#);
    assert_eq!(s.act(&p, &body).0, 200);
    until(&|| last()[5].to_string().contains("quick check failed"));
    ctl(&t, "pregate", "");
    assert_eq!(s.act(&p, &body).0, 200);
    until(&|| state(&t, &a) == "done");
    assert_eq!(t.read("fix.txt"), "x\n");
}
