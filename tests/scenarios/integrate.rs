//! S2: a reviewed issue merges with no session open. Each test runs the real
//! aiq binary and the real ait (AIT_EXE) against a temporary repository,
//! with a scripted gate (examples/testgate.rs).

use crate::common::{self, T};

fn ctl(t: &T, script: &str) {
    std::fs::write(t.ctl(), script).unwrap();
}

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

#[test]
fn reviewed_issue_merges_with_no_session_open() {
    let t = T::tenant("merges");
    let (id, sha) = t.reviewed(
        "Add the thing",
        &[("thing.txt", "t\n")],
        &["test:Thing.Works", "done in code"],
    );
    // A holdout command, whose checks workers never see, runs after the
    // gate; red, it refuses the issue like a red gate.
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
    std::fs::write(&hold, "exit 1\nfail Secret.Check\n").unwrap();
    // The gate reports its tests' times (test-times.txt), 25 of them.
    ctl(&t, "times 25\n");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["cause"], "gate-red", "{}", o.stdout);
    let n = notes(&t, &id);
    assert!(n.last().unwrap().contains("holdout:Secret.Check"), "{n:?}");
    std::fs::write(&hold, "times 2\n").unwrap();
    t.submit(&id, &sha, &["test:Thing.Works", "done in code"]);

    // main moves on meanwhile, so aiq has to merge, not fast-forward.
    t.write("other.txt", "o\n");
    t.git(&["add", "other.txt"]);
    t.git(&["commit", "-qm", "owner work"]);
    let before = t.main_sha();

    // One tick of `aiq run`, as the scheduled service runs it.
    let o = t.aiq_cfg(&["run", "--ticks", "1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let tick: serde_json::Value = serde_json::from_str(o.stdout.lines().next().unwrap()).unwrap();
    let r = tick["pass"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["issue"] == id)
        .unwrap();
    assert_eq!(r["state"], "published", "{}", o.stdout);

    // main is the proof merge: main then the task tip, the gated tree.
    let main = t.main_sha();
    assert_eq!(t.git(&["rev-parse", "main^1"]), before);
    assert_eq!(t.git(&["rev-parse", "main^2"]), sha);
    let msg = t.git(&["log", "-1", "--format=%B", "main"]);
    assert!(
        msg.starts_with(&format!("Merge {id}: Add the thing")),
        "{msg}"
    );
    assert!(msg.contains("1. criterion 1: test:Thing.Works"), "{msg}");
    assert!(msg.contains("by r1 (opus, high): looks right"), "{msg}");
    assert!(
        msg.trim_end().ends_with(&format!("Issue-ID: {id}")),
        "{msg}"
    );
    assert_eq!(t.read("thing.txt"), "t\n");
    assert_eq!(t.read("other.txt"), "o\n");
    // The gate ran on exactly that commit, with the cited test.
    assert_eq!(
        t.gate_calls().last().unwrap(),
        &format!("head={main} cited=Thing.Works")
    );
    let holdout = std::fs::read_to_string(t.dir.join("holdout.ctl.calls")).unwrap();
    assert!(
        holdout.ends_with(&format!("head={main} cited=Thing.Works\n")),
        "{holdout}"
    );

    // Done in ait with the proof; the task worktree and branch are gone.
    let issue = t.issue(&id);
    assert_eq!(issue["issue"]["state"], "done");
    assert!(
        issue["issue"]["summary"]
            .as_str()
            .unwrap()
            .contains("Reviews:")
    );
    assert_eq!(t.git(&["branch", "--list", &format!("task/{id}")]), "");
    assert!(!t.dir.join(format!("wt-task-{id}")).exists());
    // Nothing left to do.
    assert_eq!(t.aiq_cfg(&["tick"]).code, 6);

    // Gate time: the green run keeps its tests' total, their count (the
    // passing holdout's under `holdout:`) and its 20 slowest; the holdout's
    // own time is in the run's.
    let ev = t.events(&id, "gate", "green");
    let ev = ev.last().unwrap();
    assert_eq!(ev["tests_timed"], 27, "{ev}");
    assert_eq!(ev["test_seconds"], 341.5, "{ev}");
    let slowest = ev["slowest"].as_array().unwrap();
    assert_eq!(slowest.len(), 20, "{ev}");
    assert_eq!(slowest[0], serde_json::json!(["Times.T25", 25.5]));
    assert_eq!(slowest[19], serde_json::json!(["Times.T6", 6.5]));
    assert!(ev["holdout_seconds"].is_u64(), "{ev}");
    // The Gate page: one ship of two runs (the red holdout, then green),
    // the issue's gate time, the day's row and the slowest tests.
    {
        let s = t.serve();
        let p = s.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let v = s.json(&format!("/api/{p}/page/gate?range=24h"));
        let tables = v["tables"].as_array().unwrap();
        let rows = |title: &str| {
            tables
                .iter()
                .find(|t| t["title"] == title)
                .unwrap_or_else(|| panic!("no {title}: {v}"))["rows"]
                .as_array()
                .unwrap()
                .clone()
        };
        let ships = rows("Ships");
        assert_eq!(ships.len(), 1, "{v}");
        assert_eq!(ships[0][1], serde_json::json!([id]));
        assert_eq!(ships[0][2], 2, "{v}");
        let issues = rows("Issues by gate time");
        assert_eq!(issues[0][0], id.as_str());
        assert_eq!(issues[0][2], 2);
        assert_eq!(issues[0][3], 1);
        assert_eq!(issues[0][4], "yes");
        let day = rows("Gate time per day (UTC)");
        assert_eq!(day[0][1], 2, "today first: {v}");
        assert_eq!(day[0][5], 1, "{v}");
        let slow = rows("Slowest tests");
        assert_eq!(slow[0][0], "Times.T25", "{v}");
        assert_eq!(slow[0][3], 2, "seen in both runs: {v}");
        assert!(
            v["cards"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["label"] == "Per landed issue" && c["value"] != "-"),
            "{v}"
        );
        assert_eq!(rows("Red gate time by recorded cause").len(), 1, "{v}");
    }

    // A task worktree an earlier publish could not remove (APP-7-05:
    // "Filename too long"), with build output in it, goes on the next tick.
    let left = t.dir.join("demo.worktrees").join(format!("task-{id}"));
    let l = left.to_string_lossy().to_string();
    t.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        &format!("task/{id}"),
        &l,
        "main",
    ]);
    std::fs::write(left.join("output.dat"), "x\n").unwrap();
    let o = t.aiq_cfg(&["tick"]);
    assert!(!left.exists(), "{}", o.stdout);
    assert_eq!(t.git(&["branch", "--list", &format!("task/{id}")]), "");

    // An interactive session works an issue by hand through aiq's paths.
    let hand = t.ready("By hand", "it works");
    t.ait_ok(&["edit", &hand, "--labels", "risk-low"]);
    let o = t.aiq_cfg(&["start", &hand, "--as", "me-1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let dir = std::path::PathBuf::from(o.json["dir"].as_str().unwrap());
    let g = o.json["generation"].as_str().unwrap().to_string();
    let brief = std::fs::read_to_string(o.json["brief"].as_str().unwrap()).unwrap();
    assert!(brief.contains("1. it works"), "{brief}");
    let o = t.aiq_cfg(&["submit", &hand, "--as", "me-1"]);
    assert_eq!(o.code, 4, "nothing committed yet: {}", o.stdout);
    std::fs::write(dir.join("hand.txt"), "h\n").unwrap();
    t.git_in(&dir, &["add", "hand.txt"]);
    t.git_in(&dir, &["commit", "-qm", "by hand"]);
    t.ait_ok(&[
        "criteria",
        &hand,
        "--check",
        "1",
        "--evidence",
        "test:Hand.Works",
        "--gen",
        &g,
        "--as",
        "me-1",
    ]);
    let o = t.aiq_cfg(&["submit", &hand, "--as", "me-1"]);
    assert_eq!(o.json["state"], "submitted", "{}", o.stdout);
    assert_eq!(t.issue(&hand)["issue"]["state"], "in_review");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &hand)["state"], "published", "{}", o.stdout);
    assert_eq!(t.read("hand.txt"), "h\n");

    // `aiq push` puts main on origin, and never from inside a worker.
    let origin = t.dir.join("origin.git");
    t.git(&["init", "-q", "--bare", origin.to_str().unwrap()]);
    t.git(&["remote", "add", "origin", origin.to_str().unwrap()]);
    let o = t.aiq_env(&["push"], &[("AIQ_JOB_TOKEN", "x")]);
    assert_eq!(o.code, 4, "{}", o.stdout);
    let o = t.aiq_cfg(&["push"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(
        t.git_in(&origin, &["rev-parse", "refs/heads/main"]),
        t.main_sha()
    );
}

#[test]
fn open_review_waits_and_writes_nothing() {
    let t = T::tenant("openreview");
    let (id, _) = t.reviewed("One", &[("one.txt", "1\n")], &["test:One"]);
    t.ait_ok(&[
        "add",
        "APP",
        "Second review",
        "--type",
        "review",
        "--parent",
        &id,
    ]);
    let main = t.main_sha();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(row(&o, &id)["state"], "waiting");
    assert!(
        row(&o, &id)["reason"]
            .as_str()
            .unwrap()
            .contains("open reviews")
    );
    assert_eq!(t.main_sha(), main);
    assert!(t.gate_calls().is_empty());
    assert_eq!(notes(&t, &id).len(), 1, "only the submit note");

    // S9 dry run: an issue submitted while its id group was full got no
    // review (ait numbers a child in its parent's group) and sat in review.
    // aiq adds the missing review in the newest group with room.
    let full = "APP-005-00";
    t.ait_ok(&["add", full, "Full group", "--criteria", "criterion 1"]);
    for n in 1..=99 {
        t.ait_ok(&["add", &format!("APP-005-{n:02}"), "Filler"]);
    }
    let sha = t.branch_commit(&format!("task/{full}"), &[("full.txt", "1\n")]);
    t.submit(full, &sha, &["test:Full"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let r = row(&o, full);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    let rev = r["review"].as_str().unwrap().to_string();
    assert!(!rev.starts_with("APP-005-"), "{rev}");
    assert_eq!(t.issue(&rev)["issue"]["parent"], full);
    let o = t.aiq_cfg(&["tick"]);
    assert!(
        row(&o, full)["reason"]
            .as_str()
            .unwrap()
            .contains("open reviews")
    );
}

#[test]
fn red_gate_sends_it_back_then_blocks_on_the_repeat_and_a_shared_red_is_mains() {
    let t = T::tenant("red");
    ctl(&t, "exit 1\nfail Thing.Works\n");
    let (id, sha) = t.reviewed("Red", &[("r.txt", "r\n")], &["test:Thing.Works"]);
    let main = t.main_sha();
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["state"], "refused", "{}", o.stdout);
    assert_eq!(r["cause"], "gate-red");
    assert_eq!(r["to"], "ready");
    assert_eq!(t.main_sha(), main);
    let issue = t.issue(&id);
    assert_eq!(issue["issue"]["state"], "ready");
    let n = notes(&t, &id);
    let last = n.last().unwrap();
    assert!(
        last.starts_with("finish refused [gate-red]: gate red: 1 failed: Thing.Works (exit 1)"),
        "{last}"
    );
    // The branch is kept for the rework.
    assert_eq!(t.git(&["rev-parse", &format!("task/{id}")]), sha);

    // Submitted again unchanged: the second red for the same cause blocks
    // it and wakes the owner.
    t.submit(&id, &sha, &["test:Thing.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["to"], "blocked", "{}", o.stdout);
    let issue = t.issue(&id);
    assert_eq!(issue["issue"]["state"], "blocked");
    let reason = issue["issue"]["reason"].as_str().unwrap();
    assert!(reason.ends_with(" wake: owner"), "{reason}");
    // The owner reads which test failed again and on which commit.
    assert!(
        reason.contains("the same failure again: Thing.Works failed again"),
        "{reason}"
    );
    assert!(
        reason.contains(&format!("commits gated: {}", &sha[..10])),
        "{reason}"
    );

    // Another issue red on the same test, which neither change touches:
    // aiq gates main itself, and main is red. Nobody is charged; integration
    // waits for the fix aiq filed, and status says main is red.
    let (y, _) = t.reviewed("Other", &[("y.txt", "y\n")], &["test:Thing.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &y);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    let why = r["reason"].as_str().unwrap();
    assert!(why.starts_with("main is red (Thing.Works)"), "{why}");
    assert_eq!(t.issue(&y)["issue"]["state"], "in_review");
    let s = t.aiq_cfg(&["status"]);
    let bug = s.json["main_red"]["bug"].as_str().unwrap().to_string();
    let b = t.issue(&bug);
    assert_eq!(b["issue"]["state"], "ready", "{b}");
    assert_eq!(b["issue"]["priority"], "P0");
    let gates = t.gate_calls().len();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &y)["state"], "waiting", "{}", o.stdout);
    assert_eq!(
        t.gate_calls().len(),
        gates,
        "no gate while main has not moved"
    );

    // The owner fixes main: main is gated green again, and the other lands.
    ctl(&t, "");
    let fix = t.branch_commit("fix", &[("fix.txt", "f\n")]);
    t.aiq_cfg(&["land", &fix]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &y)["state"], "published", "{}", o.stdout);
    assert!(t.aiq_cfg(&["status"]).json["main_red"].is_null());
    assert_eq!(t.issue(&bug)["issue"]["state"], "dropped");
}

#[test]
fn gate_steps_that_test_the_wrong_thing_or_the_size_are_named() {
    let t = T::tenant("red");
    // An issue blocked by the same red twice, as the scene above leaves it.
    ctl(&t, "exit 1\nfail Thing.Works\n");
    let (id, sha) = t.reviewed("Red", &[("r.txt", "r\n")], &["test:Thing.Works"]);
    t.aiq_cfg(&["tick"]);
    t.submit(&id, &sha, &["test:Thing.Works"]);
    t.aiq_cfg(&["tick"]);
    assert_eq!(t.issue(&id)["issue"]["state"], "blocked");
    ctl(&t, "");
    // main moves on past the blocked branch's base, as the owner's fix
    // did there.
    let before = t.main_sha();
    let fix = t.branch_commit("fix", &[("fix.txt", "f\n")]);
    t.aiq_cfg(&["land", &fix]);
    t.aiq_cfg(&["tick"]);
    assert_ne!(t.main_sha(), before, "main moved");

    // Incident 2026-12-01 (OPS-100-66 and OPS-100-67): a gate step ran an
    // ait.exe without the project's ait config, so every old done issue
    // looked unmerged and two good changes were blocked. The owner gates it
    // again on the branch it has, with no rebuild; the gate is handed the
    // configured ait as AIT_EXE, whatever AIT_EXE the shell had.
    let o = t.aiq_cfg(&["regate", "APP-99-99"]);
    assert_ne!(o.code, 0, "{}", o.stdout);
    let gates = t.gate_calls().len();
    let o = t.aiq_cfg(&["regate", &id]);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["state"], "in_review");
    assert_eq!(o.json["tip"], sha);
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");
    let o = t.aiq_cfg(&["regate", &id]);
    assert_eq!(o.code, 4, "only a red gate's refusal: {}", o.stdout);
    assert_eq!(o.json["error"]["code"], "REFUSED");
    let o = t.aiq_env(&["tick"], &[("AIT_EXE", "/nowhere/ait")]);
    assert_eq!(row(&o, &id)["state"], "published", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), gates + 1, "gated once more");
    assert_eq!(t.git(&["rev-parse", "main^2"]), sha, "the same commit");
    assert_eq!(
        std::fs::read_to_string(t.dir.join("gate.ctl.ait")).unwrap(),
        common::ait_exe()
    );

    // Standalone (2026-12-02: the owner asked why aiq is copied into each
    // project and run from there). One aiq, started from its own folder,
    // serves a registered project with the ait linked at registration;
    // neither the config nor the shell names an ait. A relative --ait is
    // from where the command runs, and is kept as an absolute path.
    let full = std::fs::read_to_string(t.cfg()).unwrap();
    let no_ait: String = full
        .lines()
        .filter(|l| !l.starts_with("ait ="))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(t.cfg(), &no_ait).unwrap();
    let exe = std::path::Path::new(&common::ait_exe()).to_path_buf();
    let linked = t.dir.join("tools").join(exe.file_name().unwrap());
    std::fs::create_dir_all(linked.parent().unwrap()).unwrap();
    std::fs::copy(&exe, &linked).unwrap();
    let rel = format!("tools/{}", exe.file_name().unwrap().to_string_lossy());
    let root = t.repo.to_string_lossy().to_string();
    let cfg = t.cfg().to_string_lossy().to_string();
    let away = |args: &[&str]| {
        common::wait(
            t.aiq_cmd(&t.dir, args, &[("AIT_EXE", "/nowhere/ait")])
                .spawn()
                .unwrap(),
        )
    };
    let o = away(&["project", "add", "nowhere", "--ait", "tools/none.exe"]);
    assert_ne!(o.code, 0, "{}", o.stdout);
    let o = away(&[
        "project",
        "add",
        &root,
        "--name",
        "demo",
        "--ait",
        "tools/none.exe",
    ]);
    assert_eq!(o.code, 3, "a missing --ait is refused: {}", o.stdout);
    let o = away(&["project", "add", &root, "--name", "demo", "--ait", &rel]);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["ait_from"], "registry", "{}", o.stdout);
    assert_eq!(
        std::path::Path::new(o.json["ait"].as_str().unwrap()),
        linked,
        "{}",
        o.stdout
    );
    let (s, _) = t.reviewed("Standalone", &[("s.txt", "s\n")], &["test:S.Works"]);
    let o = away(&["tick", "--project", "demo", "--config", &cfg]);
    assert_eq!(
        row(&o, &s)["state"],
        "published",
        "{} {}",
        o.stdout,
        o.stderr
    );
    let handed = || std::fs::read_to_string(t.dir.join("gate.ctl.ait")).unwrap();
    assert_eq!(
        std::path::Path::new(&handed()),
        linked,
        "the gate is handed the linked ait"
    );
    // Cleared, the config's `ait` applies again; a relative one is from the
    // project's checkout, wherever aiq runs.
    let o = away(&["project", "add", &root, "--ait", "off"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    std::fs::write(t.cfg(), format!("{no_ait}ait = ../{rel}\n")).unwrap();
    let (c, _) = t.reviewed("Config ait", &[("c.txt", "c\n")], &["test:C.Works"]);
    let o = away(&["tick", "--project", "demo", "--config", &cfg]);
    assert_eq!(
        row(&o, &c)["state"],
        "published",
        "{} {}",
        o.stdout,
        o.stderr
    );
    assert!(
        std::path::Path::new(&handed()).is_absolute(),
        "{}",
        handed()
    );
    assert!(std::path::Path::new(&handed()).is_file(), "{}", handed());
    std::fs::write(t.cfg(), &full).unwrap();

    // Incident 2026-12-01 (OPS-100-68): a size gate the branch failed went
    // to the owner as "gate red (exit 1)". The reason now names the step
    // and its first error, the builder gets it as rework, and the gate job's
    // digest says red with that step.
    ctl(
        &t,
        "exit 1\nsay   ok     Restore (0:07)\nsay   FAIL   Size gate (0:26, exit 1)\n\
         say === Size gate: FAIL; the last 80 lines of logs/Size-gate.log ===\n\
         say SIZE GATE: grew: big.spec.ts 2469 lines (allowed 2459)\n",
    );
    let (z, _) = t.reviewed("Size", &[("z.txt", "z\n")], &["test:Size.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &z);
    assert_eq!(r["to"], "ready", "{}", o.stdout);
    let why = r["reason"].as_str().unwrap();
    assert!(
        why.starts_with(
            "gate red at Size gate: SIZE GATE: grew: big.spec.ts 2469 lines (allowed 2459) (exit 1)"
        ),
        "{why}"
    );
    // The gate job's digest: red, at that step (the last gate job).
    let d = (1..200)
        .map(|n| t.aiq_cfg(&["log", &n.to_string(), "--digest"]))
        .take_while(|d| d.code == 0)
        .filter(|d| d.json["kind"] == "gate")
        .last()
        .unwrap();
    assert_eq!(d.json["state"], "failed", "{}", d.stdout);
    assert_eq!(d.json["step"], "Size gate", "{}", d.stdout);
}

#[test]
fn a_red_that_is_the_machines_or_another_checks_is_not_charged() {
    let t = T::tenant("red");

    // A red that is the machine's (LocalDB not starting) is not charged:
    // the issue stays in review and is gated again later, by itself.
    ctl(
        &t,
        "exit 1\nsay   FAIL   Test (Application) (1:02, exit 1)\n\
         say === Test (Application): FAIL; the last lines ===\n\
         say SqlException: error 50 - Local Database Runtime error occurred. Cannot create an automatic instance. LocalDB\n",
    );
    let (e, _) = t.reviewed("Env", &[("e.txt", "e\n")], &["test:Env.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &e);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert_eq!(r["cause"], "gate-environment", "{}", o.stdout);
    assert_eq!(t.issue(&e)["issue"]["state"], "in_review");
    assert!(
        !notes(&t, &e)
            .iter()
            .any(|n| n.starts_with("finish refused"))
    );
    let gates = t.gate_calls().len();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &e)["state"], "waiting", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), gates, "not gated again at once");

    // DOC-9-10 (2026-12-03): the gate's tracker check failed on another
    // issue, closed by hand outside the batch. Not this branch's fault: not
    // charged, gated again later.
    ctl(
        &t,
        "exit 1\nsay   FAIL   ait check (0:01, exit 1)\nsay === ait check: FAIL ===\n\
         say DONE_NOT_MERGED APP-102-56 is done but not merged\n",
    );
    let (k, _) = t.reviewed("Tracker", &[("k.txt", "k\n")], &["test:K.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &k);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    let why = r["reason"].as_str().unwrap();
    assert!(why.contains("failed on APP-102-56 only"), "{why}");
    assert!(
        !notes(&t, &k)
            .iter()
            .any(|n| n.starts_with("finish refused"))
    );
}

#[test]
fn a_test_that_passed_on_main_and_fails_on_a_branch() {
    // A door test that fails the same way on a branch (the tree with
    // `file`); main, proven afresh when two branches fail it, passes.
    let door = |file: &str| {
        format!(
            "redwith {file} C.Works\nsay   FAIL   Test (Web) (2:10, exit 1)\n\
             say === Test (Web): FAIL; the last lines ===\n\
             say error: C.Works: the door did not open within 5 s (took 7 s)\n"
        )
    };
    let t = T::tenant("red");
    // Its door test fails five of these gates on five issues, which the
    // broken-test rule would call the gate's (tests/scenarios/broken.rs);
    // this scenario is about suspects and flakes, so that rule is off here.
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}broken_test_fails = 0\n")).unwrap();
    // A green gate on main first, as the scenes above leave it.
    let (ok, _) = t.reviewed("Green", &[("ok.txt", "ok\n")], &["test:C.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &ok)["state"], "published", "{}", o.stdout);

    // A test that passed on main's recent gates fails on a branch that
    // does not touch it (a door test on DOC-9-10 and APP-9-03): gated
    // once more before it is charged; the same red again is the branch's.
    ctl(&t, &door("g1.txt"));
    let (g1, _) = t.reviewed("Door one", &[("g1.txt", "g\n")], &["test:G1.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &g1);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert!(
        r["reason"].as_str().unwrap().contains("passes on main"),
        "{}",
        o.stdout
    );
    let gates = t.gate_calls().len();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &g1)["to"], "ready", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), gates + 1, "gated once more");
    // A red of its own in between, then the same test on another branch
    // that does not touch it, and the same red again on its retry: two
    // branches whose reds repeat on their own commits are no flake, so no
    // "possibly flaky" notice (2026-12-06: both were the branches' own).
    ctl(&t, "exit 1\nfail H.Works\n");
    let (h, _) = t.reviewed("Own red", &[("h.txt", "h\n")], &["test:H.Works"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &h)["to"], "ready");
    ctl(&t, &door("g2.txt"));
    let (g2, _) = t.reviewed("Door two", &[("g2.txt", "g\n")], &["test:G2.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &g2)["state"], "waiting", "{}", o.stdout);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &g2)["to"], "ready", "{}", o.stdout);
    let flaky_kind = || {
        t.aiq_cfg(&["status"]).json["needs_you"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "flaky")
    };
    assert!(!flaky_kind());
    // The same red on three more branches. The first retry is green but
    // never ran the test: nothing is confirmed. The other two pass it on
    // the same commit: each is a confirmed pair, shown on the Gate page
    // with its runs, and nothing waits on the owner (issue #51).
    let mut flipped = Vec::new();
    for (title, retry) in [
        ("Door three", ""),
        ("Door four", "passkey C.Works\n"),
        ("Door five", "passkey C.Works\n"),
    ] {
        let file = format!("{}.txt", title.replace(' ', "-"));
        ctl(&t, &door(&file));
        let (g, _) = t.reviewed(title, &[(&file, "g\n")], &["test:G.Works"]);
        let o = t.aiq_cfg(&["tick"]);
        assert_eq!(row(&o, &g)["state"], "waiting", "{}", o.stdout);
        ctl(&t, retry);
        let o = t.aiq_cfg(&["tick"]);
        assert_eq!(row(&o, &g)["state"], "published", "{}", o.stdout);
        flipped.push(g);
    }
    assert!(!flaky_kind());
    assert!(t.events(&flipped[0], "flake", "confirmed").is_empty());
    for g in &flipped[1..] {
        let ev = t.events(g, "flake", "confirmed");
        assert_eq!(ev.len(), 1, "{g}");
        assert!(
            ev[0]["red_job"].is_i64() && ev[0]["green_job"].is_i64(),
            "{ev:?}"
        );
        assert_ne!(ev[0]["red_job"], ev[0]["green_job"]);
    }
    {
        let s = t.serve();
        let p = s.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let v = s.json(&format!("/api/{p}/page/gate?range=24h"));
        let rows = v["tables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["title"] == "Confirmed flaky tests")
            .unwrap_or_else(|| panic!("{v}"))["rows"]
            .clone();
        assert_eq!(rows[0][0], "C.Works", "{rows}");
        assert_eq!(rows[0][1], 2, "{rows}");
        assert_eq!(rows[0][2], serde_json::json!([flipped[1], flipped[2]]));
    }

    // A test that reads the whole tree (no TODO markers in comments, say)
    // fails on two branches, each output naming the file that branch added
    // (2026-12-07): the branch's at once, no second gate, no notice.
    ctl(&t, "passkey Rules.NoTodoMarkers\npasskey D.Works\n");
    let (p, _) = t.reviewed("Rules pass", &[("p.txt", "p\n")], &["test:P.Works"]);
    assert_eq!(row(&t.aiq_cfg(&["tick"]), &p)["state"], "published");
    let tree_red = |file: &str| {
        format!(
            "exit 1\nfail Rules.NoTodoMarkers\nsay   FAIL   Test (Unit) (0:40, exit 1)\n\
             say === Test (Unit): FAIL; the last lines ===\n\
             say new violation: {file} has 1, the allowlist 0\n"
        )
    };
    let mut charged = Vec::new();
    for (title, file) in [
        ("Cart", "src/Shop/Coupons.cs"),
        ("Prices", "src/Data/Prices.cs"),
    ] {
        ctl(&t, &tree_red(file));
        let (r, _) = t.reviewed(title, &[(file, "// x\n")], &["test:R.Works"]);
        let gates = t.gate_calls().len();
        let o = t.aiq_cfg(&["tick"]);
        let row = row(&o, &r);
        assert_eq!(row["to"], "ready", "{}", o.stdout);
        assert!(
            row["reason"].as_str().unwrap().contains(file),
            "{}",
            o.stdout
        );
        assert_eq!(t.gate_calls().len(), gates + 1, "no second gate");
        charged.push(r);
    }
    // Two branches, one test that passes on main, two different failures
    // naming no changed file: each gated once more, but not one flake.
    let mut differ = Vec::new();
    for (title, said) in [
        ("Diff one", "Assert.Equal() Failure: Expected 3, Actual 4"),
        (
            "Diff two",
            "System.TimeoutException: the socket did not answer",
        ),
    ] {
        // Red on the branch only: main, proven afresh, passes.
        let file = format!("{}.txt", title.replace(' ', "-"));
        ctl(
            &t,
            &format!(
                "redwith {file} D.Works\nsay   FAIL   Test (Unit) (0:40, exit 1)\n\
                 say === Test (Unit): FAIL; the last lines ===\nsay {said}\n"
            ),
        );
        let (d, _) = t.reviewed(title, &[(&file, "d\n")], &["test:Q.Works"]);
        let o = t.aiq_cfg(&["tick"]);
        assert_eq!(row(&o, &d)["state"], "waiting", "{}", o.stdout);
        // Gated once more, the same red is its own.
        let o = t.aiq_cfg(&["tick"]);
        assert_eq!(row(&o, &d)["to"], "ready", "{}", o.stdout);
        differ.push(d);
    }
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(!needs.contains("Rules.NoTodoMarkers"), "{needs}");
    assert!(!needs.contains("D.Works"), "{needs}");
    assert!(!needs.contains("C.Works"), "{needs}");
    assert!(
        t.aiq_cfg(&["status"]).json["main_red"].is_null(),
        "two branches' own reds are not main's"
    );
    // A notice an older aiq raised from first reds alone is gone without
    // a step.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "INSERT OR REPLACE INTO kv(project, key, value)
         SELECT project, k, v FROM kv,
           (SELECT 'possibly_flaky' AS k, 'possibly flaky: X.Works (failed on APP-1-01 and APP-1-02)' AS v
            UNION ALL SELECT 'possibly_flaky_until', '99999999999999')
         WHERE key = 'flake_pairs'",
        [],
    )
    .unwrap();
    assert!(!flaky_kind());
    for id in differ.iter().chain(&charged) {
        t.ait_ok(&["state", id, "dropped", "--reason", "test", "--force"]);
    }
}

#[test]
fn a_hung_gate_or_a_machine_out_of_memory_is_not_charged() {
    let t = T::tenant("red");

    // A gate that hangs (no CPU for gate_hang_minutes; a minute is a
    // second here) is stopped, not charged, and gated again at once.
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}gate_hang_minutes = 1\n")).unwrap();
    let fast = [("AIQ_TEST_MINUTE_MS", "1000")];
    ctl(&t, "sleep 25\n");
    let (z, _) = t.reviewed("Hang", &[("z.txt", "z\n")], &["test:Z.Works"]);
    let began = std::time::Instant::now();
    let o = t.aiq_env(&["tick"], &fast);
    assert!(began.elapsed().as_secs() < 20, "not stopped when it hung");
    let r = row(&o, &z);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert!(
        r["reason"].as_str().unwrap().contains("the gate hung"),
        "{}",
        o.stdout
    );
    assert_eq!(t.issue(&z)["issue"]["state"], "in_review");
    ctl(&t, "");
    let o = t.aiq_env(&["tick"], &fast);
    assert_eq!(row(&o, &z)["state"], "published", "{}", o.stdout);
    assert!(
        !notes(&t, &z)
            .iter()
            .any(|n| n.starts_with("finish refused"))
    );

    // A busy PC ran out of memory mid-gate (2026-12-05): the machine's,
    // not the branch's. Not charged, gated again later.
    ctl(
        &t,
        "exit 1\nsay   FAIL   Build (Release) (0:31, exit 1)\n\
         say === Build (Release): FAIL; the last lines ===\n\
         say Unhandled exception. System.OutOfMemoryException: Exception of type 'System.OutOfMemoryException' was thrown.\n",
    );
    let (m, _) = t.reviewed("Memory", &[("oom.txt", "oom\n")], &["test:M.Works"]);
    let o = t.aiq_env(&["tick"], &fast);
    let r = row(&o, &m);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert_eq!(r["cause"], "gate-environment", "{}", o.stdout);
    assert!(
        r["reason"].as_str().unwrap().contains("ran out of memory"),
        "{}",
        o.stdout
    );
    assert_eq!(t.issue(&m)["issue"]["state"], "in_review");
    assert!(
        !notes(&t, &m)
            .iter()
            .any(|n| n.starts_with("finish refused"))
    );
    t.ait_ok(&["state", &m, "dropped", "--reason", "test", "--force"]);

    // No memory headroom on this PC, and nothing else of aiq's runs here:
    // waiting could not free memory, so the gate starts at once and says
    // why (every gate waited 30 minutes for headroom no job held,
    // 2026-12-16). Waiting while aiq's own jobs run has its scenarios in
    // workers.rs. The samples are seeded.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let seed = |mem: f64| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        db.execute("DELETE FROM samples WHERE project = '*'", [])
            .unwrap();
        for ago in [61_000, 1_000] {
            db.execute(
                "INSERT INTO samples(at_ms, project, data) VALUES (?1, '*', ?2)",
                rusqlite::params![
                    now - ago,
                    format!(r#"{{"mem": {mem}, "commit_free_mb": 9000}}"#)
                ],
            )
            .unwrap();
        }
    };
    seed(90.0);
    ctl(&t, "");
    let (h, _) = t.reviewed("Headroom", &[("h.txt", "h\n")], &["test:H.Works"]);
    let gates = t.gate_calls().len();
    let o = t.aiq_env(&["tick"], &fast);
    assert_eq!(row(&o, &h)["state"], "published", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), gates + 1, "the gate ran at once");
    let started: Vec<String> = db
        .prepare("SELECT data FROM events WHERE kind = 'gate' AND to_state = 'memory-start'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(started.len(), 1, "{started:?}");
    assert!(
        started[0].contains(
            "the gate started at memory in use is 90%: nothing else of aiq's runs on this PC"
        ),
        "{started:?}"
    );
    seed(50.0);

    // The gate started with room, then the PC hit a peak: its tests timed
    // out (2026-12-14) or crashed (2026-12-15) beside other errors. The
    // samples, not the output, decide: a red at a peak is the machine's,
    // not charged, once per submission; the same submission red at a peak
    // again is charged, so a real failure never loops.
    let peak = || {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        db.execute(
            "INSERT INTO samples(at_ms, project, data) VALUES (?1, '*', ?2)",
            rusqlite::params![now - 30_000, r#"{"mem": 97, "commit_free_mb": 9000}"#],
        )
        .unwrap();
    };
    peak();
    ctl(
        &t,
        "exit 1\nsay   FAIL   Test (Db) (0:40, exit 1)\n\
         say === Test (Db): FAIL; the last lines ===\n\
         say Failed Db.Saves [34 s]\n\
         say System.NullReferenceException: Object reference not set\n",
    );
    let (q, _) = t.reviewed("Query", &[("q.txt", "q\n")], &["test:Q.Works"]);
    let o = t.aiq_env(&["tick"], &fast);
    let r = row(&o, &q);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert_eq!(r["cause"], "gate-environment", "{}", o.stdout);
    let why = r["reason"].as_str().unwrap();
    assert!(
        why.contains("the gate ran through a memory peak (memory in use is 97%)")
            && why.contains("once per submission"),
        "{why}"
    );
    assert!(
        !notes(&t, &q)
            .iter()
            .any(|n| n.starts_with("finish refused"))
    );
    // Its retry, due now, is red at a peak again: charged this time.
    db.execute(
        "UPDATE kv SET value = json_set(value, '$.until', 0) WHERE key = ?1",
        rusqlite::params![format!("envred:{q}")],
    )
    .unwrap();
    peak();
    let o = t.aiq_env(&["tick"], &fast);
    let r = row(&o, &q);
    assert_eq!(r["cause"], "gate-red", "{}", o.stdout);
    assert_eq!(r["to"], "ready", "{}", o.stdout);
    t.ait_ok(&["state", &q, "dropped", "--reason", "test", "--force"]);
    // A named test that never passed on main fails at a peak: that is the
    // change's own test, charged at once, peak or not.
    peak();
    ctl(&t, "exit 1\nfail Report.Totals\n");
    let (n, _) = t.reviewed("Named", &[("n.txt", "n\n")], &["test:Report.Totals"]);
    let o = t.aiq_env(&["tick"], &fast);
    let r = row(&o, &n);
    assert_eq!(r["cause"], "gate-red", "{}", o.stdout);
    assert_eq!(r["to"], "ready", "{}", o.stdout);
    t.ait_ok(&["state", &n, "dropped", "--reason", "test", "--force"]);
    db.execute("DELETE FROM samples WHERE project = '*'", [])
        .unwrap();

    // A gate stopped at its time limit with nothing named as failing (a
    // busy PC, 2026-12-05) is gated once more, alone, not charged; the
    // same commit running out of time again is the branch's.
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    let cfg = cfg.replace(
        "gate_hang_minutes = 1\n",
        "gate_hang_minutes = 0\ngate_timeout_minutes = 2\n",
    );
    std::fs::write(t.cfg(), cfg).unwrap();
    ctl(&t, "sleep 8\n");
    let (s, _) = t.reviewed("Slow", &[("slow.txt", "slow\n")], &["test:S.Works"]);
    let gates = t.gate_calls().len();
    let o = t.aiq_env(&["tick"], &fast);
    let r = row(&o, &s);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert_eq!(r["cause"], "gate-timeout", "{}", o.stdout);
    assert_eq!(t.issue(&s)["issue"]["state"], "in_review");
    assert!(
        !notes(&t, &s)
            .iter()
            .any(|n| n.starts_with("finish refused"))
    );
    let o = t.aiq_env(&["tick"], &fast);
    let r = row(&o, &s);
    assert_eq!(t.gate_calls().len(), gates + 2, "gated once more at once");
    assert_eq!(r["to"], "ready", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap()
            .starts_with("the gate ran out of time twice on the same commit"),
        "{}",
        o.stdout
    );
}

#[test]
fn a_gate_short_of_commit_starts_at_once_when_nothing_of_aiqs_runs() {
    // A gate alone took free commit from 9 GB to 1 GB, so gates here need
    // about 10 GB free; the PC never had it, nothing else of aiq's ran, and
    // every gate waited the full 30 minutes (2026-12-16). Waiting cannot
    // free memory aiq does not hold: the gate starts at once and says why.
    let t = T::tenant("commitneed");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let (from, to) = (now - 900_000, now - 600_000);
    db.execute(
        "INSERT INTO jobs(project, kind, state, token, started, ended, data)
         VALUES ('other', 'gate', 'done', '', ?1, ?2, '{}')",
        rusqlite::params![from, to],
    )
    .unwrap();
    let sample = |at: i64, free: f64| {
        db.execute(
            "INSERT INTO samples(at_ms, project, data) VALUES (?1, '*', ?2)",
            rusqlite::params![at, format!(r#"{{"mem": 60, "commit_free_mb": {free}}}"#)],
        )
        .unwrap();
    };
    for (at, free) in [
        (from - 30_000, 9_000.0),
        (from + 60_000, 1_000.0),
        (from + 180_000, 2_000.0),
        (to - 10_000, 5_000.0),
        (now - 61_000, 8_000.0),
        (now - 1_000, 8_000.0),
    ] {
        sample(at, free);
    }
    let (h, _) = t.reviewed("Short", &[("s.txt", "s\n")], &["test:S.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &h)["state"], "published", "{}", o.stdout);
    assert_eq!(t.gate_calls().len(), 1);
    let why: String = db
        .query_row(
            "SELECT json_extract(data, '$.reason') FROM events
             WHERE kind = 'gate' AND to_state = 'memory-start'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        why,
        "the gate started at 7.8 GB of commit free, and gates here have needed 9.8 GB: \
         nothing else of aiq's runs on this PC, so waiting would not free memory"
    );
}

#[test]
fn conflict_with_main_is_sent_back_for_rework() {
    let t = T::tenant("conflict");
    let (id, _) = t.reviewed("Clash", &[("a.txt", "theirs\n")], &["test:A"]);
    t.write("a.txt", "mine\n");
    t.git(&["commit", "-qam", "owner edits a.txt"]);
    let main = t.main_sha();
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["state"], "refused", "{}", o.stdout);
    assert_eq!(r["cause"], "conflict");
    assert!(r["reason"].as_str().unwrap().contains("a.txt"));
    assert_eq!(t.main_sha(), main);
    assert!(t.gate_calls().is_empty(), "no gate is spent on a conflict");
    assert_eq!(t.issue(&id)["issue"]["state"], "ready");
}

#[test]
fn evidence_that_did_not_pass_holds_it_in_review() {
    let t = T::tenant("evidence");
    // The gate writes class-qualified names (APP-7-05).
    ctl(&t, "nopass\npasskey CartTotalsTests.Works\n");
    let (id, _) = t.reviewed("Proof", &[("p.txt", "p\n")], &["test:Never.Ran"]);
    let main = t.main_sha();
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["state"], "held", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap()
            .contains("test Never.Ran did not pass")
    );
    assert_eq!(t.main_sha(), main);
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");
    // Held is not a refusal, and the same reason is noted once. While it
    // waits, the tick and the stall line say why and what releases it.
    let o = t.aiq_cfg(&["tick"]);
    let why = row(&o, &id)["reason"].as_str().unwrap().to_string();
    assert!(
        why.starts_with("held: ") && why.contains("Never.Ran did not pass"),
        "{why}"
    );
    assert!(
        why.contains("gated again once its tip or its evidence changes"),
        "{why}"
    );
    let held: Vec<String> = notes(&t, &id)
        .into_iter()
        .filter(|n| n.starts_with("finish "))
        .collect();
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].starts_with("finish held: "));
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}gate_wait_minutes = 0\n")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let s = t.aiq_cfg(&["status"]);
    let stall = s.json["stalled"][0].as_str().unwrap_or("").to_string();
    assert!(
        stall.starts_with("STALLED: gate wait: ")
            && stall.contains(&id)
            && stall.contains("Never.Ran did not pass")
            && stall.contains("its evidence changes"),
        "{}",
        s.stdout
    );
    std::fs::write(t.cfg(), cfg).unwrap();

    // Only the spelling is off (OPS-100-69: `-` where the gate wrote `.`),
    // and one passed test reads the same: aiq re-points it itself, with no
    // model and no hold. A whole class is a key too (OPS-100-68).
    let (id3, _) = t.reviewed(
        "Proof spelled",
        &[("s.txt", "s\n")],
        &["test:CartTotalsTests-Works", "test:CartTotalsTests"],
    );
    t.tick_until(&[], |_| t.issue(&id3)["issue"]["state"] == "done");
    assert!(
        notes(&t, &id3).iter().any(|n| n
            == "evidence re-pointed by aiq to the gate's names: \
                1: test:CartTotalsTests-Works -> test:CartTotalsTests.Works"),
        "{:?}",
        notes(&t, &id3)
    );
    assert!(
        !notes(&t, &id3).iter().any(|n| n.starts_with("finish held")),
        "{:?}",
        notes(&t, &id3)
    );

    // With workers on, a light-tier evidence job re-points the keys: here
    // to the bare method name, which the gate passed as
    // CartTotalsTests.Works. No new review, no new gate, it lands.
    t.with_engine("");
    std::fs::write(t.dir.join("engine.ctl"), "evidence repoint 1 test:Works\n").unwrap();
    t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "done");
    let (id2, _) = t.reviewed("Proof two", &[("q.txt", "q\n")], &["test:Never.Ran"]);
    let gates = t.gate_calls().len();
    t.tick_until(&[], |_| t.issue(&id2)["issue"]["state"] == "done");
    assert_eq!(
        t.gate_calls().len(),
        gates + 1,
        "its own gate once, then the cached green gate"
    );
    let calls: Vec<String> = t
        .engine_calls()
        .into_iter()
        .filter(|c| c.contains(&format!("issue={id2} ")))
        .collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].contains("--model haiku"), "{calls:?}");
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{id2}.1"))).unwrap();
    assert!(
        brief.contains("CartTotalsTests.Works")
            && brief.contains("exactly as the gate wrote it")
            && brief.contains("its failed list is empty")
            && brief.contains("A test is red only when that failed list names it"),
        "{brief}"
    );
    assert!(
        notes(&t, &id2)
            .iter()
            .any(|n| n.starts_with("evidence re-pointed by aiq")),
        "{:?}",
        notes(&t, &id2)
    );

    // Evidence longer than ait takes is written with its keys kept whole
    // (2026-12-14: ait refused one such line on every tick and the whole
    // factory stopped for hours).
    let prose = "because the totals now add tax as the case shows ".repeat(12);
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!("evidence repoint 1 test:Works; {prose}\n"),
    )
    .unwrap();
    let (id5, _) = t.reviewed("Proof five", &[("long.txt", "l\n")], &["test:Never.Ran"]);
    t.tick_until(&[], |_| t.issue(&id5)["issue"]["state"] == "done");
    let crit = t.issue(&id5)["criteria"][0]["evidence"].clone();
    let ev = crit.as_str().unwrap();
    assert!(
        ev.starts_with("test:Works; aiq cut the rest") && ev.chars().count() <= 500,
        "{ev}"
    );

    // An error while one job is collected stays that job's: the job read
    // after it in the same tick lands and the tick ends well. An error once
    // the job began writing its outcome ends the job and parks its issue
    // at once as aiq's fault, with Try again on Waits on me (reading it
    // again would replay the part written; 2026-12-14).
    let (id6, _) = t.reviewed("Proof six", &[("nine.txt", "n\n")], &["test:Never.Ran"]);
    let (id7, _) = t.reviewed("Proof seven", &[("seven.txt", "s\n")], &["test:Never.Ran"]);
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "for {id6} evidence repoint 9 test:Works\nfor {id7} evidence repoint 1 test:Works\n"
        ),
    )
    .unwrap();
    let row_of = |o: &common::Out, id: &str| {
        o.json["workers"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["issue"] == id && r["kind"] == "evidence")
            .map(|r| r["state"].as_str().unwrap_or("").to_string())
    };
    // The other job is read in the same ticks: by the one that parks.
    let seven = std::cell::RefCell::new(None);
    let o = t.tick_until(&[], |o| {
        if seven.borrow().as_deref() != Some("re-pointed") {
            let now = row_of(o, &id7);
            if now.is_some() {
                *seven.borrow_mut() = now;
            }
        }
        row_of(o, &id6).as_deref() == Some("parked")
    });
    assert_eq!(o.code, 0, "{}", o.stdout);
    let seven = seven.into_inner();
    assert_eq!(seven.as_deref(), Some("re-pointed"), "{}", o.stdout);
    t.tick_until(&[], |_| t.issue(&id7)["issue"]["state"] == "done");
    let reason = t.issue(&id6)["issue"]["reason"].clone();
    let reason = reason.as_str().unwrap();
    assert!(
        reason.starts_with("aiq fault: aiq could not finish its evidence job")
            && reason.contains("criterion #9"),
        "{reason}"
    );
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(
        row_of(&o, &id6),
        None,
        "an ended job is not collected again: {}",
        o.stdout
    );

    // A job that writes back the keys it already had changes nothing. The
    // gate is green and only names are wrong, so it is never the owner's
    // (APP-7-05): the work goes back to its builder with the candidates.
    std::fs::write(
        t.dir.join("engine.ctl"),
        "evidence repoint 1 test:CartTotals.Works\n",
    )
    .unwrap();
    let (id4, _) = t.reviewed(
        "Proof four",
        &[("r.txt", "r\n")],
        &["test:CartTotals.Works"],
    );
    let sent = |id: &str| {
        notes(&t, id)
            .into_iter()
            .find(|n| n.starts_with("finish refused [evidence-keys]: "))
    };
    t.tick_until(&[], |_| sent(&id4).is_some());
    let why = sent(&id4).unwrap();
    assert!(
        why.contains("the gate is green but test keys name no passed test")
            && why.contains("`test:CartTotals.Works` (candidates: CartTotalsTests.Works)")
            && why.contains("wrote back the evidence it already had")
            && !why.contains("wake: owner"),
        "{why}"
    );
    assert!(
        notes(&t, &id4)
            .iter()
            .any(|n| n.starts_with("evidence unchanged (job ")),
        "{:?}",
        notes(&t, &id4)
    );
    assert_ne!(t.issue(&id4)["issue"]["state"], "blocked");

    // A job never trades a criterion's test for weaker proof (a project's
    // repairs cited a commit instead of the test on four issues,
    // 2026-12-13): that goes back to the builder too, and nothing is
    // written.
    std::fs::write(t.dir.join("engine.ctl"), "evidence repoint 1 commit:abc\n").unwrap();
    let (id5, _) = t.reviewed(
        "Proof five",
        &[("five.txt", "five\n")],
        &["test:CartTotals.Works"],
    );
    t.tick_until(&[], |_| sent(&id5).is_some());
    let why = sent(&id5).unwrap();
    assert!(
        why.contains("an evidence job took the test proof off criteria 1"),
        "{why}"
    );
    assert_eq!(
        t.issue(&id5)["criteria"][0]["evidence"],
        "test:CartTotals.Works"
    );

    // Proof that is not a test (2026-12-04: a docs change and a check that
    // already held could never finish, as no criterion named a test). A
    // file the branch writes and the reviewer's check are proof; words
    // that name no kind of proof are not, nor a file the branch left alone.
    let (docs, _) = t.reviewed(
        "Guide",
        &[("docs/guide.md", "how\n")],
        &["file:docs/guide.md", "review:"],
    );
    t.tick_until(&[], |_| t.issue(&docs)["issue"]["state"] == "done");
    let (other, _) = t.reviewed("Guide two", &[("docs/two.md", "x\n")], &["file:a.txt"]);
    let (words, _) = t.reviewed("Words", &[("w.txt", "w\n")], &["looked at it"]);
    let o = t.aiq_cfg(&["tick"]);
    let why = |id: &str| row(&o, id)["reason"].as_str().unwrap_or("").to_string();
    assert_eq!(row(&o, &other)["state"], "held", "{}", o.stdout);
    assert!(
        why(&other).contains("file a.txt is not added or edited by"),
        "{}",
        o.stdout
    );
    assert_eq!(row(&o, &words)["state"], "held", "{}", o.stdout);
    assert!(
        why(&words)
            .contains("criterion 1 names no proof (test:, file:, commit:, check: or review:)"),
        "{}",
        o.stdout
    );
}

#[test]
fn owner_edit_on_a_merged_path_queues_it_until_clean() {
    let t = T::tenant("ownerdirt");
    let (id, _) = t.reviewed("Touch b", &[("src/b.txt", "b2\n")], &["test:B"]);
    t.write("src/b.txt", "owner edit\n");
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["state"], "queued", "{}", o.stdout);
    assert_eq!(r["held"]["paths"], serde_json::json!(["src/b.txt"]));
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");
    assert_eq!(t.read("src/b.txt"), "owner edit\n");

    // Still queued, not gated again; the wait and its verdict are one event.
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["state"], "queued");
    assert_eq!(t.gate_calls().len(), 1);
    let q = t.events(&id, "publish", "queued");
    assert_eq!(q.len(), 1, "{q:?}");
    assert_eq!(q[0]["verdict"]["paths"], serde_json::json!(["src/b.txt"]));

    // The owner drops the edit: it lands and the issue is closed.
    t.git(&["checkout", "--", "src/b.txt"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["state"], "done", "{}", o.stdout);
    assert_eq!(t.read("src/b.txt"), "b2\n");
    assert_eq!(t.issue(&id)["issue"]["state"], "done");
    let ev = t.events(&id, "publish", "published");
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!(ev[0]["by"], "tick");

    // A green gate whose publish fails is parked at once with no retries
    // left: left out of integration, on Waits on me, until the owner unparks it.
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str("publish_retries = 0\n");
    std::fs::write(t.cfg(), cfg).unwrap();
    let (p, _) = t.reviewed("Park me", &[("p.txt", "p\n")], &["test:P"]);
    let main = t.main_sha();
    let o = t.aiq_env(&["tick"], &[("AIQ_FAULT_ERR", "before_publish")]);
    assert_eq!(row(&o, &p)["state"], "error", "{}", o.stdout);
    assert_eq!(t.events(&p, "integrate", "error").len(), 1);
    let parked = t.events(&p, "integrate", "parked");
    assert_eq!(parked.len(), 1, "{parked:?}");
    assert_eq!(parked[0]["next"], format!("aiq unpark {p}"));
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &p)["state"], "parked", "{}", o.stdout);
    assert_eq!(t.main_sha(), main);
    assert_eq!(
        t.events(&p, "integrate", "parked").len(),
        1,
        "quiet once parked"
    );
    {
        // Waits on me shows it; its button unparks it.
        let s = t.serve();
        let n = s.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let w = s.json(&format!("/api/{n}/waits"));
        let item = w["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == p.as_str())
            .cloned()
            .unwrap_or_else(|| panic!("{w}"));
        assert_eq!(item["kind"], "Parked publish");
        let (code, r) = s.act(&n, &format!(r#"{{"do":"unpark","id":"{p}"}}"#));
        assert_eq!(code, 200, "{r}");
    }
    assert_eq!(t.events(&p, "owner", "unparked").len(), 1);
    let o = t.aiq_cfg(&["unpark", &p]);
    assert_eq!(o.code, 6, "not parked any more: {}", o.stdout);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &p)["state"], "published", "{}", o.stdout);
    assert_eq!(t.issue(&p)["issue"]["state"], "done");
    assert_eq!(t.events(&p, "publish", "published").len(), 1);
}

#[test]
fn a_change_to_a_protected_path_waits_for_the_owner() {
    let t = T::tenant("protected");
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str("protected_paths = tools/aiq/, **/*.ps1\n");
    std::fs::write(t.cfg(), cfg).unwrap();
    let (id, _) = t.reviewed("Edit the gate", &[("tools/aiq/x.cfg", "x\n")], &["test:X"]);
    // A one-line protected change that leaves the referee alone.
    let (ps, _) = t.reviewed("Edit a helper", &[("tools/h.ps1", "h\n")], &["test:X"]);
    let main = t.main_sha();
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &ps)["state"], "held", "{}", o.stdout);
    let r = row(&o, &id);
    assert_eq!(r["state"], "held", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap()
            .contains("protected path tools/aiq/x.cfg")
    );
    assert!(t.gate_calls().is_empty());
    assert_eq!(t.main_sha(), main);

    // The dashboard (aiq serve) puts it in Waits on me; the owner lets
    // this tip through from there, as `aiq allow` would.
    {
        let s = t.serve();
        let (code, page) = s.http("GET", "/", "", "");
        assert_eq!(code, 200);
        assert!(page.contains("Waits on me"));
        // The version it runs, for the nav; an upload that is not aiq is
        // refused, and only the page itself may upload.
        let v = s.json("/api/version");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert!(v["pid"].is_number() && v["previous"].is_null(), "{v}");
        let (code, _) = s.http("POST", "/api/update/upload", "", "not aiq");
        assert_eq!(code, 403);
        let (code, body) = s.http("POST", "/api/update/upload", "X-Aiq: 1\r\n", "not aiq");
        assert_eq!(code, 500, "{body}");
        assert!(
            body.contains("USAGE") && body.contains("is not aiq"),
            "{body}"
        );
        let projects = s.json("/api/projects");
        let p = projects["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let waits = s.json(&format!("/api/{p}/waits"));
        let item = waits["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id.as_str())
            .unwrap_or_else(|| panic!("not waiting on the owner: {waits}"));
        assert_eq!(item["kind"], "Protected path");
        // A one-line headline, the paths underneath it.
        assert_eq!(
            item["headline"],
            format!("Land {id}? It changes a protected path"),
            "{item}"
        );
        assert_eq!(item["facts"][0]["label"], "What it changes", "{item}");
        // The recommendation comes from the change: this one edits aiq's
        // own config (the referee), so nothing is recommended, and never a
        // fixed "Send it back" (2026-12-03).
        assert!(
            item["advice"].as_str().unwrap().contains("referee"),
            "{item}"
        );
        assert!(
            item["options"]
                .as_array()
                .unwrap()
                .iter()
                .all(|o| o["recommended"] == false),
            "{item}"
        );
        // A small change that leaves the referee alone is recommended to
        // land, up to the project's protected_land_lines (20 by default).
        let land = |waits: &serde_json::Value| {
            let item = waits["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == ps.as_str())
                .unwrap_or_else(|| panic!("{waits}"))
                .clone();
            let rec = item["options"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["recommended"] == true)
                .map(|o| o["label"].clone());
            (rec, item["advice"].as_str().unwrap().to_string())
        };
        let (rec, advice) = land(&s.json(&format!("/api/{p}/waits")));
        assert_eq!(rec, Some(serde_json::json!("Land it")), "{advice}");
        assert!(advice.contains("1 changed line in 1"), "{advice}");
        let before = std::fs::read_to_string(t.cfg()).unwrap();
        std::fs::write(t.cfg(), format!("{before}protected_land_lines = 0\n")).unwrap();
        let (rec, advice) = land(&s.json(&format!("/api/{p}/waits")));
        assert_eq!(rec, None, "{advice}");
        assert!(advice.contains("read the diff"), "{advice}");
        std::fs::write(t.cfg(), before).unwrap();
        t.ait_ok(&["state", &ps, "dropped", "--reason", "test", "--force"]);
        let bridge = s.json(&format!("/api/{p}/bridge"));
        assert_eq!(bridge["links"][0]["state"], "in sync", "{bridge}");
        assert!(s.json(&format!("/api/{p}/work"))["issues"].is_array());
        // Only the page itself may act: no X-Aiq header, no action.
        let allow = format!(r#"{{"do":"allow","id":"{id}"}}"#);
        let (code, _) = s.http("POST", &format!("/api/{p}/action"), "", &allow);
        assert_eq!(code, 403);
        let (code, r) = s.act(&p, &allow);
        assert_eq!(code, 200, "{r}");
        // Allowed, it leaves Waits on me at once, before integration writes
        // a newer note (one change was allowed twice, seven minutes apart,
        // 2026-12-04), and the Work page says the gate takes it next.
        let waits = s.json(&format!("/api/{p}/waits"));
        assert!(
            !waits["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == id.as_str()),
            "{waits}"
        );
        let work = s.json(&format!("/api/{p}/work"));
        let row = work["issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id.as_str())
            .unwrap_or_else(|| panic!("{work}"))
            .clone();
        assert!(
            row["will"]
                .as_str()
                .unwrap()
                .contains("the next gate takes it"),
            "{row}"
        );
        // The Bridge counts the owner's touches by cause: the dashboard's
        // Allow wrote two events and counts once.
        let touches = s.json(&format!("/api/{p}/bridge"))["owner_touches"].clone();
        assert_eq!(touches["by_cause"][0]["cause"], "allow", "{touches}");
        assert_eq!(touches["by_cause"][0]["n"], 1, "{touches}");
        assert!(
            touches["unmeasured"]
                .as_str()
                .unwrap()
                .contains("ait itself")
        );
        let (code, _) = s.act(&p, r#"{"do":"frame_when_idle","on":false}"#);
        assert_eq!(code, 200);
        let set = s.json(&format!("/api/{p}/settings"));
        assert_eq!(set["frame_when_idle"], false, "{set}");
        // Every page answers, over each range; the owner's marker lands.
        for page in [
            "time", "builders", "ship", "gate", "machines", "agents", "cost", "dora",
        ] {
            let v = s.json(&format!("/api/{p}/page/{page}?range=7d"));
            assert!(v["cards"].is_array(), "{page}: {v}");
            if page == "cost" {
                assert!(v.to_string().contains("Costliest issues"), "{v}");
            }
        }
        assert!(s.json("/api/*/bridge?range=30d")["all"][0]["tiles"].is_array());
        // The page loads the Bridge in two parts: aiq's records at once (the
        // tiles that ask ait still loading), then the part that asks ait.
        let core = s.json(&format!("/api/{p}/bridge_core"));
        let needs = core["tiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["label"] == "Needs you")
            .unwrap();
        assert_eq!(needs["loading"], true, "{core}");
        let slow = s.json(&format!("/api/{p}/bridge_ait"));
        assert_eq!(slow["links"][0]["state"], "in sync", "{slow}");
        assert!(
            slow["tiles"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["label"] == "Needs you" && t["value"].is_string())
        );
        // Settings are edited on the page: checked, stored, shown as
        // overridden, logged, and reset to the file again.
        let (code, r) = s.act(&p, r#"{"do":"set","key":"workers","value":"3"}"#);
        assert_eq!(code, 200, "{r}");
        let set = s.json(&format!("/api/{p}/settings"));
        assert_eq!(set["workers"], 3, "{set}");
        assert!(set["overridden"].to_string().contains("workers"), "{set}");
        assert!(set["changes"].to_string().contains("workers = 3"), "{set}");
        for bad in [
            r#"{"do":"set","key":"peak_hours","value":"25:00-26:00"}"#,
            r#"{"do":"set","key":"workers","value":"99"}"#,
            r#"{"do":"set","key":"main_branch","value":"-x"}"#,
            r#"{"do":"set","key":"baseline","value":"speed 2026-11-23 1"}"#,
        ] {
            let (code, r) = s.act(&p, bad);
            assert_ne!(code, 200, "{bad}: {r}");
        }
        let (code, _) = s.act(&p, r#"{"do":"set","key":"workers","value":""}"#);
        assert_eq!(code, 200);
        let set = s.json(&format!("/api/{p}/settings"));
        assert!(!set["overridden"].to_string().contains("workers"), "{set}");
        // Every key is on the page with its default, the file's value and
        // the dashboard's; a limit can be lifted for a while (a wide
        // refactor's review, 2026-12-04), and the Bridge says so until the
        // lift ends, after which aiq goes back to the default by itself.
        let (code, r) = s.act(
            &p,
            r#"{"do":"set","key":"review_diff_lines","value":"5000","for_hours":24}"#,
        );
        assert_eq!(code, 200, "{r}");
        let set = s.json(&format!("/api/{p}/settings"));
        let row = set["all"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == "review_diff_lines")
            .unwrap()
            .clone();
        assert_eq!(row["default"], "800", "{row}");
        assert_eq!(row["dashboard"], "5000", "{row}");
        assert_eq!(row["value"], "5000", "{row}");
        assert!(row["until_ms"].as_i64().is_some(), "{row}");
        assert!(set["all"].to_string().contains(r#""key":"engine.claude""#));
        let core = s.json(&format!("/api/{p}/bridge_core"));
        assert!(
            core["settings_changed"]
                .to_string()
                .contains(r#""key":"review_diff_lines""#),
            "{core}"
        );
        for bad in [
            r#"{"do":"set","key":"review_diff_lines","value":"abc"}"#,
            r#"{"do":"set","key":"review_diff_lines","value":"9","for_hours":5}"#,
            r#"{"do":"set","key":"review_diff_lines"}"#,
            r#"{"do":"set","key":"main_branch","value":"trunk","for_hours":4}"#,
            r#"{"do":"set","key":"burst_max","value":"3"}"#,
        ] {
            let (code, r) = s.act(&p, bad);
            assert_ne!(code, 200, "{bad}: {r}");
        }
        // The lift's time passes (moved in aiq.db): the page shows the
        // default at once, and the next tick removes it with one event
        // (checked below, after this scenario's own ticks).
        let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
        db.execute(
            "UPDATE kv SET value = '1' WHERE key = 'setting_until:review_diff_lines'",
            [],
        )
        .unwrap();
        let set = s.json(&format!("/api/{p}/settings"));
        assert!(
            !set["overridden"].to_string().contains("review_diff_lines"),
            "{set}"
        );
        let core = s.json(&format!("/api/{p}/bridge_core"));
        assert!(
            !core["settings_changed"]
                .to_string()
                .contains("review_diff_lines"),
            "{core}"
        );
        // A gate script named by an absolute path inside the repository is
        // protected like a relative one, even with protected_paths set; one
        // outside the repository is a status warning.
        let out = serde_json::json!({"do": "set", "key": "gate",
            "value": format!("sh \"{}\"", t.dir.join("gate.sh").display())});
        let (code, r) = s.act(&p, &out.to_string());
        assert_eq!(code, 200, "{out}: {r}");
        let w = t.aiq_cfg(&["status"]).json["warnings"].to_string();
        assert!(w.contains("outside this repository"), "{w}");
        let script = t.repo.join("scripts").join("gate.sh");
        let gate = serde_json::json!({"do": "set", "key": "gate",
            "value": format!("sh \"{}\"", script.display())});
        let (code, r) = s.act(&p, &gate.to_string());
        assert_eq!(code, 200, "{gate}: {r}");
        let set = s.json(&format!("/api/{p}/settings"));
        assert!(
            set["protected"]
                .to_string()
                .contains(r#""scripts/gate.sh""#),
            "{set}"
        );
        let w = t.aiq_cfg(&["status"]).json["warnings"].to_string();
        assert!(!w.contains("outside this repository"), "{w}");
        let (code, _) = s.act(&p, r#"{"do":"set","key":"gate","value":""}"#);
        assert_eq!(code, 200);
        // Weekly measures: one chart per question, the owner's baseline
        // weeks, and "not measured" instead of a zero.
        let (code, r) = s.act(
            &p,
            r#"{"do":"set","key":"baseline","value":"lead_h 2026-11-23 0.9; first_pass 2026-11-23 71"}"#,
        );
        assert_eq!(code, 200, "{r}");
        let m = s.json(&format!("/api/{p}/measures"));
        let names: Vec<&str> = m["questions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| q["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["Faster", "Cheaper", "Quality", "Your time", "Comparable"]
        );
        let series = |k: &str| {
            m["questions"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|q| q["series"].as_array().unwrap())
                .find(|s| s["key"] == k)
                .unwrap()
                .clone()
        };
        assert_eq!(series("lead_h")["baseline"][0]["value"], 0.9, "{m}");
        assert!(
            series("risk")["note"]
                .as_str()
                .unwrap()
                .contains("not measured")
        );
        assert!(
            series("risk")["points"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v.is_null())
        );
        // Ship: the held publish has its chip and its X; main's commits not
        // on the remote can be pushed all, or up to one of them.
        t.write("own.txt", "mine\n");
        let own = t.branch_commit("own", &[("own.txt", "theirs\n")]);
        assert_eq!(t.aiq_cfg(&["land", "own"]).json["state"], "held");
        let ship = s.json(&format!("/api/{p}/page/ship"));
        let text = ship.to_string();
        assert!(text.contains(r#""chip":"held""#), "{ship}");
        assert!(text.contains(r#""do":"unqueue""#), "{ship}");
        assert!(text.contains("no remote main"), "{ship}");
        let waits = s.json(&format!("/api/{p}/waits"));
        assert!(
            waits.to_string().contains("Take it out of the queue"),
            "{waits}"
        );
        let (code, _) = s.act(&p, r#"{"do":"unqueue","id":"0000000"}"#);
        assert_eq!(code, 404);
        let (code, r) = s.act(&p, &format!(r#"{{"do":"unqueue","id":"{}"}}"#, &own[..10]));
        assert_eq!(code, 200, "{r}");
        assert_eq!(t.aiq_cfg(&["status"]).json["queue"], serde_json::json!([]));
        std::fs::remove_file(t.path("own.txt")).unwrap();
        let origin = t.dir.join("origin.git");
        t.git(&["init", "-q", "--bare", origin.to_str().unwrap()]);
        t.git(&["remote", "add", "origin", origin.to_str().unwrap()]);
        let (code, r) = s.act(&p, r#"{"do":"push","id":""}"#);
        assert_eq!(code, 200, "{r}");
        t.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        let one = t.main_sha();
        t.git(&["commit", "-q", "--allow-empty", "-m", "two"]);
        let ship = s.json(&format!("/api/{p}/page/ship"));
        let unpushed = ship["tables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["title"] == "Not on GitHub yet")
            .unwrap()
            .clone();
        assert_eq!(unpushed["rows"].as_array().unwrap().len(), 2, "{unpushed}");
        assert_eq!(unpushed["action"]["button"], "Push all");
        let (code, r) = s.act(&p, &format!(r#"{{"do":"push","id":"{one}"}}"#));
        assert_eq!(code, 200, "{r}");
        assert_eq!(t.git_in(&origin, &["rev-parse", "refs/heads/main"]), one);
        let (code, _) = s.act(&p, r#"{"do":"push","id":"0123456789abcdef"}"#);
        assert_ne!(code, 200);
        let (code, _) = s.act(&p, r#"{"do":"marker","text":"new gate"}"#);
        assert_eq!(code, 200);
        let b = s.json(&format!("/api/{p}/bridge?range=24h"));
        let marks = b["charts"]["markers"].to_string();
        assert!(marks.contains("new gate"), "{marks}");
        // Each marker names its kind, so the chart can colour and list it.
        let mine = b["charts"]["markers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "new gate")
            .unwrap()
            .clone();
        assert_eq!(mine["kind"], "owner", "{marks}");
    }
    // An allow approves the protected change, not the tip (DOC-9-10,
    // 2026-12-03). The owner allows it; the builder then submits a new tip
    // with a different protected change: aiq asks again.
    assert_eq!(t.aiq_cfg(&["allow", &id]).code, 0);
    let wt = t.dir.join(format!("wt-task-{id}"));
    let resubmit = |text: &str| {
        std::fs::write(wt.join("tools/aiq/x.cfg"), text).unwrap();
        t.git_in(&wt, &["add", "-A"]);
        t.git_in(&wt, &["commit", "-q", "--amend", "-m", "rebuilt"]);
        let sha = t.git_in(&wt, &["rev-parse", "HEAD"]);
        t.ait_ok(&["reopen", &id, "--reason", "rework"]);
        t.submit(&id, &sha, &["test:X"]);
        let rev =
            t.ait_ok(&["list", "--parent", &id, "--type", "review", "--all"])["issues"][0]["id"]
                .as_str()
                .unwrap()
                .to_string();
        let g = t.ait_ok(&["claim", &rev, "--as", "r1"])["claim"]["generation"].to_string();
        t.ait_ok(&[
            "done",
            &rev,
            "--summary",
            "ok",
            "--gen",
            &g,
            "--ran",
            "opus, high",
            "--as",
            "r1",
        ]);
    };
    resubmit("x\ny\n");
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["state"], "held", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap()
            .contains("it changed since you allowed it"),
        "{r}"
    );
    // Back to the protected change the owner allowed, on yet another tip:
    // it lands with no new allow.
    resubmit("x\n");
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &id)["state"], "published", "{}", o.stdout);
    // The dashboard's ended lift: removed by the first tick after its time,
    // with exactly one event, however many ticks follow.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let ended: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'setting' AND data LIKE '%5000 ended%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ended, 1);
}

#[test]
fn a_second_evidence_hold_blocks_and_wakes_the_owner() {
    let t = T::tenant("twoholds");
    // A bare name two passed tests share is ambiguous, not passed.
    ctl(&t, "nopass\npasskey A.Twin\npasskey B.Twin\n");
    let (id, _) = t.reviewed("Proof twice", &[("q.txt", "q\n")], &["test:Twin"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["state"], "held", "{}", o.stdout);
    let why = r["reason"].as_str().unwrap();
    assert!(
        why.contains("test Twin is ambiguous") && why.contains("A.Twin, B.Twin"),
        "{why}"
    );
    // The evidence is re-pointed, and still does not hold.
    t.ait_ok(&[
        "criteria",
        &id,
        "--check",
        "1",
        "--evidence",
        "test:Second.Key",
        "--force",
        "--as",
        "w1",
    ]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["to"], "blocked", "{}", o.stdout);
    let issue = t.issue(&id);
    assert_eq!(issue["issue"]["state"], "blocked");
    assert!(
        issue["issue"]["reason"]
            .as_str()
            .unwrap()
            .ends_with(" wake: owner")
    );
    let held = notes(&t, &id)
        .into_iter()
        .filter(|n| n.starts_with("finish held: "))
        .count();
    assert_eq!(held, 2);
}
