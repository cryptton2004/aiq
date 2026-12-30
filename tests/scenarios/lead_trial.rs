//! The delegation pilot: eligible builds are split per issue into a lead
//! arm that may hand work to subagents and a control arm that may not.

use crate::common::{T, testengine};
use serde_json::Value;

/// The scripted engine under Claude Code's name, so that aiq treats the
/// command as Claude Code's (only such commands are offered subagents).
fn claude_engine(t: &T, extra: &str) {
    let bin = t.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(testengine(), &claude).unwrap();
    let ctl = t.dir.join("engine.ctl");
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "engine.claude = \"{c}\" \"{l}\" -p --model {{model}} --session-id {{session}}\n\
         resume.claude = \"{c}\" \"{l}\" -p --resume {{session}}\n{extra}",
        c = claude.display(),
        l = ctl.display()
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
}

fn deep(t: &T, title: &str) -> String {
    let id = t.ait_ok(&[
        "add",
        "APP",
        title,
        "--criteria",
        "it is there",
        "--agent",
        "deep",
    ])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.ait_ok(&["state", &id, "ready"]);
    id
}

fn set(t: &T, from: &str, to: &str) {
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    assert!(cfg.contains(from), "{cfg}");
    std::fs::write(t.cfg(), cfg.replace(from, to)).unwrap();
}

/// Every job of `kind` for `issue` (reviews by their parent), oldest first.
fn jobs(t: &T, kind: &str, issue: &str) -> Vec<Value> {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let mut st = db
        .prepare(
            "SELECT data FROM jobs WHERE kind = ?1 AND (issue = ?2 OR json_extract(data, '$.parent') = ?2) ORDER BY id",
        )
        .unwrap();
    st.query_map([kind, issue], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|d| serde_json::from_str(&d.unwrap()).unwrap())
        .collect()
}

fn offers_agent(job: &Value) -> bool {
    job["words"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w.as_str().unwrap().split(',').any(|t| t == "Agent"))
}

fn brief(t: &T, id: &str, attempt: i64) -> String {
    std::fs::read_to_string(t.dir.join(format!("engine.ctl.brief.{id}.{attempt}")))
        .unwrap_or_default()
}

/// Writes the control file: each issue builds its own file.
fn script(t: &T, ids: &[&str]) {
    let mut ctl = String::new();
    for id in ids {
        ctl.push_str(&format!(
            "for {id} build write {id}.txt {id}\nfor {id} build commit\nfor {id} build check test:Read.Works\n"
        ));
    }
    ctl.push_str("verify verdict pass\n");
    std::fs::write(t.dir.join("engine.ctl"), ctl).unwrap();
}

/// 2026-12-28: the owner wants to know whether a long-lived builder that
/// hands bounded work to subagents costs less per landed issue than one
/// that does everything itself. Only a split in the same weeks can tell
/// (a before/after comparison of a reading change could not, that month).
#[test]
fn only_the_lead_arm_may_delegate_and_the_reviewer_stays_the_same() {
    let t = T::tenant("leadarms");
    claude_engine(&t, "workers = 3\nneeds_you_max = 100\nlead_trial = pilot\n");
    let ids: Vec<String> = (1..=4).map(|n| deep(&t, &format!("Deep {n}"))).collect();
    let s = t.ready("Standard", "it is there");
    let mut all: Vec<&str> = ids.iter().map(String::as_str).collect();
    all.push(&s);
    script(&t, &all);
    t.tick_until(&[], |_| {
        all.iter().all(|i| t.issue(i)["issue"]["state"] == "done")
    });
    // A standard build is not enrolled.
    let sb = &jobs(&t, "build", &s)[0];
    assert!(sb["lead"].is_null() && !offers_agent(sb), "{sb}");
    let mut arms = Vec::new();
    let mut reviewers = std::collections::BTreeSet::new();
    for id in &ids {
        let b = &jobs(&t, "build", id)[0];
        let arm = b["lead"]["arm"].as_str().unwrap().to_string();
        let lead = arm == "lead";
        assert_eq!(b["lead"]["reason"], "deep tier", "{b}");
        assert_eq!(b["lead"]["offered"], lead, "{b}");
        assert_eq!(offers_agent(b), lead, "{b}");
        assert_eq!(brief(&t, id, 1).contains("## Delegating"), lead, "{id}");
        for v in jobs(&t, "verify", id) {
            assert!(!offers_agent(&v), "{v}");
            reviewers.insert(format!("{} {}", v["tier"], v["model"]));
        }
        arms.push(arm);
    }
    assert!(
        arms.contains(&"lead".to_string()) && arms.contains(&"control".to_string()),
        "{arms:?}"
    );
    assert_eq!(
        reviewers.len(),
        1,
        "the arm changed the reviewer: {reviewers:?}"
    );
    let r = t.aiq_cfg(&["trial", "lead"]);
    assert_eq!(r.code, 0, "{}", r.stdout);
    let n = |a: &str, k: &str| {
        r.json["arms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["arm"] == a)
            .unwrap()[k]
            .as_u64()
            .unwrap()
    };
    assert_eq!(
        n("lead", "enrolled") + n("control", "enrolled"),
        4,
        "{}",
        r.stdout
    );
    assert_eq!(
        n("lead", "landed") + n("control", "landed"),
        4,
        "{}",
        r.stdout
    );
    assert!(
        r.json["verdict"]
            .as_str()
            .unwrap()
            .starts_with("pilot: feasibility only"),
        "{}",
        r.stdout
    );
    // A job of unknown cost is never hidden: the arm says its spend is short.
    for a in r.json["arms"].as_array().unwrap() {
        let unknown = a["unknown_cost_jobs"].as_u64().unwrap();
        assert_eq!(a["spend_complete"], unknown == 0, "{}", r.stdout);
    }
}

/// Off, aiq builds as it always did; turning the trial off stops new
/// enrolments, and the issues already enrolled keep their arms.
#[test]
fn the_trial_off_changes_nothing_and_turning_it_off_keeps_the_arms() {
    let t = T::tenant("leadonoff");
    claude_engine(&t, "workers = 1\nneeds_you_max = 100\n");
    let build = |title: &str| {
        let id = deep(&t, title);
        script(&t, &[&id]);
        t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "done");
        jobs(&t, "build", &id)[0].clone()
    };
    let before = build("Before");
    assert!(
        before["lead"].is_null() && !offers_agent(&before),
        "{before}"
    );
    set(&t, "workers = 1\n", "workers = 1\nlead_trial = pilot\n");
    let during = build("During");
    assert!(during["lead"]["arm"].is_string(), "{during}");
    set(&t, "lead_trial = pilot\n", "lead_trial = off\n");
    let after = build("After");
    assert!(after["lead"].is_null() && !offers_agent(&after), "{after}");
    let r = t.aiq_cfg(&["trial", "lead"]);
    let enrolled: u64 = r.json["arms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["enrolled"].as_u64().unwrap())
        .sum();
    assert_eq!(enrolled, 1, "{}", r.stdout);
}

/// A lead-arm build whose subagent the engine's exit cut off (2026-12-01)
/// resumes without subagents and finishes the work itself, in its arm:
/// the arm's failures stay in its numbers, whatever the config says by
/// then.
#[test]
fn a_cut_off_lead_build_recovers_without_subagents_and_keeps_its_arm() {
    let t = T::tenant("leadcut");
    claude_engine(&t, "workers = 3\nneeds_you_max = 100\nlead_trial = pilot\n");
    let ids: Vec<String> = (1..=3).map(|n| deep(&t, &format!("Deep {n}"))).collect();
    let go = t.dir.join("go");
    let mut ctl = String::new();
    for id in &ids {
        ctl.push_str(&format!(
            "on 1 for {id} build waitfile {g}\non 1 for {id} build subagent helper\n\
             on 2 for {id} build write {id}.txt {id}\non 2 for {id} build commit\n\
             on 2 for {id} build check test:Read.Works\n",
            g = go.display()
        ));
    }
    ctl.push_str("verify verdict pass\n");
    std::fs::write(t.dir.join("engine.ctl"), ctl).unwrap();
    t.tick_until(&[], |_| t.engine_calls().len() >= 3);
    // Enrolled at their first builds; now the trial is off and would no
    // longer even find them eligible.
    set(
        &t,
        "lead_trial = pilot\n",
        "lead_trial = off\nlead_when = label:none\n",
    );
    std::fs::write(&go, "go").unwrap();
    t.tick_until(&[], |_| {
        ids.iter().all(|i| t.issue(i)["issue"]["state"] == "done")
    });
    let mut leads = 0;
    for id in &ids {
        let b = jobs(&t, "build", id);
        assert!(b.len() >= 2, "{id}: {b:?}");
        let (first, second) = (&b[0], &b[1]);
        let arm = first["lead"]["arm"].clone();
        assert_eq!(second["lead"]["arm"], arm, "{second}");
        assert_eq!(second["lead"]["recovering"], true, "{second}");
        assert!(!offers_agent(second), "{second}");
        assert!(!brief(&t, id, 2).contains("## Delegating"), "{id}");
        if arm == "lead" {
            leads += 1;
            assert!(offers_agent(first), "{first}");
        }
    }
    assert!(leads > 0, "no issue fell in the lead arm");
}

/// With `subagents = on` the control arm could delegate too, so the trial
/// would compare nothing: the build is refused before its claim, and says
/// what to change.
#[test]
fn a_trial_whose_arms_would_not_differ_is_refused_before_the_claim() {
    let t = T::tenant("leadoff");
    claude_engine(&t, "workers = 1\nlead_trial = on\nsubagents = on\n");
    let id = deep(&t, "Deep");
    std::fs::write(t.dir.join("engine.ctl"), "build commit\n").unwrap();
    let o = t.aiq_cfg(&["tick"]);
    assert!(
        o.stdout.contains("lead_trial needs subagents = off"),
        "{}",
        o.stdout
    );
    let i = t.issue(&id);
    assert_eq!(i["issue"]["state"], "ready", "{i}");
    assert!(
        i["issue"]["claimed_by"].is_null() || i["issue"]["claimed_by"] == "",
        "{i}"
    );
    assert!(t.engine_calls().is_empty());
}
