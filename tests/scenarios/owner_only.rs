//! What is the owner's stays the owner's: a job cannot let its own work
//! through, and only the process aiq started for a job runs it.

use crate::common::{self, T};
use serde_json::Value;

const JOB: &[(&str, &str)] = &[("AIQ_JOB_TOKEN", "x")];

fn db(t: &T) -> rusqlite::Connection {
    let c = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    c.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    c
}

fn refused(o: &Value) -> bool {
    o["error"]["code"] == "REFUSED"
        && o["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("the owner's"))
}

#[test]
fn a_worker_cannot_let_its_own_work_through() {
    let t = T::tenant("owneronly");
    let sha = t.branch_commit("hand", &[("h.txt", "x\n")]);
    let (id, _) = t.reviewed("A", &[("tools/aiq/x.cfg", "x\n")], &["test:A.Ok"]);
    let main = t.main_sha();
    for args in [
        vec!["land", sha.as_str()],
        vec!["allow", id.as_str()],
        vec!["regate", id.as_str()],
        vec!["unpark", id.as_str()],
        vec!["tick"],
    ] {
        let o = t.aiq_env(&args, JOB);
        assert!(refused(&o.json), "{args:?}: {}", o.stdout);
        assert_eq!(o.code, 4);
    }
    assert_eq!(t.aiq_env(&["status"], JOB).code, 0);
    let o = t.aiq_cfg(&["tick"]);
    assert!(o.stdout.contains("protected path"), "{}", o.stdout);
    assert_eq!(t.main_sha(), main);
    // The owner's own word still counts.
    assert_eq!(t.aiq_cfg(&["allow", &id]).code, 0);
    t.aiq_cfg(&["tick"]);
    assert_ne!(t.main_sha(), main);
}

#[test]
fn a_projects_own_checks_cannot_land_work_either() {
    let t = T::tenant("ownercheck");
    let sha = t.branch_commit("hand", &[("h.txt", "x\n")]);
    let exe = common::testgate();
    let line = |f: &str| format!("\"{}\" \"{}\"", exe.display(), t.dir.join(f).display());
    t.with_engine(&format!(
        "workers = 1\ncheck.own = {}\nevidence_check = {}\ncanary_commit = main\n",
        line("own.ctl"),
        line("evidence.ctl"),
    ));
    let ask = format!("aiq {} land {sha}\n", common::BIN);
    for f in ["own.ctl", "evidence.ctl", "gate.ctl"] {
        std::fs::write(t.dir.join(f), &ask).unwrap();
    }
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write a1.txt x\nbuild commit\nbuild check check:own\nverify verdict pass\n",
    )
    .unwrap();
    let id = t.ready("A", "it holds");
    let said = |f: &str| {
        let text = std::fs::read_to_string(t.dir.join(format!("{f}.aiq"))).unwrap_or_default();
        serde_json::from_str::<Value>(&text).unwrap_or_default()
    };
    t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "done");
    for f in ["own.ctl", "evidence.ctl", "gate.ctl"] {
        assert!(refused(&said(f)), "{f}: {}", said(f));
    }
    let on_main = t.git_try(&t.repo, &["merge-base", "--is-ancestor", &sha, "main"]);
    assert_ne!(on_main.code, 0, "the check landed a commit");
}

#[test]
fn a_job_is_run_once_by_its_own_worker() {
    let t = T::tenant("ownerjob");
    t.with_engine("workers = 1\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build waitfile go\nbuild write a1.txt x\nbuild commit\n",
    )
    .unwrap();
    let go = t.dir.join("go").display().to_string();
    let ctl = std::fs::read_to_string(t.dir.join("engine.ctl")).unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        ctl.replace("waitfile go", &format!("waitfile {go}")),
    )
    .unwrap();
    t.ready("A", "it holds");
    t.tick_until(&[], |_| !t.engine_calls().is_empty());
    let (job, token): (i64, String) = db(&t)
        .query_row("SELECT id, token FROM jobs WHERE kind = 'build'", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    let n = job.to_string();
    for tok in ["", "x", token.as_str()] {
        let o = t.aiq_env(&["worker", &n], &[("AIQ_JOB_TOKEN", tok)]);
        assert_eq!(o.json["error"]["code"], "REFUSED", "{tok}: {}", o.stdout);
    }
    assert_eq!(t.engine_calls().len(), 1, "one engine");
    // aiq gave the job up meanwhile: a late end does not bring it back.
    db(&t)
        .execute(
            "UPDATE jobs SET state = 'interrupted',
             data = json_set(data, '$.fail_cause', 'machine') WHERE id = ?1",
            [job],
        )
        .unwrap();
    std::fs::write(t.dir.join("go"), "").unwrap();
    common::agent::wait_for(|| {
        db(&t)
            .query_row("SELECT tokens_in FROM jobs WHERE id = ?1", [job], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .unwrap()
            .is_some()
    });
    let state: String = db(&t)
        .query_row("SELECT state FROM jobs WHERE id = ?1", [job], |r| r.get(0))
        .unwrap();
    assert_eq!(state, "interrupted");
}

#[test]
fn every_file_the_gate_names_is_protected() {
    let t = T::tenant("ownerfiles");
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    let ctl = t.ctl();
    let gate = format!(
        "gate = \"{}\" \"{}\" scripts/gate.sh --config=ci/g.json rules.txt",
        common::testgate().display(),
        ctl.display()
    );
    cfg = cfg
        .lines()
        .map(|l| {
            if l.starts_with("gate =") {
                gate.as_str()
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(t.cfg(), cfg + "\n").unwrap();
    t.write("rules.txt", "r\n");
    t.git(&["add", "-A"]);
    t.git(&["commit", "-q", "-m", "rules"]);
    for (title, file) in [
        ("A", "scripts/gate.sh"),
        ("B", "ci/g.json"),
        ("C", "rules.txt"),
    ] {
        t.reviewed(title, &[(file, "changed\n")], &["test:A.Ok"]);
    }
    let o = t.aiq_cfg(&["tick"]);
    for file in ["scripts/gate.sh", "ci/g.json", "rules.txt"] {
        assert!(
            o.stdout.contains(&format!("protected path {file}")),
            "{file}: {}",
            o.stdout
        );
    }
}

#[test]
fn a_file_a_check_only_looks_at_is_free_to_change() {
    let t = T::tenant("ownerscan");
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "\ncheck.sweep = \"{}\" scripts/sweep.sh scripts/lib/words.txt src/Cart.cs\n",
        common::testgate().display()
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
    let work = |title: &str, file: &str| t.reviewed(title, &[(file, "changed\n")], &["test:X"]).0;
    let script = work("A", "scripts/sweep.sh");
    let helper = work("B", "scripts/lib/words.txt");
    let scanned = work("C", "src/Cart.cs");
    let o = t.aiq_cfg(&["tick"]);
    let row = |id: &str| {
        let rows = o.json["issues"].as_array().unwrap();
        rows.iter().find(|r| r["issue"] == id).cloned()
    };
    for (id, file) in [
        (&script, "scripts/sweep.sh"),
        (&helper, "scripts/lib/words.txt"),
    ] {
        let why = row(id).unwrap()["reason"].to_string();
        assert!(why.contains(&format!("protected path {file}")), "{why}");
    }
    let free = row(&scanned).unwrap_or_default();
    assert_ne!(free["state"], "held", "{}", o.stdout);
    assert!(!t.gate_calls().is_empty(), "{}", o.stdout);
}
