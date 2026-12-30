//! S5 and S6: a ready issue is built within a tick by a headless worker aiq
//! starts itself (here the scripted engine, examples/testengine.rs), aiq
//! submits it, and another model reviews it blind; a worker that stops
//! without finishing is resumed once in the same session, then the issue is
//! blocked for the owner; rework goes back to the builder's session.

use crate::common::{self, T};

fn worker<'a>(o: &'a common::Out, id: &str) -> Option<&'a serde_json::Value> {
    o.json["workers"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
}

fn state(o: &common::Out, id: &str) -> String {
    worker(o, id)
        .and_then(|r| r["state"].as_str())
        .unwrap_or("")
        .to_string()
}

/// The config the frame scenes leave behind: planning jobs on and the
/// owner's decisions file, committed to main when `commit` is set.
fn planning_on(t: &T, commit: bool) {
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(
        t.cfg(),
        format!("{cfg}frame_jobs = on\ndecisions = DECISIONS.md\n"),
    )
    .unwrap();
    t.write("DECISIONS.md", "- Colours come from the palette file.\n");
    if commit {
        t.git(&["add", "DECISIONS.md"]);
        t.git(&["commit", "-q", "-m", "owner decisions"]);
    }
}

#[test]
fn a_ready_issue_is_built_reviewed_blind_and_lands_with_no_session_open() {
    let t = T::tenant("build");
    t.with_engine(
        "workers = 1\nneeds_you_max = 1\ngoal = Ship the demo\nideas_per_day = 1\n\
         impact = git show --stat --format= HEAD\npolicy = oldest\n\
         review_rules = built.txt\nreview_facts = git diff --stat {base} {tip}\n",
    );
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write built.txt yes\nbuild commit\nbuild note builder says: trust me\n\
         build check test:Built.Works\nverify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Build A", "A is built");
    let b = t.ready("Build B", "B is built");
    let main = t.main_sha();

    // One item waits on the owner and needs_you_max is 1: no build starts.
    let q = t.ready("Owner question", "decided");
    t.ait_ok(&["state", &q, "blocked", "--reason", "which one? wake: owner"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(o.code, 6, "{}", o.stdout);
    let msg = o.json["error"]["message"].as_str().unwrap();
    assert!(msg.contains("workers: 1 item needs you"), "{msg}");
    assert!(t.engine_calls().is_empty());
    // Out of the way: a planned issue would be framed by an idle worker.
    t.ait_ok(&["state", &q, "dropped", "--reason", "test", "--force"]);

    // Agents do not authorize their own work: their ideas are capped per
    // day, and agent work an agent made ready is not built.
    let filed = |title: &str, state: &str| {
        t.ait_ok(&[
            "add",
            "APP",
            title,
            "--criteria",
            "x",
            "--state",
            state,
            "--as",
            "aiq-build-APP-9-99",
        ])["issue"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let idea1 = filed("Idea one", "idea");
    let idea2 = filed("Idea two", "idea");
    let self_made = filed("Agent made this ready", "ready");

    // Paused, or in the peak-hours window, no worker starts either.
    let p = t.aiq_cfg(&["pause", "--reason", "away today"]);
    assert_eq!(p.json["paused"], true, "{}", p.stdout);
    assert_eq!(p.json["reason"], "away today");
    let o = t.aiq_cfg(&["tick"]);
    let msg = o.json["error"]["message"].as_str().unwrap_or("");
    assert!(msg.contains("workers: paused: away today"), "{}", o.stdout);
    assert_eq!(t.aiq_cfg(&["status"]).json["paused"], "away today");
    assert_eq!(t.issue(&idea1)["issue"]["state"], "idea");
    assert_eq!(t.issue(&idea2)["issue"]["state"], "dropped");
    t.aiq_cfg(&["resume"]);
    // A machine-wide cap below this project's own `workers` binds too.
    assert_eq!(t.aiq(&["workers", "0"]).json["workers"], 0);
    let o = t.aiq_cfg(&["tick"]);
    let msg = o.json["error"]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("the machine's 0 workers are busy"),
        "{}",
        o.stdout
    );
    assert!(t.aiq(&["workers", "off"]).json["workers"].is_null());
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{cfg}peak_hours = 00:00-24:00\n")).unwrap();
    let o = t.aiq_cfg(&["tick"]);
    let msg = o.json["error"]["message"].as_str().unwrap_or("");
    assert!(msg.contains("workers: peak hours"), "{}", o.stdout);
    std::fs::write(t.cfg(), cfg).unwrap();
    assert!(t.engine_calls().is_empty());

    // Within a tick, A is claimed and built; one worker, so B waits.
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(state(&o, &a), "started", "{}", o.stdout);
    assert_eq!(worker(&o, &a).unwrap()["model"], "sonnet");
    assert!(worker(&o, &b).is_none(), "{}", o.stdout);
    let o = t.tick_until(&[], |o| state(o, &a) == "submitted");
    let tip = t.git(&["rev-parse", &format!("task/{a}")]);
    assert_eq!(worker(&o, &a).unwrap()["sha"], tip.as_str());

    // aiq, not the worker, submitted it: the note, in review, a review.
    let issue = t.issue(&a);
    assert_eq!(issue["issue"]["state"], "in_review");
    let notes: Vec<&str> = issue["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["body"].as_str())
        .collect();
    assert!(
        notes.contains(&format!("submitted {tip}").as_str()),
        "{notes:?}"
    );
    let revs = t.ait_ok(&["list", "--parent", &a, "--type", "review", "--all"]);
    let rev = revs["issues"][0]["id"].as_str().unwrap().to_string();
    let calls = t.engine_calls();
    assert!(
        calls[0].starts_with(&format!(
            "issue={a} attempt=1 session=aiq-build-{a} args=--model sonnet --session-id "
        )),
        "{calls:?}"
    );
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{a}.1"))).unwrap();
    assert!(brief.contains("Project goal: Ship the demo"), "{brief}");
    assert!(brief.contains("1. A is built"), "{brief}");
    // No green gate yet and no `test_keys`: keys as the gate names them.
    assert!(
        brief.contains("exactly as the gate's passed list names them. A test key is one name"),
        "{brief}"
    );
    // The owner's checkout and main are untouched by the build.
    assert_eq!(t.main_sha(), main);
    assert_eq!(t.porcelain(), "");

    // The review goes first, blind, to another model (opus); then B starts.
    // (B's own review may start in the same interval: at least three calls.)
    t.tick_until(&[], |_| t.engine_calls().len() >= 3);
    let calls = t.engine_calls();
    assert!(
        calls[1].starts_with(&format!(
            "issue={rev} attempt=1 session=aiq-verify-{rev} args=--model opus "
        )),
        "{calls:?}"
    );
    assert!(calls[2].starts_with(&format!("issue={b} ")), "{calls:?}");
    let blind = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.1"))).unwrap();
    assert!(
        blind.contains("A is built (proof: test:Built.Works)"),
        "{blind}"
    );
    assert!(blind.contains("+yes"), "{blind}");
    assert!(blind.contains("beyond the outcome"), "{blind}");
    // A diff that fits is shown whole: no list of files to read.
    assert!(blind.contains("Judge from the diff above"), "{blind}");
    assert!(!blind.contains("not shown above"), "{blind}");
    assert!(!blind.contains("read: <path"), "{blind}");
    assert!(!blind.contains("trust me"), "{blind}");
    // The impact trial: the project's impact command, in the review brief.
    assert!(blind.contains("## Impact"), "{blind}");
    assert!(blind.contains("built.txt"), "{blind}");
    // The project's rules, read from the tree under review (here a file
    // the change adds), and its facts command's output; a rules check and
    // a `rules` finding come with them.
    assert!(blind.contains("## Project rules"), "{blind}");
    assert!(
        blind.contains("(`built.txt` as this change has it)"),
        "{blind}"
    );
    assert!(blind.contains("6. Rules: the change follows"), "{blind}");
    assert!(blind.contains("reuse|rules>"), "{blind}");
    assert!(blind.contains("## Facts about this change"), "{blind}");
    assert!(blind.contains("1 file changed"), "{blind}");
    // The reviewer may look beyond the diff for reuse, never run anything.
    assert!(
        blind.contains("search the codebase to check reuse"),
        "{blind}"
    );
    assert!(blind.contains("do not run builds or tests"), "{blind}");

    // Reviewed by aiq's own reviewer, A lands on main with nobody at the PC.
    // (It may land in the same tick that started B: wait on the issue.)
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let land = t.git(&[
        "log",
        "-1",
        "--format=%s",
        "--grep",
        &format!("Issue-ID: {a}"),
        "main",
    ]);
    assert!(land.starts_with(&format!("Merge {a}:")), "{land}");
    let r = t.issue(&rev);
    assert_eq!(r["issue"]["state"], "done");
    assert_eq!(r["issue"]["ran"], "opus");
    assert_eq!(t.read("built.txt"), "yes\n");
    // Skipped work is shown even when the tick has nothing else to do.
    let skipped = |o: &common::Out| {
        worker(o, &self_made)
            .filter(|w| w["state"] == "skipped")
            .map(|w| w["reason"].as_str().unwrap_or("").to_string())
            .or_else(|| {
                let m = o.json["error"]["message"].as_str().unwrap_or("");
                m.split_once(&format!("skipped {self_made}: "))
                    .map(|(_, r)| r.to_string())
            })
    };
    let o = t.tick_until(&[], |o| skipped(o).is_some());
    let why = skipped(&o).unwrap();
    assert!(why.contains("owner promotes it"), "{why}");
    assert!(!t.engine_calls().iter().any(|c| c.contains(&self_made)));

    // The week's transcript sample: three finished jobs, kept all week.
    // Once the owner has read them, jobs that finish later do not bring a
    // new sample (incident: a fresh one every few minutes on a busy day).
    t.tick_until(&[], |_| t.issue(&b)["issue"]["state"] == "done");
    let samples = |s: &common::serve::Server, p: &str| -> Vec<String> {
        s.json(&format!("/api/{p}/waits"))["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "Transcript sample")
            .map(|i| i["id"].as_str().unwrap().to_string())
            .collect()
    };
    let p = {
        let s = t.serve();
        let p = s.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let picked = samples(&s, &p);
        assert_eq!(picked.len(), 3, "{picked:?}");
        assert_eq!(samples(&s, &p), picked);
        for id in &picked {
            let (code, r) = s.act(&p, &format!(r#"{{"do":"read","id":"{id}"}}"#));
            assert_eq!(code, 200, "{r}");
        }
        assert!(samples(&s, &p).is_empty());
        p
    };
    // Four more issues: eight more finished jobs, any of which the old
    // rolling pick would have shown in place of a read one.
    for n in 1..=4 {
        std::fs::write(
            t.dir.join("engine.ctl"),
            format!("build write more{n}.txt yes\nbuild commit\nbuild check test:More.Works\nverify verdict pass\n"),
        )
        .unwrap();
        if n == 3 {
            // A rules file the tree does not have and a facts command that
            // fails: no rules, the facts missing, the review still runs.
            let cfg = std::fs::read_to_string(t.cfg()).unwrap();
            let cfg = cfg
                .replace("review_rules = built.txt", "review_rules = nope.md")
                .replace("review_facts = git diff", "review_facts = git no-such");
            std::fs::write(t.cfg(), cfg).unwrap();
        }
        if n == 2 {
            // The project prints its own keys for builders (OPS-101-18).
            let cfg = std::fs::read_to_string(t.cfg()).unwrap();
            std::fs::write(t.cfg(), format!("{cfg}test_keys = tools/test-keys\n")).unwrap();
        }
        let c = t.ready(&format!("Build more {n}"), "more is built");
        t.tick_until(&[], |_| t.issue(&c)["issue"]["state"] == "done");
        let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{c}.1"))).unwrap();
        // Before: an example from the last green gate; after: the command.
        let want = if n == 1 {
            "names them (one from its last green gate: `Built.Works`)"
        } else {
            "exactly as `tools/test-keys` prints them for the tests you ran"
        };
        assert!(brief.contains(want), "{n}: {brief}");
        if n == 3 {
            let calls = t.engine_calls();
            let rev = calls
                .iter()
                .rev()
                .find_map(|c| c.split("session=aiq-verify-").nth(1))
                .and_then(|r| r.split_whitespace().next())
                .unwrap();
            let blind =
                std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.1"))).unwrap();
            assert!(!blind.contains("## Project rules"), "{blind}");
            assert!(!blind.contains("|rules"), "{blind}");
            assert!(
                blind.contains("The project's facts are missing: `review_facts` exited with"),
                "{blind}"
            );
        }
    }
    assert!(samples(&t.serve(), &p).is_empty());

    // What a job did, without reading its log: the digest kept at its end.
    let d = t.aiq_cfg(&["log", "1", "--digest"]);
    assert_eq!(d.code, 0, "{}", d.stdout);
    assert_eq!(
        d.json["digest"]["result"]["subtype"], "success",
        "{}",
        d.stdout
    );
    let tail = t.aiq_cfg(&["log", "1", "--tail", "2"]);
    assert_eq!(tail.json["tail"].as_array().map_or(0, Vec::len), 2);
    // With a price, the numbers put money on the tokens the jobs spent.
    assert_eq!(t.aiq_cfg(&["price", "sonnet", "3", "15"]).code, 0);
    assert_eq!(t.aiq_cfg(&["marker", "add", "new", "prompt"]).code, 0);
    let s = t.aiq_cfg(&["stats", "--since", "1d"]);
    let n = &s.json["projects"][0];
    assert!(n["published"].as_i64().unwrap_or(0) >= 1, "{}", s.stdout);
    assert!(n["tokens"].as_i64().unwrap_or(0) > 0, "{}", s.stdout);
    assert!(n["money"].as_f64().unwrap_or(0.0) > 0.0, "{}", s.stdout);
    // New tokens leave the cache reads out, and the parts add up.
    let (all, new, cached) = (
        n["tokens"].as_i64().unwrap_or(0),
        n["new_tokens"].as_i64().unwrap_or(-1),
        n["cache_read_tokens"].as_i64().unwrap_or(-1),
    );
    assert!(
        new >= 0 && cached >= 0 && new + cached == all,
        "{}",
        s.stdout
    );
    // Each trial reports its measures; every pick can be replayed.
    let tr = t.aiq_cfg(&["trial"]);
    assert!(
        tr.json["impact"]["arms"][0]["reviews"]
            .as_i64()
            .unwrap_or(0)
            >= 1,
        "{}",
        tr.stdout
    );
    let r = t.aiq_cfg(&["replay", "--policy", "smallest"]);
    assert!(r.json["picks"].as_i64().unwrap_or(0) >= 2, "{}", r.stdout);
    let m = t.aiq_cfg(&["marker", "list"]);
    assert_eq!(m.json["markers"][0]["name"], "new prompt", "{}", m.stdout);
    assert!(
        m.json["markers"][0]["at_ms"].as_i64().is_some(),
        "{}",
        m.stdout
    );

    // On another PC too (2026-12-02: the owner's laptop could take none of
    // the work). It joins the host's `aiq serve --lan` with its own token
    // and clone; this PC keeps no worker slot, so the build, its review and
    // the gate all run on the laptop, and the work lands here.
    common::agent::lan_certs(&t);
    let token = t.aiq(&["remote", "add", "laptop"]).json["token"]
        .as_str()
        .unwrap()
        .to_string();
    let srv = t.serve_with(&["--lan"]);
    let laptop = common::agent::Laptop::new(&t, &srv, &token);
    // Before its clone is registered there, the check says what to run.
    let o = laptop.aiq(&["agent", "--check"]);
    assert_eq!(o.code, 7, "{}", o.stdout);
    assert!(
        o.stdout.contains("not registered on this PC"),
        "{}",
        o.stdout
    );
    assert!(o.stdout.contains("aiq project add"), "{}", o.stdout);
    laptop.register(&p);
    let o = laptop.aiq(&["agent", "--check"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["projects_ok"][0], p.as_str(), "{}", o.stdout);
    let _agent = laptop.start();
    let online = || {
        t.aiq(&["machines"]).json["machines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "laptop" && m["online"] == true && m["slots"] == 2)
    };
    common::agent::wait_for(online);
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(
        t.cfg(),
        format!(
            "{}gate_machines = agents\n",
            cfg.replace("workers = 1", "workers = 0")
        ),
    )
    .unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write laptop.txt yes\nbuild commit\nbuild check test:Laptop.Works\nverify verdict pass\n",
    )
    .unwrap();
    let c = t.ready("Build C on the laptop", "C is built");
    t.tick_until(&[], |_| t.issue(&c)["issue"]["state"] == "done");
    assert_eq!(t.read("laptop.txt"), "yes\n");
    let wts = laptop.clone_dir().parent().unwrap().join("demo.worktrees");
    assert!(
        wts.join(format!("task-{c}")).is_dir(),
        "built on the laptop"
    );
    assert!(wts.join("gate").is_dir(), "gated on the laptop");
    // There too the builder ran low and the gate at normal priority.
    let how = |f: &str| std::fs::read_to_string(t.dir.join(f)).unwrap();
    assert!(how("engine.ctl.cpu.build").starts_with("lowered=1 "));
    assert!(how("gate.ctl.cpu").starts_with("lowered=0 "));
    // The laptop's build ran under the token ceiling too (0.8.6 dropped it
    // on the way to an agent, rework included).
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let ceilings: Vec<i64> = db
        .prepare(
            "SELECT json_extract(value, '$.spec.ceiling') FROM kv WHERE project = '*tasks'
             AND json_extract(value, '$.kind') = 'job'
             AND json_extract(value, '$.spec.ceiling') IS NOT NULL",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(ceilings.iter().any(|c| *c >= 1_000_000), "{ceilings:?}");
    let calls = t.engine_calls();
    assert!(
        calls
            .iter()
            .any(|l| l.starts_with(&format!("issue={c} attempt=1 session=aiq-build-{c} "))),
        "{calls:?}"
    );
    let m = srv.json("/api/machines");
    let lap = m["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "laptop")
        .unwrap();
    assert_eq!(lap["role"], "agent", "{m}");
    // Taking over the host role needs the laptop's own certificate.
    let o = t.aiq(&["migrate", "--to", "laptop"]);
    assert_eq!(o.code, 4, "{}", o.stdout);
    assert!(o.stdout.contains("make-cert"), "{}", o.stdout);

    // With its own certificate it takes the host role over: no new work
    // starts here, then aiq.db, main and the devices move to the laptop,
    // and this PC's `aiq run` joins it as an agent.
    drop(_agent);
    let ltls = laptop.home.join("tls");
    std::fs::create_dir_all(&ltls).unwrap();
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::fs::copy(fixtures.join("lan-cert.pem"), ltls.join("cert.pem")).unwrap();
    std::fs::copy(fixtures.join("lan-key.pem"), ltls.join("key.pem")).unwrap();
    let port = common::agent::free_pair().to_string();
    let _agent = laptop.start_with(&["--lan-port", &port]);
    let hostable = || {
        t.aiq(&["machines"]).json["machines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "laptop" && m["online"] == true && m["fingerprint"].is_string())
    };
    common::agent::wait_for(hostable);
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", &p]).code, 0);
    let c = t.cfg().to_string_lossy().to_string();
    let run = common::agent::Running::spawn(
        t.aiq_cmd(&t.repo, &["run", "--interval", "1", "--config", &c], &[])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    );
    let o = t.aiq(&["migrate", "--to", "laptop"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["state"], "draining", "{}", o.stdout);
    common::agent::wait_for(|| t.aiq(&["migrate"]).json["migrate"]["state"] == "done");
    // The laptop is the host: it has the jobs, main, and this PC as agent.
    let main = t.main_sha();
    common::agent::wait_for(|| {
        laptop.aiq(&["machines"]).json["machines"]
            .as_array()
            .is_some_and(|m| {
                m.iter()
                    .any(|m| m["role"] == "agent" && m["online"] == true)
            })
    });
    let lmain = t.git_in(laptop.clone_dir(), &["rev-parse", "refs/heads/main"]);
    assert_eq!(lmain, main);
    let s = laptop.aiq(&["stats", "--since", "1d"]);
    assert!(
        s.json["projects"][0]["published"].as_i64().unwrap_or(0) >= 1,
        "{}",
        s.stdout
    );
    drop(run);
}

#[test]
fn a_worker_that_stops_is_resumed_once_in_its_session_then_blocked() {
    let t = T::tenant("resume");
    // A minute lasts 300 ms here, so "no output for 2 minutes" is 0.6 s.
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    // boot_budget is above the fresh session's start-up (175) and below
    // the resume's first request, which replays the history (90,175).
    // Items this scene leaves waiting on the owner must not hold its later
    // builds: the needs-you hold has its own scenario.
    t.with_engine("stall_minutes = 2\nboot_budget = 1000\nneeds_you_max = 100\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build sleep 30\non 2 build sleep 30\n",
    )
    .unwrap();
    let a = t.ready("Stuck", "it is done");

    let o = t.aiq_env(&["tick"], &fast);
    assert_eq!(state(&o, &a), "started", "{}", o.stdout);
    let o = t.tick_until(&fast, |o| state(o, &a) == "resumed");
    let why = worker(&o, &a).unwrap()["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(why.contains("no new output"), "{why}");
    let o = t.tick_until(&fast, |o| state(o, &a) == "blocked");
    let why = worker(&o, &a).unwrap()["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(why.contains("no new output"), "{why}");

    let issue = t.issue(&a);
    assert_eq!(issue["issue"]["state"], "blocked");
    let reason = issue["issue"]["reason"].as_str().unwrap();
    assert!(reason.starts_with("build stopped twice: "), "{reason}");
    assert!(reason.ends_with(" wake: owner"), "{reason}");
    // The worker is gone but its claim is not (as after a stopped aiq
    // run): the link card names it and its fix releases it.
    assert_eq!(issue["claim"]["status"], "live", "{issue}");
    {
        let srv = t.serve();
        let p = srv.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let slow = srv.json(&format!("/api/{p}/bridge_ait"));
        let orphan = slow["links"][0]["mismatches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == a.as_str() && m["kind"] == "orphan");
        assert!(orphan, "{slow}");
        let (code, r) = srv.act(&p, r#"{"do":"fix_link"}"#);
        assert_eq!(code, 200, "{r}");
        let fixed = r["fixed"].as_array().unwrap();
        assert!(fixed.iter().any(|f| f["id"] == a.as_str()), "{r}");
        assert!(t.issue(&a)["claim"]["session"].is_null());
    }
    // A tick releases such a claim by itself, as the session that holds it.
    let k = t.ready("Killed", "it is done");
    let ks = format!("aiq-build-{k}");
    t.ait_as(&ks, &["claim", &k]);
    t.ait_as(
        &ks,
        &[
            "state",
            &k,
            "blocked",
            "--reason",
            "the worker process is gone wake: owner",
        ],
    );
    let o = t.aiq_env(&["tick"], &fast);
    assert!(t.issue(&k)["claim"]["session"].is_null(), "{}", o.stdout);
    assert_eq!(t.issue(&k)["issue"]["state"], "blocked");
    // Out of the owner's queue again, so it does not count toward
    // needs_you_max below.
    t.ait_ok(&["state", &k, "dropped", "--reason", "test", "--force"]);
    // The same ait session and the same engine session, resumed.
    let calls = t.engine_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let first = calls[0].split("--session-id ").nth(1).unwrap().to_string();
    assert!(calls[1].starts_with(&format!("issue={a} attempt=2 session=aiq-build-{a} ")));
    assert!(
        calls[1].ends_with(&format!("--resume {first}")),
        "{calls:?}"
    );
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{a}.2"))).unwrap();
    assert!(brief.contains("You are resuming"), "{brief}");
    assert!(brief.contains("no new output"), "{brief}");
    // Blocked issues are not built again.
    let o = t.aiq_env(&["tick"], &fast);
    assert_eq!(t.engine_calls().len(), 2, "{}", o.stdout);
    // The resume's replayed history is not start-up cost: no boot alarm.
    let o = t.aiq_cfg(&["status"]);
    let needs = o.json["needs_you"].as_array().unwrap();
    assert!(!needs.iter().any(|n| n["kind"] == "boot"), "{}", o.stdout);

    // With standing advice (2026-12-05: six of eleven waits were builders
    // aiq had stopped, all answered with the same words), a second stop of
    // the same cause starts the build once more in a fresh session with the advice, and
    // only the stop after that waits on the owner.
    // Its first build reads 16M tokens, over the fixed limit of 15M, and the
    // run after it is a fresh session.
    let plain = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(
        t.cfg(),
        format!(
            "{plain}stop_advice = Run the tests in the foreground, filtered.\nstuck_tokens = 0\n"
        ),
    )
    .unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build stretch 9000000\non 1 build usage 7000000\non 1 build sleep 30\non 2 build exit 3\non 3 build exit 3\non 4 build exit 3\n",
    )
    .unwrap();
    let v = t.ready("Advised", "it is done");
    let o = t.tick_until(&fast, |o| state(o, &v) == "resumed");
    let why = worker(&o, &v).unwrap()["reason"].as_str().unwrap();
    // Both stretches (16,000,000) plus the brief, which the live count adds
    // at a token per two bytes (a brief of a few kilobytes).
    let read: i64 = why
        .strip_prefix("stopped at the token ceiling: ")
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("{why}"));
    assert!((16_000_000..16_010_000).contains(&read), "{why}");
    assert!(
        why.contains("over the limit of 15000000 (build_tokens_max)"),
        "{why}"
    );
    // Killed after one stretch's result and another request, the job
    // records every stretch and what followed (until 2026-12-14 only the
    // last result counted: 9,000,000).
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let read: i64 = db
        .query_row(
            "SELECT tokens_in FROM jobs WHERE issue = ?1 AND kind = 'build' AND attempt = 1",
            [&v],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(read, 16_000_000);
    let o = t.tick_until(&fast, |o| {
        state(o, &v) == "resumed"
            && worker(o, &v).unwrap()["reason"]
                .as_str()
                .is_some_and(|r| r.contains("Advice: Run the tests in the foreground"))
    });
    assert_ne!(t.issue(&v)["issue"]["state"], "blocked", "{}", o.stdout);
    t.tick_until(&fast, |o| state(o, &v) == "blocked");
    let calls: Vec<String> = t
        .engine_calls()
        .into_iter()
        .filter(|c| c.starts_with(&format!("issue={v} ")))
        .collect();
    assert_eq!(calls.len(), 4, "{calls:?}");
    // The run after the ceiling is a fresh session, told why.
    assert!(!calls[1].contains("--resume"), "{calls:?}");
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{v}.2"))).unwrap();
    assert!(brief.contains("This is a new session"), "{brief}");
    assert!(brief.contains("token ceiling"), "{brief}");
    // The advised run is a fresh session, told the stop and the advice.
    assert!(!calls[3].contains("--resume"), "{calls:?}");
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{v}.4"))).unwrap();
    assert!(brief.contains("This is a new session"), "{brief}");
    assert!(brief.contains("Run the tests in the foreground"), "{brief}");
    // Triage gives it one more run (seeded as triage's applied retry). Its
    // next stop goes to the owner: the count is kept by aiq, not by the
    // run, so it does not start again (2026-12-14: 0, 1, 0, 1 stops).
    let project: String = db
        .query_row("SELECT project FROM jobs WHERE issue = ?1", [&v], |r| {
            r.get(0)
        })
        .unwrap();
    db.execute(
        "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
         VALUES (0, ?1, ?2, 'triage', 'applied', '{\"action\":\"retry\"}')",
        [&project, &v],
    )
    .unwrap();
    std::fs::write(t.dir.join("engine.ctl"), "build exit 3\n").unwrap();
    t.ait_ok(&["state", &v, "ready", "--reason", "triage: retry", "--force"]);
    t.tick_until(&fast, |_| t.issue(&v)["issue"]["state"] == "blocked");
    let reason = t.issue(&v)["issue"]["reason"].as_str().unwrap().to_string();
    assert!(
        reason.starts_with("build stopped again after triage's retry: "),
        "{reason}"
    );
    t.ait_ok(&["state", &v, "dropped", "--reason", "test", "--force"]);
    std::fs::write(t.cfg(), plain).unwrap();
    // Its three stopped runs would open the breaker for what follows.
    t.aiq_cfg(&["resume"]);
}

#[test]
fn a_build_stopped_by_the_usage_limit_waits_for_the_reset_and_carries_on() {
    let t = T::tenant("usage");
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    t.with_engine("stall_minutes = 2\nboot_budget = 1000\nneeds_you_max = 100\n");

    // The plan usage limit (the 2026-12-02 overnight stall): a build that
    // dies on it is paused until the reset, not counted as a stop and not
    // sent to the owner; while the limit holds nothing is launched and
    // status says why; after the reset it carries on. The reset is an
    // hour away and the scene moves aiq's clock past it, so no step races
    // a real window (a 5 s one lapsed before status ran on a slow PC).
    let resets = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!("on 1 build usage 200000\non 1 build limit {resets}\n"),
    )
    .unwrap();
    let u = t.ready("Limited", "it is done");
    let o = t.tick_until(&fast, |o| state(o, &u) == "paused");
    let why = worker(&o, &u).unwrap()["reason"].as_str().unwrap();
    assert!(why.contains("usage limit"), "{why}");
    let calls = t.engine_calls_at_least(1).len();
    let o = t.aiq_cfg(&["status"]);
    let idle = o.json["idle"].as_str().unwrap_or("");
    assert!(idle.contains("usage limit is reached"), "{}", o.stdout);
    let o = t.aiq_env(&["tick"], &fast);
    assert_eq!(t.engine_calls().len(), calls, "{}", o.stdout);

    let later = [
        ("AIQ_TEST_MINUTE_MS", "300"),
        ("AIQ_TEST_CLOCK_MS", "3700000"),
    ];
    t.tick_until(&later, |o| state(o, &u) == "resumed");
    let calls = t.engine_calls_at_least(calls + 1);
    let last = calls.last().unwrap();
    assert!(
        last.starts_with(&format!("issue={u} attempt=2 session=aiq-build-{u} ")),
        "{calls:?}"
    );
    // Its session had grown to 200,000 tokens of context, more than a
    // resume should replay on every request (APP-7-05 read 430,000 per
    // request): it carries on in a new session, told so by its brief.
    assert!(!last.contains("--resume"), "{calls:?}");
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{u}.2"))).unwrap();
    assert!(brief.contains("This is a new session"), "{brief}");
    assert!(brief.contains("usage limit stopped it"), "{brief}");
    assert_ne!(t.issue(&u)["issue"]["state"], "blocked");
}

#[test]
fn a_time_limit_or_an_early_exit_pauses_or_stops_a_build_without_charging_it() {
    let t = T::tenant("resume");
    // A minute lasts 300 ms here, so "no output for 2 minutes" is 0.6 s.
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    // boot_budget is above the fresh session's start-up (175) and below
    // the resume's first request, which replays the history (90,175).
    // Items this scene leaves waiting on the owner must not hold its later
    // builds: the needs-you hold has its own scenario.
    t.with_engine("stall_minutes = 2\nboot_budget = 1000\nneeds_you_max = 100\n");

    // A build stopped at its time limit (2026-12-14: one ran 150 minutes
    // with no commit, then 150 more). One that committed in that run gets
    // one 30-minute continuation, and a second time-limit stop goes to
    // the owner; one that made no commit goes to the owner at once, told
    // what it was doing. Neither block is triage's.
    let plain = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(
        t.cfg(),
        plain.replace(
            "stall_minutes = 2\n",
            "stall_minutes = 100\ntimeout.build = 5\n",
        ),
    )
    .unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write late.txt yes\non 1 build commit\non 1 build sleep 60\n\
         on 2 build sleep 60\n",
    )
    .unwrap();
    let late = t.ready("Late", "it is done");
    let o = t.tick_until(&fast, |o| state(o, &late) == "resumed");
    let why = worker(&o, &late).unwrap()["reason"].as_str().unwrap();
    assert!(
        why.starts_with("stopped at the time limit (5 min), after 1 commit(s) of its own"),
        "{why}"
    );
    t.tick_until(&fast, |_| t.issue(&late)["issue"]["state"] == "blocked");
    let reason = t.issue(&late)["issue"]["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        reason.starts_with(
            "build stopped at the time limit again after its 30-minute continuation: \
             stopped at the time limit (30 min)"
        ),
        "{reason}"
    );
    let calls = t.engine_calls();
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with(&format!("issue={late} attempt=2 "))),
        "{calls:?}"
    );
    std::fs::write(t.dir.join("engine.ctl"), "on 1 build sleep 60\n").unwrap();
    let idle = t.ready("Idle", "it is done");
    t.tick_until(&fast, |_| t.issue(&idle)["issue"]["state"] == "blocked");
    let reason = t.issue(&idle)["issue"]["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        reason.starts_with("stopped at the time limit (5 min) with no commits; it was: "),
        "{reason}"
    );
    assert!(
        !t.engine_calls()
            .iter()
            .any(|c| c.starts_with(&format!("issue={idle} attempt=2 "))),
    );
    for i in [&late, &idle] {
        t.ait_ok(&["state", i, "dropped", "--reason", "test", "--force"]);
    }
    std::fs::write(t.cfg(), plain).unwrap();
    t.aiq_cfg(&["resume"]);

    // A run that finishes and only talks about rate limits did not die on
    // one (2026-12-04: a passing review of a rate-limiter change opened the
    // breaker for 30 minutes): the breaker stays closed and nothing pauses.
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write limiter.txt yes\nbuild commit\nbuild check test:Limiter.Works\n\
         build say Done: the call past the rate limit gets API Error: 429 in its test.\n",
    )
    .unwrap();
    let r = t.ready("Rate limiter", "the limiter works");
    let o = t.tick_until(&fast, |o| state(o, &r) == "submitted");
    assert!(worker(&o, &r).is_some(), "{}", o.stdout);
    let o = t.aiq_cfg(&["status"]);
    let idle = o.json["idle"].as_str().unwrap_or("");
    assert!(!idle.contains("breaker open"), "{}", o.stdout);
    assert!(!idle.contains("usage limit"), "{}", o.stdout);
    t.ait_ok(&["state", &r, "dropped", "--reason", "test", "--force"]);

    // A run that exits 0 while its subagent is still working (APP-6-10's
    // job 70: "the subagent is still working", recorded as done) is not
    // finished: it is resumed and told to finish the work itself.
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build subagent fix merged build\non 2 build question\n",
    )
    .unwrap();
    let s = t.ready("Delegated", "it is done");
    let o = t.tick_until(&fast, |o| state(o, &s) == "resumed");
    let why = worker(&o, &s).unwrap()["reason"].as_str().unwrap();
    assert!(
        why.contains("subagent was still working (fix merged build)"),
        "{why}"
    );
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{s}.2"))).unwrap();
    assert!(brief.contains("do not start subagents"), "{brief}");
    // The resumed run gives the issue back (a question), so no failed job
    // is left to count toward the breaker in the scenes below.
    t.tick_until(&fast, |o| state(o, &s) == "released");
    t.ait_ok(&["state", &s, "dropped", "--reason", "test", "--force"]);
}

#[test]
fn frame_jobs_plans_loops_and_delegations() {
    let t = T::tenant("resume");
    // A minute lasts 300 ms here, so "no output for 2 minutes" is 0.6 s.
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    // boot_budget is above the fresh session's start-up (175) and below
    // the resume's first request, which replays the history (90,175).
    // Items this scene leaves waiting on the owner must not hold its later
    // builds: the needs-you hold has its own scenario.
    t.with_engine("stall_minutes = 2\nboot_budget = 1000\nneeds_you_max = 100\n");

    // Frame jobs (frame_jobs = on): a worker's question is answered by a
    // planner before the issue is built again, and a planned issue is split
    // into ready child issues that aiq files.
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    // The owner's decisions file goes into every planner's brief.
    std::fs::write(
        t.cfg(),
        format!("{cfg}frame_jobs = on\ndecisions = DECISIONS.md\n"),
    )
    .unwrap();
    t.write("DECISIONS.md", "- Colours come from the palette file.\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "frame plan answer: Red.\nframe plan child: Wire it | It is wired | wired works\n\
         frame plan child: Test it | It is tested | tests run\nframe plan needs: 2 1\n",
    )
    .unwrap();
    let q = t.ready("Colour", "the colour is set");
    t.ait_ok(&["note", &q, "question: which colour?"]);
    // The planned issue is the last number of its id group, so ait has no
    // number left for a child there (2026-12-08: such an issue was planned
    // again and again for 14 hours, each filing refused as group full).
    let p = t.ait_ok(&["add", "APP-9-99", "Big feature", "--state", "planned"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // The frame job and the build share the brief file name (same issue,
    // attempt 1); the build's brief carries the planner's answer.
    t.tick_until(&fast, |_| {
        std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{q}.1"))).is_ok_and(|b| {
            b.starts_with("# ") && !b.starts_with("# Plan") && b.contains("answer: Red.")
        })
    });
    let o = t.tick_until(&fast, |_| {
        t.ait_ok(&["list", "--parent", &p])["issues"]
            .as_array()
            .is_some_and(|a| a.len() == 2)
    });
    let kids = t.ait_ok(&["list", "--parent", &p, "--all"]);
    let kids = kids["issues"].as_array().unwrap();
    assert!(kids.iter().all(|k| k["state"] != "idea"), "{}", o.stdout);
    assert!(
        kids.iter()
            .all(|k| !k["id"].as_str().unwrap().starts_with("APP-9-")),
        "{kids:?}"
    );
    let first = kids[0]["id"].as_str().unwrap();
    let notes = t.issue(first)["notes"].to_string();
    assert!(notes.contains("origin: agent frame job"), "{notes}");
    assert!(t.issue(&p)["notes"].to_string().contains("framed into"));
    let plan = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{p}.1"))).unwrap();
    assert!(plan.contains("Decisions the owner already made"), "{plan}");
    assert!(plan.contains("palette file"), "{plan}");
    // Framed once: the next ticks do not plan it again.
    t.aiq_env(&["tick"], &fast);
    t.aiq_env(&["tick"], &fast);
    let kids = t.ait_ok(&["list", "--parent", &p, "--all"]);
    assert_eq!(kids["issues"].as_array().unwrap().len(), 2, "{kids}");

    // A plan ait refuses to file (links that close a cycle) is planned
    // once: the issue waits for the owner with ait's reason, the children
    // filed before the refusal are dropped unbuilt, and later ticks plan
    // nothing. Once the owner sets it back to planned it is planned again.
    // A title over ait's limit is no refusal: aiq files it cut to 300
    // characters (ait's limits are fitted before every call, 2026-12-14).
    let long = "x".repeat(400);
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "frame plan child: Fine | ok | ok works\nframe plan child: {long} | o | c\n\
             frame plan needs: 1 2\nframe plan needs: 2 1\n"
        ),
    )
    .unwrap();
    let r = t.ait_ok(&["add", "APP", "Refused plan", "--state", "planned"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // The tick goes on: no aiq error, at most nothing left to do.
    let calm = |o: &common::Out| o.code == 0 || o.json["error"]["code"] == "NOTHING_TO_DO";
    let o = t.tick_until(&fast, |_| t.issue(&r)["issue"]["state"] == "blocked");
    assert!(calm(&o), "{}", o.stdout);
    let why = t.issue(&r)["issue"]["reason"].to_string();
    assert!(
        why.contains("could not record") && why.contains("cycle"),
        "{why}"
    );
    let filed = t.ait_ok(&["list", "--parent", &r, "--all"]);
    let filed = filed["issues"].as_array().unwrap();
    assert_eq!(filed.len(), 2, "{filed:?}");
    assert!(filed.iter().all(|k| k["state"] == "dropped"), "{filed:?}");
    assert!(
        filed.iter().any(|k| k["title"]
            .as_str()
            .is_some_and(|t| t.chars().count() == 300 && t.ends_with('…'))),
        "{filed:?}"
    );
    for _ in 0..2 {
        let o = t.aiq_env(&["tick"], &fast);
        assert!(calm(&o), "{}", o.stdout);
    }
    assert_eq!(t.issue(&r)["issue"]["state"], "blocked");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "frame plan child: Fine | ok | ok works\n",
    )
    .unwrap();
    t.ait_ok(&[
        "state",
        &r,
        "planned",
        "--reason",
        "owner fixed it",
        "--force",
    ]);
    t.tick_until(&fast, |_| {
        t.ait_ok(&["list", "--parent", &r])["issues"]
            .as_array()
            .is_some_and(|a| a.len() == 1)
    });
    for k in t.ait_ok(&["list", "--parent", &r])["issues"]
        .as_array()
        .unwrap()
    {
        let k = k["id"].as_str().unwrap();
        t.ait_ok(&["state", k, "dropped", "--reason", "test", "--force"]);
    }

    // A worker that repeats the same tool call 3 times with no commit and
    // gets the same answer each time makes no progress: stopped and
    // resumed once with the reason. (A poll whose answer changes is not a
    // loop: builders polling a test run were stopped that way, 2026-12-04.)
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build tool Bash git status\nbuild tool Bash git status\nbuild tool Bash git status\n\
         build sleep 30\n",
    )
    .unwrap();
    for k in kids["issues"].as_array().unwrap() {
        let k = k["id"].as_str().unwrap();
        t.ait_ok(&["state", k, "dropped", "--reason", "test", "--force"]);
    }
    let l = t.ready("Loop", "it loops");
    let o = t.tick_until(&fast, |o| state(o, &l) == "resumed");
    let why = worker(&o, &l).unwrap()["reason"].as_str().unwrap();
    assert!(why.contains("the same Bash call 3 times"), "{why}");

    // An issue blocked on the owner, as a builder that stopped twice
    // leaves it.
    let a = t.ready("Stuck", "it is done");
    t.ait_ok(&[
        "state",
        &a,
        "blocked",
        "--reason",
        "build stopped twice: no new output wake: owner",
        "--force",
    ]);

    // The owner delegates (2026-12-03: a delegation of 26
    // ids claimed them all at once and dropped the rest at ait's WIP
    // limit). The ids are queued and nothing is claimed; the next free
    // workers start them in order: the ready issue is built, the idea
    // framed. The blocked issue shows its question instead.
    let d = t.ready("Delegated", "it is done");
    let idea = t.ait_ok(&["add", "APP", "An idea", "--state", "idea"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let o = t.aiq_env(&["delegate", &d, &idea, &a], &fast);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let rows = o.json["delegated"].as_array().unwrap();
    let st = |id: &str| rows.iter().find(|r| r["issue"] == id).unwrap()["state"].clone();
    assert_eq!(st(&d), "queued", "{}", o.stdout);
    assert_eq!(st(&idea), "queued", "{}", o.stdout);
    assert_eq!(st(&a), "waits on you", "{}", o.stdout);
    assert_eq!(o.json["queue"].as_array().unwrap().len(), 2, "{}", o.stdout);
    assert!(
        t.issue(&d)["claim"].is_null(),
        "claimed before a worker started"
    );
    let r = rows.iter().find(|r| r["issue"] == a.as_str()).unwrap();
    assert!(
        r["reason"].as_str().unwrap().contains("wake: owner"),
        "{}",
        o.stdout
    );
    // Each starts on the tick that finds it a free worker, not always the
    // same one.
    let seen = std::cell::RefCell::new((false, false));
    t.tick_until(&fast, |o| {
        let mut s = seen.borrow_mut();
        s.0 |= state(o, &d) == "building";
        s.1 |= state(o, &idea) == "framing";
        s.0 && s.1
    });
    assert_eq!(t.issue(&d)["claim"]["session"], format!("aiq-build-{d}"));
    // Both stop (the build loops twice, the planner proposes nothing) and
    // wait on the owner, which frees the workers again.
    t.tick_until(&fast, |_| {
        t.issue(&d)["issue"]["state"] == "blocked" && t.issue(&idea)["issue"]["state"] == "blocked"
    });
    // Answered by dropping them (and anything else earlier scenes left
    // waiting on the owner), so new builds are not held for the owner.
    let blocked = t.ait_ok(&["list", "--state", "blocked", "--limit", "100"]);
    let mut done: Vec<String> = [&a, &l, &d, &idea].iter().map(|s| s.to_string()).collect();
    done.extend(
        blocked["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["id"].as_str().unwrap().to_string()),
    );
    done.sort();
    done.dedup();
    for id in &done {
        t.ait_ok(&["state", id, "dropped", "--reason", "test", "--force"]);
    }
}

#[test]
fn triage_and_waiting_on_another_issue() {
    let t = T::tenant("resume");
    // A minute lasts 300 ms here, so "no output for 2 minutes" is 0.6 s.
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    // boot_budget is above the fresh session's start-up (175) and below
    // the resume's first request, which replays the history (90,175).
    // Items this scene leaves waiting on the owner must not hold its later
    // builds: the needs-you hold has its own scenario.
    t.with_engine("stall_minutes = 2\nboot_budget = 1000\nneeds_you_max = 100\n");
    planning_on(&t, false);

    // Triage (triage_jobs = on): with planning jobs off, a builder's
    // question would wait on the owner. A triage worker on another model
    // settles it from a line of the decisions file on main; aiq applies it
    // as its own answer, lists it under "Decided for you" (not counted as
    // open), and the owner can overrule it, which gives the stop back.
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(
        t.cfg(),
        cfg.replace("frame_jobs = on\n", "frame_jobs = off\n") + "triage_jobs = on\n",
    )
    .unwrap();
    t.git(&["add", "DECISIONS.md"]);
    t.git(&["commit", "-q", "-m", "owner decisions"]);
    std::fs::write(
        t.dir.join("engine.ctl"),
        "triage plan action: decided\ntriage plan why: the palette rule settles it\n\
         triage plan rule: Colours come from the palette file.\ntriage plan answer: Use the palette's red.\n",
    )
    .unwrap();
    let q = t.ready("Shade", "the shade is set");
    t.ait_ok(&["note", &q, "question: which shade?"]);
    let triage = |o: &common::Out| {
        o.json["workers"].as_array().and_then(|a| {
            a.iter()
                .find(|r| r["issue"] == q.as_str() && r["kind"] == "triage")
                .cloned()
        })
    };
    let o = t.tick_until(&fast, |o| {
        triage(o).is_some_and(|r| r["state"] == "started")
    });
    assert_eq!(triage(&o).unwrap()["model"], "opus", "{}", o.stdout);
    // Paused, so nothing builds it once triage has answered.
    t.aiq_cfg(&["pause", "--reason", "triage scene"]);
    let o = t.tick_until(&fast, |o| {
        triage(o).is_some_and(|r| r["state"] == "applied")
    });
    let notes = t.issue(&q)["notes"].to_string();
    assert!(
        notes.contains("answer: Use the palette's red. (triage job")
            && notes.contains("from the decisions file"),
        "{notes}"
    );
    assert_eq!(t.issue(&q)["issue"]["state"], "ready", "{}", o.stdout);
    let job = triage(&o).unwrap()["job"].as_i64().unwrap();
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{q}.1"))).unwrap();
    assert!(
        brief.starts_with("# Triage") && brief.contains("palette file"),
        "{brief}"
    );
    {
        let s = t.serve();
        let p = s.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let w = s.json(&format!("/api/{p}/waits"));
        let d = w["decided"].as_array().unwrap();
        assert!(
            d.iter().any(|i| i["id"] == q.as_str() && i["job"] == job),
            "{w}"
        );
        assert!(
            !w["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == q.as_str()),
            "{w}"
        );
        let (code, r) = s.act(&p, &format!(r#"{{"do":"overrule","id":"{job}"}}"#));
        assert_eq!(code, 200, "{r}");
        let w = s.json(&format!("/api/{p}/waits"));
        assert!(w["decided"].as_array().unwrap().is_empty(), "{w}");
        assert!(
            w["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == q.as_str()),
            "{w}"
        );
    }
    let issue = t.issue(&q);
    assert_eq!(issue["issue"]["state"], "blocked", "{issue}");
    assert!(
        issue["issue"]["reason"]
            .as_str()
            .unwrap()
            .contains("overruled triage job"),
        "{issue}"
    );
    // Once overruled, it stays the owner's: no triage takes it again.
    t.aiq_cfg(&["resume"]);
    let o = t.aiq_env(&["tick"], &fast);
    assert!(triage(&o).is_none(), "{}", o.stdout);
    t.ait_ok(&["state", &q, "dropped", "--reason", "test", "--force"]);
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(
        t.cfg(),
        cfg.replace("triage_jobs = on\n", "")
            .replace("frame_jobs = off\n", "frame_jobs = on\n"),
    )
    .unwrap();

    // A worker that can finish only once another issue is done says so
    // with a `wait:` note (DOC-9-15, 2026-12-03, asked the owner to answer
    // once DOC-9-10 was on main). aiq gives its claim back and ait keeps it
    // out of `next`; it never waits on the owner. Once the other issue is
    // done, its builder resumes in the same session.
    let x = t.ready("Merge first", "it is merged");
    t.ait_ok(&["claim", &x, "--as", "h1"]);
    let w = t.ready("Needs the merge", "it works with the merge");
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!("on 1 build note wait: {x} must be on main first\non 2 build question\n"),
    )
    .unwrap();
    let o = t.tick_until(&fast, |o| state(o, &w) == "waiting");
    let why = worker(&o, &w).unwrap()["reason"].as_str().unwrap();
    assert!(why.contains(&format!("waits for {x}")), "{why}");
    let issue = t.issue(&w);
    assert_eq!(issue["issue"]["state"], "ready", "{issue}");
    assert_ne!(issue["claim"]["status"], "live", "{issue}");
    // Its builds only: its question also starts a frame job.
    let session = format!("session=aiq-build-{w} ");
    let built = || {
        t.engine_calls()
            .iter()
            .filter(|c| c.contains(&session))
            .count()
    };
    t.aiq_env(&["tick"], &fast);
    assert_eq!(built(), 1, "built again while it waits");
    t.ait_ok(&[
        "done",
        &x,
        "--summary",
        "merged",
        "--gen",
        "1",
        "--as",
        "h1",
        "--force",
    ]);
    // The tick that starts the resumed build can end before its engine has
    // written its call, and the next one already collects it.
    t.tick_until(&fast, |o| state(o, &w) == "released");
    assert_eq!(built(), 2, "{:?}", t.engine_calls());
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{w}.2"))).unwrap();
    assert!(
        brief.contains(&format!("{x} is done and landed on main: yes")),
        "{brief}"
    );
    t.ait_ok(&["state", &w, "dropped", "--reason", "test", "--force"]);
}

#[test]
fn owner_stops_a_build_and_cited_test_names_are_checked() {
    let t = T::tenant("resume");
    // boot_budget is above the fresh session's start-up (175) and below
    // the resume's first request, which replays the history (90,175).
    // Items this scene leaves waiting on the owner must not hold its later
    // builds: the needs-you hold has its own scenario.
    t.with_engine("stall_minutes = 2\nboot_budget = 1000\nneeds_you_max = 100\n");
    planning_on(&t, true);

    // The owner watches a running build on the dashboard and stops it: it
    // is not resumed, and the issue waits for them with a take-over line.
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build tool Bash ls\non 1 build sleep 300\n",
    )
    .unwrap();
    let s = t.ready("Stop me", "it is stopped");
    // Delegated from the page. (On Windows a worker inherits the stdout of
    // the process that starts it, so reading `aiq delegate`'s output here
    // would wait for the whole build.)
    let srv = t.serve();
    let p = srv.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, o) = srv.act(&p, &format!(r#"{{"do":"delegate","ids":["{s}"]}}"#));
    assert_eq!(code, 200, "{o}");
    assert_eq!(o["delegated"][0]["state"], "queued", "{o}");
    // The Bridge lists it first among the queued lanes.
    let lanes = srv.json(&format!("/api/{p}/bridge_ait"));
    assert_eq!(lanes["queued"][0]["issue"], s.as_str(), "{lanes}");
    assert_eq!(lanes["queued"][0]["kind"], "delegated", "{lanes}");
    // The tick that starts it runs with no pipes: on Windows the worker
    // inherits its handles, so reading the tick's output would wait for
    // the whole build.
    let c = t.cfg().to_string_lossy().to_string();
    let status = t
        .aiq_cmd(&t.repo, &["tick", "--config", &c], &[])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success() || status.code() == Some(6), "{status:?}");
    let job = srv.json(&format!("/api/{p}/work"))["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["issue"] == s.as_str() && j["kind"] == "build")
        .unwrap_or_else(|| panic!("no build job for {s}"))["job"]
        .as_i64()
        .unwrap();
    // Builders lists it with a Stop button, and so does its job card.
    let builders = srv.json(&format!("/api/{p}/page/builders"));
    let running = builders["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == "Running now")
        .unwrap_or_else(|| panic!("{builders}"));
    let row = running["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r[0]["job"] == job)
        .unwrap_or_else(|| panic!("{running}"));
    assert_eq!(row[4]["do"], "stop", "{running}");
    // The old Time page's address shows Builders, which holds the time
    // split too (the two pages showed the same charts).
    let time = srv.json(&format!("/api/{p}/page/time"));
    assert_eq!(time["title"], "Builders", "{time}");
    // Its phases say how much of each a job of the item ran: one week's
    // 545 hours of "rework" held 55 hours of jobs (2026-12-15).
    let split = builders["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| {
            t["title"]
                .as_str()
                .unwrap_or("")
                .starts_with("Where the time went")
        })
        .unwrap_or_else(|| panic!("{builders}"));
    assert!(
        split["title"].as_str().unwrap().contains("item-hours"),
        "{split}"
    );
    assert_eq!(
        split["columns"],
        serde_json::json!([
            "Phase",
            "Total",
            "A job of the item ran",
            "Other elapsed",
            "Share"
        ]),
        "{split}"
    );
    // A build stopped before its first step has none to show later.
    let card = format!("/api/{p}/job/{job}");
    crate::common::agent::wait_for(|| srv.json(&card)["steps"].to_string().contains("Bash ls"));
    let view = srv.json(&card);
    assert_eq!(view["stoppable"], true, "{view}");
    // Only a running build can be stopped.
    let (code, _) = srv.act(&p, r#"{"do":"stop","id":"999999"}"#);
    assert_ne!(code, 200);
    let (code, r) = srv.act(&p, &format!(r#"{{"do":"stop","id":"{job}"}}"#));
    assert_eq!(code, 200, "{r}");
    let o = t.tick_until(&[], |o| state(o, &s) == "blocked");
    let why = worker(&o, &s).unwrap()["reason"].as_str().unwrap();
    assert!(why.contains("stopped by the owner"), "{why}");
    let issue = t.issue(&s);
    assert_eq!(issue["issue"]["state"], "blocked", "{issue}");
    // Its claim outlived the worker; the owner's answer still goes through.
    assert_eq!(issue["claim"]["status"], "live", "{issue}");
    let (code, r) = srv.act(
        &p,
        &format!(r#"{{"do":"answer","id":"{s}","text":"go on"}}"#),
    );
    assert_eq!(code, 200, "{r}");
    assert_eq!(t.issue(&s)["issue"]["state"], "ready");
    let view = srv.json(&format!("/api/{p}/job/{job}"));
    assert_eq!(view["stoppable"], false, "{view}");
    assert!(view["dir"].is_string(), "{view}");
    assert!(view["steps"].to_string().contains("Bash ls"), "{view}");

    // A `test:` key with spaces is criterion text, not a test (OPS-100-76:
    // aiq read it as `test:a`). It goes straight back to the builder at
    // submit: no review, no gate.
    let t = T::tenant("spaced");
    t.with_engine("workers = 1\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write s.txt s\non 1 build commit\n\
         on 1 build check test:a green gate copies its files\n\
         on 2 build check test:Spaced.Works\nverify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Spaced", "it copies");
    let o = t.tick_until(&[], |o| state(o, &a) == "resumed");
    let why = worker(&o, &a).unwrap()["reason"].as_str().unwrap();
    assert!(
        why.contains("a test key has no spaces")
            && why.contains("criterion 1: `test:a green gate copies its files`"),
        "{why}"
    );
    assert!(t.gate_calls().is_empty());
    assert!(
        t.ait_ok(&["list", "--parent", &a, "--type", "review", "--all"])["issues"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");

    // With `test_keys` set, a cited test must be a name it prints, exactly
    // (a project's builders cited names cut off, 2026-12-13): refused at submit with the names like it, before any
    // review or gate, and never guessed. The listing runs in the build's
    // folder, so a test only the branch has is listed.
    let set_keys = |list: &str| {
        let cfg = std::fs::read_to_string(t.cfg()).unwrap();
        let mut cfg: String = cfg
            .lines()
            .filter(|l| !l.starts_with("test_keys"))
            .map(|l| format!("{l}\n"))
            .collect();
        cfg.push_str(&format!(
            "test_keys = \"{}\" --list {list}\n",
            common::testgate().display()
        ));
        std::fs::write(t.cfg(), cfg).unwrap();
    };
    set_keys("keys.txt");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write keys.txt Listed.Works\non 1 build commit\n\
         on 1 build check test:Listed-Works\n\
         on 2 build check commit:HEAD\n",
    )
    .unwrap();
    let gates = t.gate_calls().len();
    let l = t.ready("Listed", "it works");
    let o = t.tick_until(&[], |o| state(o, &l) == "resumed");
    let why = worker(&o, &l).unwrap()["reason"].as_str().unwrap();
    assert!(
        why.contains("criterion 1: test:Listed-Works is not a name `test_keys` printed")
            && why.contains("names like it: Listed.Works"),
        "{why}"
    );
    // The builder may not trade the test for a commit: refused again (a
    // second refusal in the session blocks it, as any would).
    let o = t.tick_until(&[], |o| {
        worker(o, &l).is_some_and(|w| {
            w["reason"]
                .as_str()
                .unwrap_or("")
                .contains("cited a test that did not hold and now cite none")
        })
    });
    assert_eq!(state(&o, &l), "blocked");
    assert_eq!(t.gate_calls().len(), gates);
    // A listing that fails is not the builder's fault: the work goes on
    // and the gate decides.
    set_keys("missing.txt");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write m.txt m\nbuild commit\nbuild check test:Unlisted.Works\nverify verdict pass\n",
    )
    .unwrap();
    let m = t.ready("Unlisted", "it works");
    t.tick_until(&[], |_| t.issue(&m)["issue"]["state"] == "done");
}

#[test]
fn the_run_gates_beside_scheduling_and_a_full_review_lane_holds_builds() {
    // One worker, so a gate that held a worker slot would hold the build.
    // With gate admission on, builds yield to a gate on this PC on
    // purpose (builds_wait_while_a_gate_waits_for_memory_on_this_pc), so
    // it is off here: this scene proves the gate does not stop the tick.
    let t = T::tenant("spaced");
    t.with_engine("workers = 1\ngate_memory_start = 0\n");

    // The gate runs beside scheduling in `aiq run`: a ready issue starts
    // building while a slow gate is still running (seen
    // 2026-12-03: builders waited out every 45-minute gate).
    // The gate holds until the test lets it go, after it saw the build.
    let release = t.dir.join("gate.release");
    std::fs::write(t.ctl(), format!("waitfile {}\n", release.display())).unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write b.txt b\nbuild commit\nbuild check test:B.Works\nverify verdict pass\n",
    )
    .unwrap();
    let gates = t.gate_calls().len();
    let (g, _) = t.reviewed("Slow gate", &[("g.txt", "g\n")], &["test:G.Works"]);
    let b = t.ready("Beside", "it builds");
    let c = t.cfg().to_string_lossy().to_string();
    let run = common::agent::Running::spawn(
        t.aiq_cmd(&t.repo, &["run", "--interval", "1", "--config", &c], &[])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    );
    // Either may start first; the build starts while the gate still runs
    // (it cannot end before the test releases it).
    common::agent::wait_for(|| {
        t.gate_calls().len() > gates
            && t.engine_calls()
                .iter()
                .any(|l| l.starts_with(&format!("issue={b} ")))
    });
    assert_eq!(t.issue(&g)["issue"]["state"], "in_review");
    std::fs::write(&release, "go").unwrap();
    common::agent::wait_for(|| t.issue(&g)["issue"]["state"] == "done");
    drop(run);

    // aiq's own engine errors (2026-12-04: 18 of 29 failed
    // builds died in 0 ms on "No conversation found", tripped the breaker
    // and blocked WEB-105-20, 21 and 25). The scripted engine, like the
    // real one, fails at once on a session it never started. One failed
    // job opens this project's breaker, so any that counts would show.
    let t = T::tenant("lost");
    t.with_engine("workers = 1\nneeds_you_max = 100\nbreaker_failures = 1\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write k.txt k\non 1 build commit\non 1 build check test:K.Works\n\
         verify verdict pass\n",
    )
    .unwrap();
    // WEB-105-21's job 420: a ready issue still claimed by its builder's
    // session with no earlier job to resume. It starts a new session, not
    // a resume of a session id nobody made.
    let k = t.ready("Claimed", "it builds");
    t.ait_as(&format!("aiq-build-{k}"), &["claim", &k]);
    t.tick_until(&[], |o| state(o, &k) == "submitted");
    let first = t.engine_calls()[0].clone();
    assert!(first.contains("--session-id "), "{first}");
    assert!(!first.contains("--resume"), "{first}");
    t.tick_until(&[], |_| t.issue(&k)["issue"]["state"] == "done");

    // A full review lane is back-pressure (2026-12-04: ait's review lane at
    // 8/8, 105 retries a minute apart): a finished build is held quietly
    // and nothing new starts until review has room; then it is submitted
    // with one `submitted <sha>` note.
    let ait_cfg = t.dir.join("ait.cfg");
    std::fs::write(&ait_cfg, "wip.in_review = 1\n").unwrap();
    let lane = ait_cfg.to_string_lossy().to_string();
    let lane = [("AIT_CONFIG", lane.as_str())];
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write n.txt n\non 1 build commit\non 1 build check test:N.Works\n\
         on 1 build sleep 2\nverify verdict pass\n",
    )
    .unwrap();
    let n = t.ready("Held", "it waits for review");
    let o = t.aiq_env(&["tick"], &lane);
    assert_eq!(state(&o, &n), "started", "{}", o.stdout);
    // Another issue takes the one place in review, its review not done.
    let x = t.ait_ok(&["add", "APP", "In review", "--criteria", "criterion 1"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let wt = t.dir.join(format!("wt-task-{x}"));
    let w = wt.to_string_lossy().to_string();
    t.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        &format!("task/{x}"),
        &w,
        "main",
    ]);
    std::fs::write(wt.join("x.txt"), "x\n").unwrap();
    t.git_in(&wt, &["add", "-A"]);
    t.git_in(&wt, &["commit", "-q", "-m", "build x"]);
    let sha = t.git_in(&wt, &["rev-parse", "HEAD"]);
    t.submit(&x, &sha, &["test:X.Works"]);
    let rev =
        t.ait_ok(&["add", "APP", "Review x", "--type", "review", "--parent", &x])["issue"]["id"]
            .as_str()
            .unwrap()
            .to_string();
    t.ait_ok(&["claim", &rev, "--as", "r1"]);
    let o = t.tick_until(&lane, |o| state(o, &n) == "held");
    let why = worker(&o, &n).unwrap()["reason"].as_str().unwrap();
    assert!(why.contains("review lane is full (1/1 in review)"), "{why}");
    let m = t.ready("Not yet", "it waits too");
    let o = t.aiq_env(&["tick"], &lane);
    assert_eq!(state(&o, &n), "held", "{}", o.stdout);
    let idle =
        o.json["workers"].as_array().unwrap().iter().any(|r| {
            r["state"] == "idle" && r["reason"].to_string().contains("review lane is full")
        });
    assert!(idle, "{}", o.stdout);
    // Ready work that does not start is an alarm that says why (2026-12-05:
    // four idle slots and ready work for four hours, and nothing said so).
    // A minute lasts 1 ms here, so idle_alarm_minutes = 30 is 30 ms.
    let mut env = lane.to_vec();
    env.push(("AIQ_TEST_MINUTE_MS", "1"));
    let st = t.aiq_env(&["status"], &env);
    let alarm =
        st.json["needs_you"].as_array().unwrap().iter().any(|a| {
            a["kind"] == "idle" && a["reason"].to_string().contains("review lane is full")
        });
    assert!(alarm, "{}", st.stdout);
    assert!(
        !t.engine_calls()
            .iter()
            .any(|c| c.starts_with(&format!("issue={m} "))),
        "{:?}",
        t.engine_calls()
    );
    let notes = t.issue(&n)["notes"].to_string();
    assert!(!notes.contains("submitted "), "{notes}");
    let builds = |id: &str| {
        t.engine_calls()
            .iter()
            .filter(|c| c.starts_with(&format!("issue={id} ")) && !c.contains("Review"))
            .count()
    };
    assert_eq!(builds(&n), 1, "held, not built again");
    t.ait_ok(&["state", &x, "dropped", "--reason", "test", "--force"]);
    t.ait_ok(&["state", &rev, "dropped", "--reason", "test", "--force"]);
    t.tick_until(&lane, |o| state(o, &n) == "submitted");
    // N now holds the place in review, so M still waits; it is not needed.
    assert_eq!(t.issue(&m)["issue"]["state"], "ready");
    t.ait_ok(&["state", &m, "dropped", "--reason", "test", "--force"]);
    let notes: Vec<String> = t.issue(&n)["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["body"].as_str().map(str::to_string))
        .filter(|b| b.starts_with("submitted "))
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    {
        let srv = t.serve();
        let p = srv.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let b = srv.json(&format!("/api/{p}/bridge"));
        let held = b["log"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["issue"] == n.as_str() && e["to"] == "held")
            .count();
        assert_eq!(held, 1, "one event for the hold: {}", b["log"]);
    }
    // A lane full only of work no gate can move is not gate pressure
    // (2026-12-05: 8/8 in review, all queued for publish or held for the
    // owner, and four slots idle for four hours): with N held at a
    // protected path, the next ready issue starts, and the tick says why.
    let plain = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(t.cfg(), format!("{plain}protected_paths = n.txt\n")).unwrap();
    t.tick_until(&lane, |o| {
        o.json["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["issue"] == n.as_str() && r["state"] == "held")
    });
    let m2 = t.ready("Next while held", "it starts");
    let o = t.tick_until(&lane, |o| state(o, &m2) == "started");
    let note = o.json["workers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["state"] == "note" && r["reason"].to_string().contains("no gate can move"));
    assert!(note, "{}", o.stdout);
    t.ait_ok(&["state", &m2, "dropped", "--reason", "test", "--force"]);
    std::fs::write(t.cfg(), plain).unwrap();
    t.tick_until(&lane, |_| t.issue(&n)["issue"]["state"] == "done");
}

#[test]
fn a_review_that_sends_work_back_reaches_the_builder() {
    // As the story this scene came from left it: one worker, and one failed
    // job opens the breaker, so any failure that counts would show.
    let t = T::tenant("lost");
    // Its code is a .txt file, which the comment-only round would read as
    // docs: the round is off so the rounds cap below is what is shown.
    t.with_engine(
        "workers = 1\nneeds_you_max = 100\nbreaker_failures = 1\nreview_comment_round = off\n",
    );

    // The builder's session is gone when the review sends the work back:
    // the resume dies in 0 ms. aiq goes on at once in a fresh session on
    // the same branch, with the review's findings and the issue's notes;
    // the issue is not charged or blocked, and the breaker does not count
    // it. The dashboard shows it as an aiq error.
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write l.txt l\non 1 build commit\non 1 build check test:L.Works\n\
         verify verdict new tests l.txt:1 nothing runs it\n\
         on 3 build write l.txt fixed\non 3 build commit\n",
    )
    .unwrap();
    let l = t.ready("Lost", "it is rebuilt");
    t.tick_until(&[], |o| state(o, &l) == "submitted");
    std::fs::remove_file(t.dir.join("engine.ctl.sessions")).unwrap();
    let o = t.tick_until(&[], |o| {
        worker(o, &l).is_some_and(|r| {
            r["reason"]
                .as_str()
                .is_some_and(|w| w.starts_with("aiq could not resume"))
        })
    });
    assert_eq!(state(&o, &l), "resumed", "{}", o.stdout);
    // The tick only starts the fresh session's worker: wait for its engine.
    common::agent::wait_for(|| {
        t.engine_calls()
            .iter()
            .filter(|c| c.starts_with(&format!("issue={l} attempt=")))
            .count()
            >= 3
    });
    let calls: Vec<String> = t
        .engine_calls()
        .into_iter()
        .filter(|c| c.starts_with(&format!("issue={l} attempt=")))
        .collect();
    assert!(
        calls[1].starts_with(&format!("issue={l} attempt=2 ")),
        "{calls:?}"
    );
    assert!(calls[1].contains("--resume "), "{calls:?}");
    assert!(
        calls[2].starts_with(&format!("issue={l} attempt=3 ")),
        "{calls:?}"
    );
    assert!(!calls[2].contains("--resume"), "{calls:?}");
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{l}.3"))).unwrap();
    assert!(brief.contains("This is a new session"), "{brief}");
    assert!(
        brief.contains("tests | l.txt:1 | nothing runs it"),
        "{brief}"
    );
    assert!(brief.contains("## The issue's notes"), "{brief}");
    assert_ne!(t.issue(&l)["issue"]["state"], "blocked");
    {
        let srv = t.serve();
        let p = srv.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let b = srv.json(&format!("/api/{p}/bridge"));
        let tile = |label: &str| {
            b["tiles"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["label"] == label)
                .unwrap_or_else(|| panic!("no {label} tile: {b}"))
                .clone()
        };
        assert_eq!(tile("Breaker")["value"], "Closed", "{b}");
        assert_eq!(tile("aiq errors")["value"], "1 in 24 h", "{b}");
        assert!(b["log"].to_string().contains("aiq-error"), "{b}");
    }
    t.tick_until(&[], |o| state(o, &l) == "submitted");
    assert_ne!(t.issue(&l)["issue"]["state"], "blocked");
    // Its second review clears the first round's finding and raises a new
    // one: a second failed review waits for the owner instead of another
    // build (one issue was refused four times that way, 2026-12-13).
    t.tick_until(&[], |_| t.issue(&l)["issue"]["state"] == "blocked");
    let reason = t.issue(&l)["issue"]["reason"].as_str().unwrap().to_string();
    assert!(
        reason.starts_with("finish refused [review]: ") && reason.ends_with("wake: owner"),
        "{reason}"
    );
    assert!(!reason.contains("earlier findings still hold"), "{reason}");

    // A diff larger than the brief holds (a review passed a change after
    // reading 800 of its 2,497 diff lines, 2026-12-03): whole files are
    // shown while they fit, the rest are listed with the git command that
    // shows each, and a verdict from a session that never read one of them
    // is refused and the review runs again. A file the project skips
    // (`review_skip`) is neither shown nor required.
    let t = T::tenant("unread");
    t.with_engine("workers = 1\nreview_diff_lines = 10\nreview_skip = *.lock\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write a.txt alpha-inline\nbuild write b.txt beta-unshown\n\
         build write deps.lock gamma-skipped\nbuild commit\nbuild check test:Read.Works\n\
         verify tool Bash git status\non 2 verify tool Bash git diff --stat --patch HEAD~1 -- b.txt\n\
         verify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Large", "it is large");
    let o = t.tick_until(&[], |o| {
        o.json["workers"].as_array().is_some_and(|w| {
            w.iter()
                .any(|r| r["kind"] == "verify" && r["state"] == "resumed")
        })
    });
    let row = o.json["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "verify" && r["state"] == "resumed")
        .unwrap()
        .clone();
    let why = row["reason"].as_str().unwrap();
    assert!(
        why.contains("it never read 1 of") && why.contains("b.txt"),
        "{why}"
    );
    let rev = row["issue"].as_str().unwrap().to_string();
    let blind = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.1"))).unwrap();
    assert!(blind.contains("+alpha-inline"), "{blind}");
    assert!(!blind.contains("+beta-unshown"), "{blind}");
    assert!(!blind.contains("+gamma-skipped"), "{blind}");
    assert!(blind.contains("## Files not shown above"), "{blind}");
    assert!(blind.contains(" -- 'b.txt'`"), "{blind}");
    assert!(!blind.contains("- `a.txt`"), "{blind}");
    assert!(blind.contains("## Files left out\n"), "{blind}");
    assert!(blind.contains("- `deps.lock`\n"), "{blind}");
    assert!(blind.contains("Every changed file must be read"), "{blind}");
    assert!(!blind.contains("Judge from the diff above"), "{blind}");
    // The review runs again, uncharged, with b.txt's diff in its brief
    // (four passing reviews were thrown away for reading by folder,
    // 2026-12-04): it reads it and the change lands.
    assert!(
        why.contains("reviewed again with their diff in the brief"),
        "{why}"
    );
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    assert_eq!(t.issue(&rev)["issue"]["state"], "done");
    let again = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.2"))).unwrap();
    assert!(again.contains("+beta-unshown"), "{again}");
    assert!(!again.contains("## Files not shown above"), "{again}");

    // A fail that names a file and line it read goes back to the builder
    // even though the reviewer left a file unread: five fails naming one
    // real defect were refused that way, and it reached the builder four
    // hours late (2026-12-04).
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write c.txt gamma-inline
build write d.txt delta-unshown
build commit
         build check test:Read.Works
verify verdict fail tests c.txt:1 nothing runs it
",
    )
    .unwrap();
    let c = t.ready("Large again", "it is large again");
    t.tick_until(&[], |_| {
        t.issue(&c)["issue"]["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("finish refused [review]: "))
    });
    let reason = t.issue(&c)["issue"]["reason"].as_str().unwrap().to_string();
    assert!(reason.contains("c.txt:1 | nothing runs it"), "{reason}");
    assert!(!reason.contains("wake: owner"), "{reason}");
}

#[test]
fn a_review_that_ends_the_same_way_again_waits_for_the_owner_at_once() {
    // One change's review ran eight times on a strong model, in two rounds
    // of four after the owner released the first block, each ending the
    // same way (2026-12-15). A review that ends as the one before it did
    // waits for the owner, and after a release one more such end is enough.
    let t = T::tenant("repeat");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write r.txt r\nbuild commit\nbuild check test:R.Works\nverify exit 1\n",
    )
    .unwrap();
    let a = t.ready("Repeat", "it repeats");
    let o = t.tick_until(&[], |o| {
        o.json["workers"]
            .as_array()
            .is_some_and(|w| w.iter().any(|r| r["kind"] == "verify"))
    });
    let rev = o.json["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "verify")
        .unwrap()["issue"]
        .as_str()
        .unwrap()
        .to_string();
    t.tick_until(&[], |_| t.issue(&rev)["issue"]["state"] == "blocked");
    let reason = t.issue(&rev)["issue"]["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        reason.starts_with("review ended the same way twice: it wrote no verdict")
            && reason.ends_with("wake: owner"),
        "{reason}"
    );
    let reviews = || {
        t.engine_calls()
            .iter()
            .filter(|c| c.starts_with(&format!("issue={rev} attempt=")))
            .count()
    };
    assert_eq!(reviews(), 2);
    // The owner releases it unchanged: it ends the same way once more and
    // is back with the owner, not run four times again.
    t.ait_ok(&["release", &rev, "--force"]);
    t.ait_ok(&["state", &rev, "ready", "--reason", "owner retry", "--force"]);
    t.tick_until(&[], |_| {
        t.issue(&rev)["issue"]["state"] == "blocked" && reviews() >= 3
    });
    for _ in 0..3 {
        t.aiq(&["tick"]);
    }
    assert_eq!(reviews(), 3, "{:?}", t.engine_calls());
    assert_eq!(t.issue(&rev)["issue"]["state"], "blocked");
    assert_eq!(t.issue(&a)["issue"]["state"], "in_review");
}

#[test]
fn a_review_whose_ends_alternate_still_meets_its_earlier_end() {
    // The 2026-12-15 review alternated between ends (files unread, no
    // verdict) so no two in a row matched. Here: no verdict, then an odd
    // verdict (stopped twice: the owner's); released unchanged, it ends
    // with no verdict again, which meets the first one: back at once.
    let t = T::tenant("alternate");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write r.txt r\nbuild commit\nbuild check test:R.Works\n\
         on 1 verify exit 1\non 2 verify verdict odd\n",
    )
    .unwrap();
    t.ready("Alternate", "its ends alternate");
    let o = t.tick_until(&[], |o| {
        o.json["workers"]
            .as_array()
            .is_some_and(|w| w.iter().any(|r| r["kind"] == "verify"))
    });
    let rev = o.json["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "verify")
        .unwrap()["issue"]
        .as_str()
        .unwrap()
        .to_string();
    let reviews = || {
        t.engine_calls()
            .iter()
            .filter(|c| c.starts_with(&format!("issue={rev} attempt=")))
            .count()
    };
    t.tick_until(&[], |_| t.issue(&rev)["issue"]["state"] == "blocked");
    assert_eq!(reviews(), 2);
    t.ait_ok(&["release", &rev, "--force"]);
    t.ait_ok(&["state", &rev, "ready", "--reason", "owner retry", "--force"]);
    t.tick_until(&[], |_| {
        t.issue(&rev)["issue"]["state"] == "blocked" && reviews() >= 3
    });
    for _ in 0..3 {
        t.aiq(&["tick"]);
    }
    assert_eq!(reviews(), 3, "{:?}", t.engine_calls());
    let reason = t.issue(&rev)["issue"]["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        reason.starts_with("review ended the same way twice"),
        "{reason}"
    );
}

#[test]
fn a_project_with_no_workers_is_swept_every_half_hour_not_every_tick() {
    // A project with no workers was swept on every tick: all of aiq's ait
    // timeouts at memory peaks were its sweeps, and they held the other
    // project's dispatch (2026-12-14). With `workers = 0` its claims are
    // swept on the first tick, then not again for 30 minutes.
    let t = T::tenant("quiet");
    t.with_engine("workers = 0\nneeds_you_max = 100\n");
    let orphan = |title: &str| {
        let k = t.ready(title, "it waits");
        let ks = format!("aiq-build-{k}");
        t.ait_as(&ks, &["claim", &k]);
        t.ait_as(
            &ks,
            &["state", &k, "blocked", "--reason", "gone wake: owner"],
        );
        k
    };
    let first = orphan("First");
    t.aiq_cfg(&["tick"]);
    assert!(t.issue(&first)["claim"]["session"].is_null());
    let second = orphan("Second");
    t.aiq_cfg(&["tick"]);
    assert_eq!(
        t.issue(&second)["claim"]["session"],
        format!("aiq-build-{second}"),
        "swept again within 30 minutes"
    );
    // 30 minutes later it is swept again.
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "UPDATE kv SET value = CAST(value AS INTEGER) - 1860000 WHERE key = 'swept_at'",
        [],
    )
    .unwrap();
    t.aiq_cfg(&["tick"]);
    assert!(t.issue(&second)["claim"]["session"].is_null());
}

/// Runs one tick that may start an engine which keeps running. The tick's
/// output is not read: on Windows the engine keeps the pipes it inherited
/// open until it ends.
pub fn tick_unread(t: &T) {
    let c = t.cfg().to_string_lossy().to_string();
    let status = t
        .aiq_cmd(&t.repo, &["tick", "--config", &c], &[])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "{status}");
}

/// Runs one tick that starts a build which keeps running (its engine
/// waits for a file).
pub fn tick_starting_a_build(t: &T) {
    tick_unread(t);
    // The engine starts on its own: it writes its call a moment later.
    let start = std::time::Instant::now();
    while t.engine_calls().is_empty() {
        assert!(start.elapsed().as_secs() < 20, "the build never started");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(t.engine_calls().len(), 1, "one build started");
}

/// Seeds this PC's last two machine samples at `mem` percent.
fn seed_memory(t: &T, mem: f64) {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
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
}

/// The reasons of the `gate` `memory-start` events, oldest first.
fn memory_starts(t: &T) -> Vec<String> {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.prepare(
        "SELECT json_extract(data, '$.reason') FROM events
         WHERE kind = 'gate' AND to_state = 'memory-start' ORDER BY seq",
    )
    .unwrap()
    .query_map([], |r| r.get(0))
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

#[test]
fn builds_wait_while_a_gate_waits_for_memory_on_this_pc() {
    // A gate started at 66% memory with two builds beside it and reached
    // 95%; its tests crashed (2026-12-15). While a gate on this PC waits
    // for headroom (or runs), no new build starts. A gate waits only while
    // aiq's own jobs run here (2026-12-16), so one build runs throughout.
    // The samples are seeded: 80% is under the build hold (85) and over
    // the gate's start (75).
    let t = T::tenant("yield");
    t.with_engine("workers = 2\nneeds_you_max = 100\n");
    let done = t.dir.join("build-a-ends");
    let a = t.ready("Busy", "it is built");
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!("on 1 for {a} build waitfile {}\n", done.display()),
    )
    .unwrap();
    tick_starting_a_build(&t);
    seed_memory(&t, 80.0);
    let (g, _) = t.reviewed("Gate me", &[("g.txt", "g\n")], &["test:G.Works"]);
    let b = t.ready("Build me", "it is built");
    let o = t.aiq_cfg(&["tick"]);
    let gated = o.json["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["issue"] == g.as_str())
        .unwrap_or_else(|| panic!("{}", o.stdout));
    assert_eq!(gated["state"], "waiting", "{}", o.stdout);
    assert_eq!(
        gated["reason"],
        "memory in use is 80% (gate_memory_start = 75); the gate waits for headroom \
         while 1 of aiq's jobs run on this PC (it starts once they end, or after 30 minutes)"
    );
    assert!(t.gate_calls().is_empty(), "no gate ran");
    assert_eq!(t.issue(&g)["issue"]["state"], "in_review");
    let idle = o.json["workers"].as_array().unwrap().iter().any(|r| {
        r["reason"]
            .as_str()
            .is_some_and(|w| w.contains("a gate on this PC waits for memory headroom"))
    });
    assert!(idle, "{}", o.stdout);
    assert!(worker(&o, &b).is_none(), "{}", o.stdout);
    // Headroom again while the build still runs: the gate runs and lands,
    // then the build starts.
    seed_memory(&t, 50.0);
    t.tick_until(&[], |o| worker(o, &b).is_some());
    assert_eq!(t.issue(&g)["issue"]["state"], "done");
    assert!(memory_starts(&t).is_empty(), "it started with room");
    std::fs::write(&done, "").unwrap();
}

#[test]
fn a_waiting_gate_starts_once_aiqs_own_jobs_end() {
    // A gate short of memory waits while aiq's own build runs, since that
    // build can free it; once nothing of aiq's runs, waiting cannot help
    // and the gate starts at once, memory or not (2026-12-16).
    let t = T::tenant("ends");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    let done = t.dir.join("build-a-ends");
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!("on 1 build waitfile {}\n", done.display()),
    )
    .unwrap();
    t.ready("Busy", "it is built");
    tick_starting_a_build(&t);
    seed_memory(&t, 80.0);
    let (g, _) = t.reviewed("Gate me", &[("g.txt", "g\n")], &["test:G.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert!(
        o.json["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["issue"] == g.as_str() && r["state"] == "waiting"),
        "{}",
        o.stdout
    );
    assert!(t.gate_calls().is_empty(), "no gate ran");
    std::fs::write(&done, "").unwrap();
    t.tick_until(&[], |_| t.issue(&g)["issue"]["state"] == "done");
    let starts = memory_starts(&t);
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(
        starts[0],
        "the gate started at memory in use is 80%: nothing else of aiq's runs on this PC, \
         so waiting would not free memory"
    );
}

#[test]
fn a_brief_too_big_for_the_engine_is_never_sent_and_parks_its_issue_uncharged() {
    // A review brief of 2.8 MB went to an engine with a 1M-token context:
    // it refused it at once and the issue waited with "the engine exited
    // with code 1" (2026-12-15). Now no engine starts with a brief over the
    // context less the margin, whatever the job; its issue is parked as an
    // aiq fault with the cause, not charged, and not tried again by itself.
    let t = T::tenant("unfit");
    t.with_engine("workers = 1\ncontext_tokens = 1000\ncontext_margin_tokens = 900\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write a.txt alpha\nbuild commit\nbuild check test:Read.Works\n",
    )
    .unwrap();
    let a = t.ready("Too big", "its brief is over two hundred bytes long");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "blocked");
    let reason = t.issue(&a)["issue"]["reason"].as_str().unwrap().to_string();
    assert!(reason.starts_with("aiq fault: its build job "), "{reason}");
    assert!(reason.contains("not started: its brief ("), "{reason}");
    assert!(
        reason.contains("does not fit the engine's context (100 tokens"),
        "{reason}"
    );
    assert!(reason.contains("not charged to the work"), "{reason}");
    // A tick later it is still parked, and no engine ever ran.
    t.aiq(&["tick"]);
    assert_eq!(t.issue(&a)["issue"]["state"], "blocked");
    let ran = std::fs::read_dir(&t.dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("engine.ctl.brief.")
        });
    assert!(!ran, "an engine was started");
}

#[test]
fn a_deleted_file_needs_no_reading_and_its_review_passes() {
    // A deleted file is never one to read: two passing reviews were
    // refused for 43 deleted files looked at as a folder, and the diff
    // then put into the brief overflowed the reviewer's context
    // (2026-12-15). Past the brief's lines, b.txt's deletion is listed by
    // name, the reviewer reads nothing, and its pass stands.
    let t = T::tenant("deleted");
    t.with_engine("workers = 1\nreview_diff_lines = 7\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write b.txt beta-old\nbuild commit\nbuild check test:Read.Works\n\
         verify verdict pass\n",
    )
    .unwrap();
    let b = t.ready("Add b", "b is there");
    t.tick_until(&[], |_| t.issue(&b)["issue"]["state"] == "done");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write a2.txt alpha-two\nbuild remove b.txt\nbuild commit\n\
         build check test:Read.Works\nverify tool Bash git status\nverify verdict pass\n",
    )
    .unwrap();
    let d = t.ready("Delete", "b is gone");
    t.tick_until(&[], |_| t.issue(&d)["issue"]["state"] == "done");
    let briefs: Vec<String> = std::fs::read_dir(&t.dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("engine.ctl.brief."))
        .filter(|n| {
            std::fs::read_to_string(t.dir.join(n))
                .unwrap()
                .contains("## Files deleted")
        })
        .collect();
    assert_eq!(briefs.len(), 1, "one review, never run again: {briefs:?}");
    let gone = std::fs::read_to_string(t.dir.join(&briefs[0])).unwrap();
    assert!(gone.contains("+alpha-two"), "{gone}");
    assert!(gone.contains("- `b.txt`\n"), "{gone}");
    assert!(!gone.contains("-beta-old"), "{gone}");
    assert!(!gone.contains("## Files not shown above"), "{gone}");
}

#[test]
fn a_review_that_requests_changes_goes_back_to_the_builders_session() {
    let t = T::tenant("rework");
    // Reviews run a copy of the engine named claude, so aiq treats them as
    // claude workers: they load only the reviewer's skill, found in the
    // Claude folder (CLAUDE_CONFIG_DIR) among the account's synced plugins,
    // by the name its plugin.json gives, not its folder's.
    let bin = t.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(common::testengine(), &claude).unwrap();
    let synced = t.dir.join("claude/plugins/synced/b1");
    let plugin = synced.join("engineering~g2");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        "{\"name\":\"engineering\",\"version\":\"1.2.0\"}",
    )
    .unwrap();
    for s in ["code-review", "debug", "standup"] {
        let d = plugin.join("skills").join(s);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            format!("---\nname: {s}\ndescription: {s}\n---\n"),
        )
        .unwrap();
    }
    t.with_engine(&format!(
        "workers = 1\nverify.claude = \"{}\" \"{}\" --model {{model}}\n",
        claude.display(),
        t.dir.join("engine.ctl").display()
    ));
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write built.txt yes\nbuild commit\nbuild check test:Built.Works\n\
         verify verdict fail tests built.txt:1 nothing runs it\nrefute uphold 1\n",
    )
    .unwrap();
    let a = t.ready("Build A", "A is built");
    // High risk: a second blind pass tries to refute each finding first.
    t.ait_ok(&["edit", &a, "--labels", "risk-high"]);
    t.tick_until(&[], |o| state(o, &a) == "submitted");

    // The blind reviewer fails it: the review is dropped and the issue goes
    // back to ready as a refusal of cause review, counted like a red gate.
    let o = t.tick_until(&[], |o| {
        o.json["workers"]
            .as_array()
            .is_some_and(|w| w.iter().any(|r| r["state"] == "changes requested"))
    });
    let row = o.json["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["state"] == "changes requested")
        .unwrap()
        .clone();
    assert_eq!(row["to"], "ready", "{}", o.stdout);
    let rev = row["issue"].as_str().unwrap().to_string();
    assert_eq!(t.issue(&rev)["issue"]["state"], "dropped");
    // Dropping its review, aiq gave up the reviewer's claim too, so a push
    // is not refused for a claim on a closed issue.
    assert!(
        t.issue(&rev)["claim"]["session"].is_null(),
        "{}",
        t.issue(&rev)
    );
    let reason = t.issue(&a)["issue"]["reason"].as_str().unwrap().to_string();
    assert!(reason.starts_with("finish refused [review]: "), "{reason}");
    assert!(reason.contains("nothing runs it"), "{reason}");

    // The rework resumes the builder's own engine session, findings in the brief.
    let o = if state(&o, &a) == "rework" {
        o
    } else {
        t.tick_until(&[], |o| state(o, &a) == "rework")
    };
    let why = worker(&o, &a).unwrap()["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(why.contains("finish refused [review]"), "{why}");
    // The tick only starts the rework's worker: wait for its engine to run.
    common::agent::wait_for(|| t.engine_calls().len() >= 4);
    let calls = t.engine_calls();
    let first = calls[0].split("--session-id ").nth(1).unwrap().to_string();
    assert!(
        calls[3].starts_with(&format!("issue={a} attempt=2 session=aiq-build-{a} ")),
        "{calls:?}"
    );
    assert!(
        calls[3].ends_with(&format!("--resume {first}")),
        "{calls:?}"
    );
    assert!(calls[1].starts_with(&format!("issue={rev} ")), "{calls:?}");
    assert!(
        calls[2].starts_with(&format!("issue={rev} ")),
        "the refutation: {calls:?}"
    );
    let refute = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.1"))).unwrap();
    assert!(
        refute.contains("1. tests | built.txt:1 | nothing runs it"),
        "{refute}"
    );
    // The reviewer's command loads the Skill tool, settings that hide every
    // other skill and plugin, and only its own skill, copied into its pack;
    // its brief names the skill and keeps the review read-only.
    for call in &calls[1..3] {
        assert!(
            call.contains(" --tools Read,Edit,Write,Bash,Grep,Glob,Skill "),
            "{call}"
        );
        let plugins = call.split("--plugin-dir ").nth(1).unwrap().trim();
        let skills = std::path::Path::new(plugins).join("engineering/skills");
        assert!(skills.join("code-review/SKILL.md").is_file(), "{call}");
        assert!(!skills.join("debug").exists() && !skills.join("standup").exists());
        let settings = call
            .split("--settings ")
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap();
        let s: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(settings).unwrap()).unwrap();
        assert_eq!(s["syncClaudeAiPlugins"], false, "{s}");
        assert_eq!(s["disableBundledSkills"], true, "{s}");
    }
    assert!(
        refute.contains("- `engineering:code-review`: use it as a read-only checklist"),
        "{refute}"
    );
    // The builds run another engine: no skill words and no skills section.
    assert!(!calls[0].contains("--plugin-dir"), "{calls:?}");
    let build = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{a}.1"))).unwrap();
    assert!(!build.contains("## Skills"), "{build}");
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{a}.2"))).unwrap();
    assert!(brief.contains("your work was sent back"), "{brief}");
    assert!(
        brief.contains("tests | built.txt:1 | nothing runs it"),
        "{brief}"
    );
    // Said once: under "What the review found", not again in the reason.
    assert_eq!(brief.matches("nothing runs it").count(), 1, "{brief}");
    // The rework changes nothing the review named (built.txt): no progress,
    // so it is not submitted; a second time, the issue waits on the owner.
    let o = t.tick_until(&[], |o| state(o, &a) == "resumed");
    let why = worker(&o, &a).unwrap()["reason"].as_str().unwrap();
    assert!(
        why.contains("no progress: the rework after the [review] refusal")
            && why.contains("built.txt"),
        "{why}"
    );
    // The first time, uncharged, it is told how to say the fix is elsewhere.
    assert!(why.contains("rework: <why the fix is elsewhere>"), "{why}");
    // A run after a stop still carries what the work was sent back for,
    // with the review's findings (2026-12-14: a session told only that its
    // last run stopped lost them and was stopped three more times).
    let third = t.dir.join(format!("engine.ctl.brief.{a}.3"));
    common::agent::wait_for(|| third.is_file());
    let brief = std::fs::read_to_string(&third).unwrap();
    assert!(
        brief.contains("Why this work came back: your work was sent back: finish refused [review]"),
        "{brief}"
    );
    assert!(
        brief.contains("Your previous run stopped: no progress"),
        "{brief}"
    );
    assert_eq!(brief.matches("nothing runs it").count(), 1, "{brief}");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "blocked");
    let reason = t.issue(&a)["issue"]["reason"].as_str().unwrap().to_string();
    assert!(
        reason.contains("build stopped twice: no progress"),
        "{reason}"
    );
    // The blocked issue keeps its builder's claim. The owner drops it in
    // ait itself: no claim is left on it, and ait's own check has nothing
    // to report about it. A recent ait (v0.3.5 does) frees the claim on
    // `dropped`; with an older ait the next tick releases aiq's claim.
    assert_eq!(t.issue(&a)["claim"]["session"], format!("aiq-build-{a}"));
    t.ait_ok(&["state", &a, "dropped", "--reason", "not wanted", "--force"]);
    let o = t.aiq_cfg(&["tick"]);
    let released = o.json["issues"].as_array().and_then(|rows| {
        rows.iter()
            .find(|r| r["issue"] == a.as_str() && r["state"] == "released")
            .cloned()
    });
    match released {
        Some(row) => {
            assert_eq!(o.code, 0, "{}", o.stdout);
            assert!(row["reason"].as_str().unwrap().contains("dropped"), "{row}");
        }
        // ait freed it: the tick has no claim to release.
        None => assert!(
            o.code == 0 || o.json["error"]["code"] == "NOTHING_TO_DO",
            "{}",
            o.stdout
        ),
    }
    // Nothing comes back for a dropped issue: its worktree, clean but for
    // what the builder committed, goes on that tick (issue #50).
    assert!(
        !t.dir
            .join("demo.worktrees")
            .join(format!("task-{a}"))
            .exists(),
        "{}",
        o.stdout
    );
    assert!(t.issue(&a)["claim"]["session"].is_null(), "{}", t.issue(&a));
    let check = t.ait(&["check"]);
    assert!(
        !check.stdout.contains("CLAIM_ON_CLOSED"),
        "{}",
        check.stdout
    );

    // The owner brings it back with an answer: the rework follows the
    // answer, so changing nothing the refusal named is not "no progress".
    t.ait_ok(&["note", &a, "answer: built.txt is right as it is"]);
    // Normal risk from here: no refutation pass, whose brief would take the
    // review brief's file name in the scripted engine.
    t.ait_ok(&["edit", &a, "--labels", "plain", "--force"]);
    t.ait_ok(&["state", &a, "ready", "--reason", "answered", "--force"]);
    t.tick_until(&[], |o| state(o, &a) == "submitted");

    // Its second review is told what the first upheld, and judges whether
    // that still holds instead of reviewing from scratch (one issue took
    // eight builds of fresh findings, 2026-12-03).
    let second = || {
        std::fs::read_dir(&t.dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("engine.ctl.brief.")
            })
            .filter_map(|e| std::fs::read_to_string(e.path()).ok())
            .find(|b| b.contains("## Earlier review rounds"))
    };
    t.tick_until(&[], |_| second().is_some());
    let brief = second().unwrap();
    assert!(brief.contains("This is review round 2"), "{brief}");
    assert!(
        brief.contains("- R1.1: tests | built.txt:1 | nothing runs it"),
        "{brief}"
    );
    assert!(brief.contains("`earlier: <id> | holds`"), "{brief}");
    assert!(brief.contains("## How to judge a re-review"), "{brief}");
    // It also sees the owner's ruling, as part of the outcome: a reviewer
    // that never saw one failed a change for following it (2026-12-04).
    assert!(
        brief.contains("## The owner's rulings on this issue")
            && brief.contains("- answer: built.txt is right as it is"),
        "{brief}"
    );

    // With `recheck`, the rework of a red gate runs the tests that failed
    // again before its review (one issue went red on the same test seven
    // times, a full gate each, 2026-12-04). Still red: straight back to
    // the builder with the output, no review and no gate spent.
    t.ait_ok(&[
        "state",
        &a,
        "dropped",
        "--reason",
        "done with it",
        "--force",
    ]);
    let rc = t.dir.join("recheck.ctl");
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "recheck = \"{}\" \"{}\"\n",
        common::testgate().display(),
        rc.display()
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write b.txt one\non 1 build commit\non 1 build check test:Built.Works\n\
         on 2 build write b2.txt two\non 2 build commit\non 3 build write b3.txt three\n\
         on 3 build commit\nverify verdict pass\n",
    )
    .unwrap();
    // Built.Works fails until the rework adds b3.txt (its third build).
    let red = "redunless b3.txt Built.Works\n";
    std::fs::write(t.ctl(), red).unwrap();
    std::fs::write(&rc, red).unwrap();
    let b = t.ready("Build B", "B is built");
    t.tick_until(&[], |_| {
        t.issue(&b)["issue"]["state"] == "ready" && t.gate_calls().len() == 1
    });
    let gates = t.gate_calls().len();
    let o = t.tick_until(&[], |o| state(o, &b) == "resumed");
    let why = worker(&o, &b).unwrap()["reason"].as_str().unwrap();
    assert!(
        why.contains("the recheck on the rework merged with main still fails Built.Works"),
        "{why}"
    );
    let recheck = std::fs::read_to_string(t.dir.join("recheck.ctl.calls")).unwrap();
    assert!(recheck.contains("cited=Built.Works"), "{recheck}");
    assert_eq!(t.gate_calls().len(), gates, "no gate for a reproduced red");
    // The next rework fixes it: on to review and the full gate, though it
    // touched nothing named Built.Works ("no progress" would have refused it).
    t.tick_until(&[], |_| t.issue(&b)["issue"]["state"] == "done");
    assert_eq!(t.gate_calls().len(), gates + 1);

    // Proof only a reviewer can give (2026-12-04: a check that already held
    // could not finish, as no test proves it). Even at risk-low its review
    // runs, and the blind brief asks the reviewer to check it.
    std::fs::write(t.ctl(), "").unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write d.txt d\nbuild commit\nbuild check review:\n\
         verify verdict followup d.txt:1 name it after what it holds\n",
    )
    .unwrap();
    let d = t.ready("Build D", "D already holds");
    t.ait_ok(&["edit", &d, "--labels", "risk-low"]);
    t.tick_until(&[], |_| t.issue(&d)["issue"]["state"] == "done");
    // The review's point for later did not block the merge. aiq files
    // nothing itself: Waits on me puts the point to the owner, one at a
    // time and not counted as open, and the owner's "File it" files it as
    // an idea discovered from D.
    {
        let srv = t.serve();
        let p = srv.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let w = srv.json(&format!("/api/{p}/waits"));
        let pt = w["points"].clone();
        assert_eq!(pt["waiting"], 1, "{w}");
        assert_eq!(pt["id"], d.as_str(), "{w}");
        assert_eq!(pt["headline"], "name it after what it holds", "{w}");
        assert!(
            !w["items"].to_string().contains("name it after"),
            "a point is not an open item: {w}"
        );
        let n = pt["options"][0]["id"].as_str().unwrap().to_string();
        assert_eq!(pt["options"][0]["do"], "point_file", "{w}");
        let (code, r) = srv.act(&p, &format!(r#"{{"do":"point_file","id":"{n}"}}"#));
        assert_eq!(code, 200, "{r}");
        let fid = r["issue"].as_str().unwrap().to_string();
        let f = t.issue(&fid);
        assert_eq!(f["links"]["discovered_from"][0]["id"], d.as_str(), "{f}");
        assert!(
            f.to_string()
                .contains("d.txt:1 | name it after what it holds"),
            "{f}"
        );
        assert_eq!(srv.json(&format!("/api/{p}/waits"))["points"]["waiting"], 0);
        // Answered once: a second answer finds nothing waiting.
        let (code, _) = srv.act(&p, &format!(r#"{{"do":"point_drop","id":"{n}"}}"#));
        assert_ne!(code, 200);
    }
    let revs = t.ait_ok(&["list", "--parent", &d, "--type", "review", "--all"]);
    let rev = revs["issues"][0]["id"].as_str().unwrap().to_string();
    assert!(
        t.engine_calls()
            .iter()
            .any(|c| c.starts_with(&format!("issue={rev} "))),
        "a review only a reviewer can prove was skipped"
    );
    let blind = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{rev}.1"))).unwrap();
    assert!(
        blind.contains("## Proved by your review")
            && blind.contains("1. D already holds (proof: review:)"),
        "{blind}"
    );
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{d}.1"))).unwrap();
    assert!(brief.contains("`review:` (what only reading"), "{brief}");

    // aiq's own evidence job re-points a reviewed criterion onto a test
    // the gate passed, on the commit the review read: the review stands
    // and it lands (2026-12-13: such a re-point voided a review, and the
    // issue was held for "review proof changed after its review").
    std::fs::write(t.ctl(), "nopass\npasskey Late.Works\n").unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write g.txt g\nbuild commit\nbuild checkone 1 test:Never.Ran\n\
         build checkone 2 review:\nverify verdict pass\n\
         evidence repoint 1 test:Late.Works\nevidence repoint 2 test:Late.Works\n",
    )
    .unwrap();
    let g = t.ready("Build G", "G is built\nG reads well");
    t.tick_until(&[], |_| t.issue(&g)["issue"]["state"] == "done");
    let gn = t.issue(&g).to_string();
    assert!(gn.contains("evidence re-pointed by aiq (job "), "{gn}");
    assert!(!gn.contains("review proof changed"), "{gn}");
    let grevs = t.ait_ok(&["list", "--parent", &g, "--type", "review", "--all"]);
    assert_eq!(
        grevs["issues"].as_array().unwrap().len(),
        1,
        "one review, kept across the re-point: {grevs}"
    );
    std::fs::write(t.ctl(), "").unwrap();

    // A red that only the evidence caused is fixed in the evidence
    // (2026-12-04: the gate found no test by a cited name, the builder
    // re-pointed its evidence, and aiq blocked that as "no progress").
    std::fs::write(t.ctl(), "nocite Cart.Group\n").unwrap();
    std::fs::write(
        t.dir.join("engine.ctl"),
        "on 1 build write e.txt e\non 1 build commit\non 1 build check test:Cart.Group\n\
         on 2 build write e2.txt e\non 2 build commit\non 2 build check test:Cart.Works\n\
         verify verdict pass\n",
    )
    .unwrap();
    let e = t.ready("Build E", "E is built");
    t.tick_until(&[], |_| t.issue(&e)["issue"]["state"] == "done");
    let notes = t.issue(&e)["notes"].to_string();
    assert!(notes.contains("no such test: Cart.Group"), "{notes}");
    assert!(!notes.contains("no progress"), "{notes}");
}

#[test]
fn a_clean_room_worker_with_a_pack_pauses_at_its_budget_and_resumes() {
    let t = T::tenant("budget");
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    let e = common::testengine();
    let ctl = t.dir.join("engine.ctl");
    t.with_engine(&format!(
        "clean.claude = \"{}\" \"{}\" --tools Read,Edit,Write --pack {{pack}} --session-id {{session}}\n\
         pack.build = packs/build\nprompt.build = prompts/build.md\n\
         budget.build = 1000\nbudget_pause_minutes = 1\nboot_budget = 100\nretro_every = 2\nprohibition_trial = on\n\
         tools.build = --tools Read,Edit,Bash\n",
        e.display(),
        ctl.display()
    ));
    t.write("packs/build/rules.md", "Use the house style.\n");
    t.write(
        "prompts/build.md",
        "Keep commits small.\n<!-- prohibitions -->\nNever push.\nDo not stash.\nNever merge.\nYou must not tag.\n<!-- /prohibitions -->\n",
    );
    std::fs::write(
        &ctl,
        "on 1 usage 2000\non 1 sleep 30\non 2 write built.txt yes\non 2 commit\non 2 check test:Built.Works\n",
    )
    .unwrap();
    // The prompt has 4 prohibition lines, over the default of 3.
    let o = t.aiq_cfg(&["lint-prompts"]);
    assert_eq!(o.code, 7, "{}", o.stdout);
    assert_eq!(
        o.json["prompts"][0]["prohibitions"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    let o = t.aiq_cfg(&["clean-room", "on"]);
    assert_eq!(o.json["clean_room"], true, "{}", o.stdout);
    // Risk-low: no review beyond the gate.
    let a = t.ready("Build A", "A is built");
    t.ait_ok(&["edit", &a, "--labels", "risk-low"]);
    let o = t.aiq_env(&["tick"], &fast);
    assert_eq!(worker(&o, &a).unwrap()["clean_room"], true, "{}", o.stdout);

    // Over 85% of its budget the worker is stopped and paused, not charged.
    let o = t.tick_until(&fast, |o| state(o, &a) == "paused");
    let why = worker(&o, &a).unwrap()["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(why.contains("85% of its token budget"), "{why}");
    // The owner changes main meanwhile: aiq's handoff names the main it
    // was written at, so the resumed brief flags it stale.
    t.write("notes.txt", "owner\n");
    t.git(&["add", "notes.txt"]);
    t.git(&["commit", "-q", "-m", "owner notes"]);
    let o = t.tick_until(&fast, |o| state(o, &a) == "resumed");
    let why = worker(&o, &a).unwrap()["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(why.contains("token budget"), "{why}");
    let o = t.tick_until(&fast, |o| state(o, &a) == "submitted");
    assert_eq!(worker(&o, &a).unwrap()["risk_low"], true, "{}", o.stdout);
    t.tick_until(&fast, |_| t.issue(&a)["issue"]["state"] == "done");

    // The clean-room command ran, with the pack copied into the job's folder.
    let calls = t.engine_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    // tools.build trims the build's tools, on the resume too, in place of
    // the command's own --tools (a second one would add to it).
    assert!(
        calls
            .iter()
            .all(|c| c.ends_with(" --tools Read,Edit,Bash") && !c.contains("Read,Edit,Write")),
        "{calls:?}"
    );
    let pack = calls[0]
        .split("--pack ")
        .nth(1)
        .unwrap()
        .split(" --session-id")
        .next()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(std::path::Path::new(pack).join("rules.md")).unwrap(),
        "Use the house style.\n"
    );
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{a}.1"))).unwrap();
    assert!(brief.contains("Keep commits small."), "{brief}");
    assert!(!brief.contains("<!--"), "{brief}");
    // The prohibition comparison: A's arm decides whether its brief has the
    // marked block, and the report counts A in that arm.
    let o = t.aiq_cfg(&["prohibitions"]);
    let arms = o.json["arms"].as_array().unwrap();
    let mine = arms
        .iter()
        .find(|r| r["issues"] == 1)
        .unwrap_or_else(|| panic!("{}", o.stdout));
    assert_eq!(mine["published"], 1, "{}", o.stdout);
    assert_eq!(
        brief.contains("Never push."),
        mine["arm"] == "with",
        "{}\n{brief}",
        o.stdout
    );
    let brief = std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{a}.2"))).unwrap();
    assert!(brief.contains("## Last handoff (aiq-build-"), "{brief}");
    assert!(brief.contains("at its token budget"), "{brief}");
    assert!(
        brief.contains("Stale: main has moved 1 commit(s) since this handoff"),
        "{brief}"
    );
    assert!(brief.contains("owner notes"), "{brief}");

    // It started with 175 tokens before its brief, over boot_budget 100:
    // the owner sees it. The engine charged the brief too (a token per two
    // bytes), and that part is not start-up.
    let o = t.aiq_cfg(&["status"]);
    let needs = o.json["needs_you"].as_array().unwrap();
    let boot = needs
        .iter()
        .find(|n| n["kind"] == "boot")
        .unwrap_or_else(|| panic!("{}", o.stdout));
    // It names a fresh session and sends the owner to boot-cost, without
    // blaming the rules file or pack alone.
    let why = boot["reason"].as_str().unwrap();
    assert!(
        why.contains("started a fresh session with 175 tokens before its brief"),
        "{why}"
    );
    assert!(why.contains("NEXT: run aiq boot-cost"), "{why}");
    // Waits on me shows it as a short headline, then what happened, the
    // likely cause and the next step, each on its own.
    {
        let s = t.serve();
        let p = s.json("/api/projects")["projects"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let waits = s.json(&format!("/api/{p}/waits"));
        let item = waits["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "Start-up cost")
            .unwrap_or_else(|| panic!("{waits}"))
            .clone();
        assert!(
            item["headline"]
                .as_str()
                .unwrap()
                .ends_with("started over its start-up budget"),
            "{item}"
        );
        let labels: Vec<&str> = item["facts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["label"].as_str())
            .collect();
        assert_eq!(
            labels,
            ["What happened", "Likely cause", "Next step"],
            "{item}"
        );
        assert!(
            item["facts"][2]["text"]
                .as_str()
                .unwrap()
                .starts_with("Run aiq boot-cost"),
            "{item}"
        );
        assert!(
            item["ask"]
                .as_str()
                .unwrap()
                .contains("NEXT: run aiq boot-cost"),
            "{item}"
        );
    }
    // The owner raises boot_budget: the next tick judges the alarm again
    // against the new budget and clears it, with no new build.
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    std::fs::write(
        t.cfg(),
        cfg.replace("boot_budget = 100", "boot_budget = 1000"),
    )
    .unwrap();
    t.aiq_env(&["tick"], &fast);
    let o = t.aiq_cfg(&["status"]);
    let needs = o.json["needs_you"].as_array().unwrap();
    assert!(!needs.iter().any(|n| n["kind"] == "boot"), "{}", o.stdout);
    let o = t.aiq_cfg(&["boot-cost"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let runs = o.json["runs"].as_array().unwrap();
    assert!(runs.iter().all(|r| r["boot_tokens"] == 175), "{}", o.stdout);
    assert!(
        runs.iter()
            .any(|r| r["command"] == "clean.claude + tools.build"),
        "{}",
        o.stdout
    );
    // This engine is not claude: skills never load, so no kind is measured
    // again for its skills alone.
    assert!(
        !runs
            .iter()
            .any(|r| r["command"].as_str().unwrap().contains("+ skills.")),
        "{}",
        o.stdout
    );
    // An engine that fails (say, not signed in) measures nothing.
    std::fs::write(&ctl, "exit 1\n").unwrap();
    let o = t.aiq_cfg(&["boot-cost"]);
    assert_eq!(o.code, 7, "{}", o.stdout);
    let msg = o.json["error"]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("no start-up cost was measured"),
        "{}",
        o.stdout
    );

    // The refinery: C conflicts with a change that reached main while it
    // was built. Before charging it, a light job resolves only the
    // conflicted lines; aiq commits the merge and C lands without rework.
    std::fs::write(
        &ctl,
        "build write shared.txt from C\nbuild sleep 1\nbuild commit\nbuild check test:Built.Works\n\
         refine write shared.txt from main and from C\n\
         retro plan idea: Smaller tasks | the refusals above show it\n",
    )
    .unwrap();
    let c = t.ready("Build C", "C is built");
    t.ait_ok(&["edit", &c, "--labels", "risk-low"]);
    let o = t.aiq_env(&["tick"], &fast);
    assert_eq!(state(&o, &c), "started", "{}", o.stdout);
    t.write("shared.txt", "from main\n");
    t.git(&["add", "shared.txt"]);
    t.git(&["commit", "-q", "-m", "main changes shared.txt"]);
    let o = t.tick_until(&fast, |o| {
        o.json["workers"].as_array().is_some_and(|w| {
            w.iter()
                .any(|r| r["issue"] == c.as_str() && r["state"] == "refined")
        })
    });
    let row = o.json["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["state"] == "refined")
        .unwrap();
    assert_eq!(row["outside"], serde_json::json!([]), "{}", o.stdout);
    t.tick_until(&fast, |_| t.issue(&c)["issue"]["state"] == "done");
    assert_eq!(t.read("shared.txt"), "from main and from C\n");
    let notes = t.issue(&c)["notes"].to_string();
    assert!(notes.contains("refine job"), "{notes}");
    assert!(!notes.contains("finish refused"), "{notes}");

    // Two publishes (retro_every = 2): a retrospective reads aiq's digest
    // and files its proposal as an agent idea the owner decides on.
    t.tick_until(&fast, |o| {
        o.json["workers"].as_array().is_some_and(|w| {
            w.iter()
                .any(|r| r["kind"] == "retro" && r["state"] == "filed")
        })
    });
    let ideas = t.ait_ok(&["list", "--state", "idea"]);
    let idea = ideas["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["title"] == "Smaller tasks")
        .unwrap_or_else(|| panic!("{ideas}"));
    let notes = t.issue(idea["id"].as_str().unwrap())["notes"].to_string();
    assert!(notes.contains("origin: agent retro job"), "{notes}");
    let brief = std::fs::read_to_string(t.dir.join("engine.ctl.brief.retro.1")).unwrap();
    assert!(brief.contains("- published: 2"), "{brief}");
}
