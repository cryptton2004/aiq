//! `aiq gate-next`: one issue is gated before the others, alone, and the
//! others still get their turn.

use crate::common::{self, T};

fn state(o: &common::Out, id: &str) -> String {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))["state"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// `names`, each reviewed and citing `test:<name>.Ok`.
fn reviewed(t: &T, names: &[&str]) -> Vec<String> {
    names
        .iter()
        .map(|n| {
            let file = format!("f{}.txt", n.to_lowercase());
            t.reviewed(n, &[(&file, "x\n")], &[&format!("test:{n}.Ok")])
                .0
        })
        .collect()
}

fn cited(t: &T) -> Vec<String> {
    t.gate_calls()
        .iter()
        .map(|l| l.split("cited=").nth(1).unwrap_or("").to_string())
        .collect()
}

#[test]
fn a_marked_issue_is_gated_alone_before_the_others() {
    let t = T::tenant("gatenext");
    let ids = reviewed(&t, &["A", "B", "C"]);
    let o = t.aiq_cfg(&["gate-next", &ids[2]]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["gate_next"], true);
    let o = t.aiq_cfg(&["tick"]);
    for id in &ids {
        assert_eq!(state(&o, id), "published", "{}", o.stdout);
    }
    assert_eq!(cited(&t), ["C.Ok", "A.Ok B.Ok"]);
    // The mark ends with the landing, and a landed issue takes none.
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.events(&ids[2], "gate-next", "ended").len(), 1);
    let o = t.aiq_cfg(&["gate-next", &ids[2]]);
    assert_eq!(o.json["error"]["code"], "REFUSED", "{}", o.stdout);
}

#[test]
fn after_two_marked_gates_the_others_get_one() {
    let t = T::tenant("gatenextfair");
    let ids = reviewed(&t, &["A", "B", "C", "D", "E"]);
    // The oldest mark goes first, whatever the issues' own order.
    for n in [4, 3, 2] {
        assert_eq!(t.aiq_cfg(&["gate-next", &ids[n]]).code, 0);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(cited(&t), ["E.Ok", "D.Ok", "A.Ok B.Ok", "C.Ok"]);
}

#[test]
fn a_mark_changes_no_check_and_a_red_gate_ends_it() {
    let t = T::tenant("gatenextred");
    std::fs::write(t.ctl(), "redwith fb.txt B.Ok\n").unwrap();
    let ids = reviewed(&t, &["A", "B"]);
    assert_eq!(t.aiq_cfg(&["gate-next", &ids[1]]).code, 0);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(state(&o, &ids[1]), "refused", "{}", o.stdout);
    assert_eq!(state(&o, &ids[0]), "published", "{}", o.stdout);
    t.aiq_cfg(&["tick"]);
    let o = t.aiq_cfg(&["gate-next", &ids[1], "--off"]);
    assert_eq!(o.json["error"]["code"], "NOTHING_TO_DO", "{}", o.stdout);
}

#[test]
fn an_issue_marked_while_a_batch_is_gated_goes_before_the_rest() {
    // The batch is red, so its members would each take a gate of their own
    // before anything new: the issue marked meanwhile goes in between.
    let t = T::tenant("gatenextmid");
    let go = t.dir.join("go");
    std::fs::write(
        t.ctl(),
        format!("waitfile {}\nredwith fa.txt X.Fails\n", go.display()),
    )
    .unwrap();
    let ids = reviewed(&t, &["A", "B", "C"]);
    let c = t.cfg().to_string_lossy().to_string();
    let tick = t
        .aiq_cmd(&t.repo, &["tick", "--config", &c], &[])
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while t.gate_calls().is_empty() {
        assert!(start.elapsed().as_secs() < 20, "the batch gate never ran");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let d = reviewed(&t, &["D"]).remove(0);
    assert_eq!(t.aiq_cfg(&["gate-next", &d]).code, 0);
    std::fs::write(&go, "").unwrap();
    let o = common::wait(tick);
    assert_eq!(state(&o, &ids[2]), "waiting", "{}", o.stdout);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(state(&o, &d), "published", "{}", o.stdout);
    let gates = cited(&t);
    assert_eq!(gates[0], "A.Ok B.Ok C.Ok", "{gates:?}");
    assert_eq!(gates[1], "D.Ok", "{gates:?}");
}

#[test]
fn the_gate_page_marks_an_issue_and_a_worker_cannot() {
    let t = T::tenant("gatenextpage");
    let ids = reviewed(&t, &["A", "B"]);
    let s = t.serve();
    let p = s.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let turn = || {
        let v = s.json(&format!("/api/{p}/page/gate?range=24h"));
        let rows = v["tables"][0]["rows"].as_array().unwrap().clone();
        let r = rows.iter().find(|r| r[0] == ids[1].as_str()).unwrap();
        (r[2].to_string(), r[3]["do"].to_string())
    };
    assert_eq!(turn().1, "\"gate_next\"");
    let (code, v) = s.act(&p, &format!(r#"{{"do":"gate_next","id":"{}"}}"#, ids[1]));
    assert_eq!(code, 200, "{v}");
    assert_eq!(
        turn(),
        ("\"next, alone\"".into(), "\"gate_next_off\"".into())
    );
    let c = t.cfg().to_string_lossy().to_string();
    let o = common::wait(
        t.aiq_cmd(
            &t.repo,
            &["gate-next", &ids[0], "--config", &c],
            &[("AIQ_JOB_TOKEN", "x")],
        )
        .spawn()
        .unwrap(),
    );
    assert_eq!(o.json["error"]["code"], "REFUSED", "{}", o.stdout);
}
