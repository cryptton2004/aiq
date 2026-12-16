//! S4: up to three reviewed issues land in one gate; a red batch is split,
//! and only the issue that is red alone is charged; the gate canary.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

fn notes(t: &T, id: &str) -> Vec<String> {
    t.issue(id)["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["body"].as_str().unwrap_or("").to_string())
        .collect()
}

fn add_cfg(t: &T, line: &str) {
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(line);
    std::fs::write(t.cfg(), cfg).unwrap();
}

#[test]
fn three_reviewed_issues_land_in_one_gate() {
    let t = T::tenant("batch3");
    // The gate writes class-qualified names, one per parameterised row; A's
    // criteria cite the bare method and the class (APP-7-05).
    std::fs::write(
        t.ctl(),
        "nopass\npasskey Cart.Adds(1,\"a\",Fail)\npasskey Cart.Adds(2,\"b\",Pass)\n\
         passkey C.Ok\npasskey D.Ok\n",
    )
    .unwrap();
    let (a, sa) = t.reviewed(
        "A",
        &[("s.txt", "from a\n")],
        &["test:Adds", "test:Cart.Adds"],
    );
    // B conflicts only with A: it waits for the next round, untouched.
    let (b, _) = t.reviewed("B", &[("s.txt", "from b\n")], &["test:B.Ok"]);
    let (c, sc) = t.reviewed("C", &[("c.txt", "c\n")], &["test:C.Ok"]);
    let (d, sd) = t.reviewed("D", &[("d.txt", "d\n")], &["test:D.Ok"]);
    let before = t.main_sha();

    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    for id in [&a, &c, &d] {
        assert_eq!(row(&o, id)["state"], "published", "{}", o.stdout);
        assert_eq!(t.issue(id)["issue"]["state"], "done");
    }
    let rb = row(&o, &b);
    assert_eq!(rb["state"], "waiting", "{}", o.stdout);
    let why = rb["reason"].as_str().unwrap();
    assert!(why.contains(&format!("conflicts with {a}")), "{why}");
    assert_eq!(notes(&t, &b).len(), 1, "nothing is written on B");

    // One gate, on the last merge of the chain, with every cited test.
    let main = t.main_sha();
    assert_eq!(
        t.gate_calls(),
        vec![format!("head={main} cited=Adds Cart.Adds C.Ok D.Ok")]
    );
    // main is a chain of one proof merge per issue, in order.
    assert_eq!(t.git(&["rev-parse", "main^2"]), sd);
    assert_eq!(t.git(&["rev-parse", "main^1^2"]), sc);
    assert_eq!(t.git(&["rev-parse", "main^1^1^2"]), sa);
    assert_eq!(t.git(&["rev-parse", "main^1^1^1"]), before);
    for (n, id) in [(0, &d), (1, &c), (2, &a)] {
        let msg = t.git(&["log", "-1", "--format=%B", &format!("main~{n}")]);
        assert!(
            msg.trim_end().ends_with(&format!("Issue-ID: {id}")),
            "{msg}"
        );
    }
    assert_eq!(t.read("s.txt"), "from a\n");
    // Every member's landing is one event naming its merge and who published.
    for (n, id) in [(0, &d), (1, &c), (2, &a)] {
        let ev = t.events(id, "publish", "published");
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0]["by"], "gate");
        assert_eq!(ev[0]["batch"], 3);
        assert_eq!(
            ev[0]["merge"].as_str().unwrap(),
            t.git(&["rev-parse", &format!("main~{n}")])
        );
    }

    // Next round: B now conflicts with main itself, so it goes back for rework.
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &b)["state"], "refused", "{}", o.stdout);
    assert_eq!(row(&o, &b)["cause"], "conflict");
    assert_eq!(t.gate_calls().len(), 1);
    // Later ticks write no second landing event.
    for id in [&a, &c, &d] {
        assert_eq!(t.events(id, "publish", "published").len(), 1);
    }
}

#[test]
fn a_red_batch_is_split_and_only_the_red_issue_is_charged() {
    let t = T::tenant("split");
    std::fs::write(t.ctl(), "redif bad.txt\n").unwrap();
    let (a, sa) = t.reviewed("A", &[("x.txt", "x\n")], &["test:A.Ok"]);
    let (b, sb) = t.reviewed("B", &[("bad.txt", "b\n")], &["test:B.Ok"]);
    let (c, sc) = t.reviewed("C", &[("y.txt", "y\n")], &["test:C.Ok"]);

    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    // A,B,C red; A alone green and published; B,C on the new main is the
    // tree just gated red, so the cache splits it with no gate; B alone red;
    // C alone green.
    let calls = t.gate_calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls[0].ends_with("cited=A.Ok B.Ok C.Ok"), "{calls:?}");
    assert!(calls[1].ends_with("cited=A.Ok"), "{calls:?}");
    assert!(calls[2].ends_with("cited=B.Ok"), "{calls:?}");
    assert!(calls[3].ends_with("cited=C.Ok"), "{calls:?}");
    assert_eq!(row(&o, &a)["state"], "published", "{}", o.stdout);
    assert_eq!(row(&o, &c)["state"], "published", "{}", o.stdout);
    let rb = row(&o, &b);
    assert_eq!(rb["state"], "refused", "{}", o.stdout);
    assert_eq!(rb["cause"], "gate-red");
    assert_eq!(rb["to"], "ready");
    assert_eq!(t.issue(&b)["issue"]["state"], "ready");
    let refusals: Vec<String> = notes(&t, &b)
        .into_iter()
        .filter(|n| n.starts_with("finish refused"))
        .collect();
    assert_eq!(
        refusals.len(),
        1,
        "charged once, for its own red: {refusals:?}"
    );
    assert!(refusals[0].contains("bad.txt"), "{}", refusals[0]);
    for id in [&a, &c] {
        let n = notes(&t, id);
        assert!(
            !n.iter().any(|n| n.starts_with("finish refused")),
            "{id} is never charged for the batch: {n:?}"
        );
        assert_eq!(t.issue(id)["issue"]["state"], "done");
    }
    // main: A, then C; B is not on it, and its branch is kept for rework.
    assert_eq!(t.git(&["rev-parse", "main^2"]), sc);
    assert_eq!(t.git(&["rev-parse", "main^1^2"]), sa);
    assert!(!t.path("bad.txt").exists());
    assert_eq!(t.git(&["rev-parse", &format!("task/{b}")]), sb);

    // B's own gate went red and was charged: after its rework it is gated
    // alone until it goes green, and the healthy D and E batch without it
    // (one issue rode in four red batches in one morning, 2026-12-04).
    let wt = t.dir.join(format!("wt-task-{b}"));
    std::fs::write(wt.join("more.txt"), "still not fixed\n").unwrap();
    t.git_in(&wt, &["add", "-A"]);
    t.git_in(&wt, &["commit", "-q", "-m", "rework"]);
    let sb2 = t.git_in(&wt, &["rev-parse", "HEAD"]);
    t.submit(&b, &sb2, &["test:B.Ok"]);
    let rev = t.ait_ok(&[
        "add",
        "APP",
        &format!("Review {b} again"),
        "--type",
        "review",
        "--parent",
        &b,
    ])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.ait_ok(&["claim", &rev, "--as", "r1"]);
    t.ait_ok(&[
        "done",
        &rev,
        "--summary",
        "ok",
        "--gen",
        "1",
        "--ran",
        "opus, high",
        "--as",
        "r1",
    ]);
    let (d, _) = t.reviewed("D", &[("d.txt", "d\n")], &["test:D.Ok"]);
    let (e, _) = t.reviewed("E", &[("e.txt", "e\n")], &["test:E.Ok"]);
    let o = t.aiq_cfg(&["tick"]);
    let calls = t.gate_calls();
    assert_eq!(calls.len(), 6, "{calls:?}");
    assert!(calls[4].ends_with("cited=B.Ok"), "{calls:?}");
    assert!(calls[5].ends_with("cited=D.Ok E.Ok"), "{calls:?}");
    assert_eq!(row(&o, &b)["state"], "refused", "{}", o.stdout);
    assert_eq!(row(&o, &d)["state"], "published", "{}", o.stdout);
    assert_eq!(row(&o, &e)["state"], "published", "{}", o.stdout);
}

#[test]
fn the_canary_raises_an_alarm_when_the_gate_passes_a_known_bad_commit() {
    let t = T::tenant("canary");
    std::fs::write(t.ctl(), "redif bad.txt\n").unwrap();
    let bad = t.branch_commit("canary", &[("bad.txt", "known bad\n")]);
    add_cfg(&t, "canary_commit = canary\ncanary_hours = 0\n");

    // The gate fails the known-bad commit, as it should: nothing to see.
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["canary"]["state"], "ok", "{}", o.stdout);
    assert_eq!(t.gate_calls(), vec![format!("head={bad} cited=")]);
    let s = t.aiq_cfg(&["status"]);
    assert_eq!(s.json["needs_you"], serde_json::json!([]));

    // The gate is broken (it passes everything): the owner is told.
    std::fs::write(t.ctl(), "").unwrap();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.json["canary"]["state"], "alarm", "{}", o.stdout);
    let s = t.aiq_cfg(&["status"]);
    assert_eq!(s.json["needs_you"][0]["kind"], "canary", "{}", s.stdout);
    let text = t.aiq(&["status", "--config", &t.cfg().to_string_lossy()]);
    assert_eq!(text.code, 0);
    // The alarm stays until the gate fails the canary again; main is untouched.
    std::fs::write(t.ctl(), "redif bad.txt\n").unwrap();
    assert_eq!(t.aiq_cfg(&["tick"]).json["canary"]["state"], "ok");
    assert_eq!(
        t.aiq_cfg(&["status"]).json["needs_you"],
        serde_json::json!([])
    );
    assert_eq!(t.git(&["log", "-1", "--format=%s", "main"]), "init");
}

#[test]
fn a_split_batch_is_logged_once_while_its_solo_gate_waits() {
    // A red batch's solo gate waited for memory, and every tick replayed
    // the cached red and logged "batch split" again (2026-12-16). The
    // split is logged once per tree. A build runs throughout, so the solo
    // gate has a reason to wait.
    let t = T::tenant("splitonce");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    let done = t.dir.join("build-ends");
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!("on 1 build waitfile {}\n", done.display()),
    )
    .unwrap();
    t.ready("Busy", "it is built");
    crate::workers::tick_starting_a_build(&t);
    let go = t.dir.join("release");
    std::fs::write(
        t.ctl(),
        format!("waitfile {}\nredif bad.txt\n", go.display()),
    )
    .unwrap();
    let (a, _) = t.reviewed("A", &[("x.txt", "x\n")], &["test:A.Ok"]);
    let (b, _) = t.reviewed("B", &[("bad.txt", "b\n")], &["test:B.Ok"]);
    let c = t.cfg().to_string_lossy().to_string();
    let tick = t
        .aiq_cmd(&t.repo, &["tick", "--config", &c], &[])
        .spawn()
        .unwrap();
    // While the batch gate runs, this PC runs short of memory.
    let start = std::time::Instant::now();
    while t.gate_calls().is_empty() {
        assert!(start.elapsed().as_secs() < 20, "the batch gate never ran");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    for ago in [61_000, 1_000] {
        db.execute(
            "INSERT INTO samples(at_ms, project, data) VALUES (?1, '*', ?2)",
            rusqlite::params![now - ago, r#"{"mem": 80, "commit_free_mb": 9000}"#],
        )
        .unwrap();
    }
    std::fs::write(&go, "").unwrap();
    let o = common::wait(tick);
    for id in [&a, &b] {
        assert_eq!(row(&o, id)["state"], "waiting", "{}", o.stdout);
    }
    let splits = || -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'batch' AND to_state = 'split'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(splits(), 1);
    // The next ticks replay the cached red and split again: no new line.
    for _ in 0..2 {
        let o = t.aiq_cfg(&["tick"]);
        assert_eq!(row(&o, &a)["state"], "waiting", "{}", o.stdout);
    }
    assert_eq!(splits(), 1);
    assert_eq!(t.gate_calls().len(), 1, "no gate ran again");
    std::fs::write(&done, "").unwrap();
}
