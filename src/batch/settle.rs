//! Whether reruns alone prove that the member a red batch points at is to
//! blame. Its failed tests run on two trees that differ only by that
//! member: `own` has it, `below` does not. Only a test that fails on the
//! first and passes on the second, by its exact name, is proof. Anything
//! less leaves the verdict to a gate of that member alone.

use super::{Link, culprit};
use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::gate::Ran;
use crate::redgate::{Class, Diagnosis};
use crate::{events, gatemem, git, own, publish, stack};
use serde_json::json;

/// What the reruns proved: a red of the member as its own gate would give.
pub struct Proof {
    pub msg: String,
    pub failed: Vec<String>,
    pub diag: Diagnosis,
    /// The failure names a file the member changed.
    pub explained: bool,
}

/// Settles the red of a batch on the member `l`, or not (event `batch`
/// `settled`, with why not). `failed` and `red` are what the batch's gate
/// reported.
pub fn settle(
    repo: &Repo,
    cfg: &Config,
    l: &Link,
    main: &str,
    failed: &[String],
    red: &str,
) -> Result<Option<Proof>> {
    let found = prove(repo, cfg, l, main, failed, red)?;
    let data = match &found {
        Ok(p) => json!({"proven": true, "tests": p.failed}),
        Err(why) => json!({"proven": false, "reason": why}),
    };
    events::append(repo, Some(&l.m.id), "batch", "settled", data)?;
    Ok(found.ok())
}

fn prove(
    repo: &Repo,
    cfg: &Config,
    l: &Link,
    main: &str,
    failed: &[String],
    red: &str,
) -> Result<std::result::Result<Proof, String>> {
    let no = |why: &str| Ok(Err(why.to_string()));
    let tests = culprit::asked(failed);
    if tests.is_empty() {
        return no("the gate named no failed test that can run alone");
    }
    if !cfg.values.contains_key("recheck") {
        return no("no recheck is set");
    }
    // A test that fails without any change's help proves nothing.
    let mut doubtful = crate::measures::flaky_tests(&repo.project)?;
    doubtful.extend(crate::broken::known(&repo.project)?);
    let fair: Vec<&String> = tests.iter().filter(|t| !doubtful.contains(t)).collect();
    if fair.is_empty() {
        return no("every failed test is known to fail without a cause");
    }
    let mut on = vec![main.to_string()];
    on.extend(stack::shas(&l.m.below));
    let Some(below) = own::merged(&repo.root, &on)? else {
        return no("what it is built on conflicts with main");
    };
    let Some(alone) = own::merged(&repo.root, &[below.clone(), l.m.auth.tip.clone()])? else {
        return no("it conflicts with main");
    };
    // As for a gate, what it started on counts too.
    let from = events::now_i64() - 60_000;
    let run = |what: &str, commit: &str| {
        let name = format!("{}-{what}", l.m.id);
        culprit::rerun(repo, cfg, &name, commit, main, &tests)
    };
    let Some(with) = run("alone", &alone)? else {
        return no("the rerun with it did not end by itself");
    };
    let mut again: Vec<String> = fair
        .into_iter()
        .filter(|t| with.failed.contains(t))
        .cloned()
        .collect();
    if with.code == Some(0) || again.is_empty() {
        return no("no failed test failed again with it alone");
    }
    let flaky = &doubtful;
    let diag = match read(repo, cfg, &with, &again, flaky) {
        Ok(d) => d,
        Err(why) => return Ok(Err(why)),
    };
    let Some(without) = run("without", &below)? else {
        return no("the rerun without it did not end by itself");
    };
    if let Some(why) = crate::diagnose::reported(results(&without).as_deref()) {
        return Ok(Err(format!("the rerun reported a machine fault: {why}")));
    }
    if without.code != Some(0) {
        return no("the rerun without it was red too");
    }
    again.retain(|t| without.passed.contains(t) && !without.failed.contains(t));
    if again.is_empty() {
        return no("no test that failed with it is listed as passed without it");
    }
    let floor = gatemem::floor_mb(cfg)?;
    if let Some(peak) = gatemem::peak_between(from, events::now_i64(), floor)? {
        return Ok(Err(format!("this PC ran short of memory: {peak}")));
    }
    if publish::main_sha(repo, cfg)? != main {
        return no("main moved during the reruns");
    }
    let range = [below.as_str(), alone.as_str()];
    let names = ["diff", "--name-only", "-z", "--no-renames"];
    let diff = git::run(&repo.root, &[&names[..], &range[..]].concat())?;
    let changed = git::split_z(&diff.stdout);
    let explained = crate::redgate::names_changed(&diag.evidence, &changed).is_some();
    let minutes = cfg.num("gate_timeout_minutes")?;
    let head = crate::redgate::red_text(&diag, with.code, &again, minutes);
    let short = |s: &str| s.chars().take(10).collect::<String>();
    let log = red.rsplit_once("the gate's log is ").map_or("", |x| x.1);
    let msg = format!(
        "{head}; fails in a rerun of the failed tests with this change alone ({}) and passes \
         without it ({}); main is unchanged; the batch's gate log is {log}; the rerun's log is {}",
        short(&alone),
        short(&below),
        with.log.display()
    );
    Ok(Ok(Proof {
        msg,
        failed: again,
        diag,
        explained,
    }))
}

fn results(r: &Ran) -> Option<std::path::PathBuf> {
    r.log.parent().map(|d| d.join("results"))
}

/// What the red rerun says, unless its red is the machine's.
fn read(
    repo: &Repo,
    cfg: &Config,
    r: &Ran,
    failed: &[String],
    flaky: &[String],
) -> std::result::Result<Diagnosis, String> {
    let results = results(r);
    let strip = repo.gate_worktree(cfg).to_string_lossy().to_string();
    let diag = crate::redgate::diagnose(&r.log, results.as_deref(), &strip);
    let words = crate::redwords::configured(&cfg.get("environment_words", ""));
    let reported = crate::diagnose::reported(results.as_deref());
    let reported = reported.as_deref();
    match crate::redgate::classify_with(&diag, failed, flaky, false, &words, reported) {
        Class::Branch => Ok(diag),
        Class::Environment(why) => Err(why),
        _ => Err("the rerun's red says nothing about it".to_string()),
    }
}

/// The member a split points at, kept until a verdict on it alone says
/// whether that was right, in this pass or a later one.
pub fn point(repo: &Repo, m: &super::Member, how: &serde_json::Value) -> Result<()> {
    let c = db::open()?;
    let v = json!({"tip": m.auth.tip, "by": how["by"]});
    db::kv_set(&c, &repo.project, &key(&m.id), &v.to_string())
}

fn key(id: &str) -> String {
    format!("batch_suspect:{id}")
}

/// Records whether the member a split pointed at was the one to blame
/// (event `batch` `culprit`). Nothing when none was pointed at this commit.
pub fn answered(repo: &Repo, m: &super::Member, right: bool) -> Result<()> {
    let c = db::open()?;
    let Some(v) = db::kv_get(&c, &repo.project, &key(&m.id))? else {
        return Ok(());
    };
    let v: serde_json::Value = serde_json::from_str(&v).unwrap_or_default();
    db::write(&c, |c| {
        use crate::db::Db;
        let sql = "DELETE FROM kv WHERE project = ?1 AND key = ?2";
        c.execute(sql, rusqlite::params![repo.project, key(&m.id)])
            .db()?;
        if v["tip"] == m.auth.tip.as_str() {
            let data = json!({"by": v["by"], "right": right});
            events::append_on(c, repo, Some(&m.id), "batch", "culprit", data)?;
        }
        Ok(())
    })
}
