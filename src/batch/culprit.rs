//! Which member of a red batch to gate alone first. The batch is a chain of
//! merges, one per member, so the failed tests are run (`recheck`) on it
//! from the first merge on: the member at whose merge they first fail is
//! the likely one. This only picks the order. Its own gate still decides,
//! and an issue is charged for nothing else.

use super::Link;
use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::redgate::{Class, Diagnosis};
use crate::{events, gate, git, jobs};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// The most tests run to find the member; of more, one per class.
const MOST: usize = 20;

/// The member to gate first: its place in the batch, and how it was found.
pub struct Pick {
    pub at: usize,
    pub how: Value,
}

/// Looks for the likely culprit of the red batch `links` on `main`. `None`
/// when nothing points at one member: the oldest goes first, as ever. The
/// answer is kept per tree and main: a cached red splits again on each tick.
pub fn find(
    repo: &Repo,
    cfg: &Config,
    links: &[Link],
    main: &str,
    diag: &Diagnosis,
    class: &Class,
    failed: &[String],
) -> Result<Option<Pick>> {
    let Some(last) = links.last() else {
        return Ok(None);
    };
    if !matches!(class, Class::Branch | Class::Suspect(..)) {
        return Ok(None);
    }
    let key = format!("batch_culprit:{}:{main}", last.tree);
    let c = db::open()?;
    if let Some(v) = db::kv_get(&c, &repo.project, &key)? {
        let v: Value = serde_json::from_str(&v).unwrap_or(Value::Null);
        let at = links
            .iter()
            .position(|l| v["issue"] == l.m.id.as_str() && v["tip"] == l.m.auth.tip.as_str());
        return Ok(at.map(|at| Pick { at, how: v }));
    }
    drop(c);
    let found = match by_file(repo, links, main, diag)? {
        Some(at) => Some((at, json!({"by": "file"}))),
        None => by_tests(repo, cfg, links, main, failed)?,
    };
    let how = match &found {
        Some((at, how)) => {
            let mut v = how.clone();
            v["issue"] = json!(links[*at].m.id);
            v["tip"] = json!(links[*at].m.auth.tip);
            v
        }
        None => json!({}),
    };
    let c = db::open()?;
    db::kv_set(&c, &repo.project, &key, &how.to_string())?;
    Ok(found.map(|(at, _)| Pick { at, how }))
}

/// Records whether the member a split pointed at was the one to blame, once
/// the gate of it alone has said so (event `batch` `culprit`).
pub fn answered(
    repo: &Repo,
    suspect: &mut Option<(String, Value)>,
    ids: &[String],
    right: bool,
) -> Result<()> {
    let [id] = ids else { return Ok(()) };
    if let Some((_, how)) = suspect.take_if(|(s, _)| s == id) {
        let c = db::open()?;
        db::write(&c, |c| {
            let data = json!({"by": how["by"], "right": right});
            events::append_on(c, repo, Some(id), "batch", "culprit", data)
        })?;
    }
    Ok(())
}

/// The one member that changed a file the failure names.
fn by_file(repo: &Repo, links: &[Link], main: &str, diag: &Diagnosis) -> Result<Option<usize>> {
    let mut hit = None;
    let mut base = main;
    for (i, l) in links.iter().enumerate() {
        let range = format!("{base}..{}", l.merge);
        let r = git::run(
            &repo.root,
            &["diff", "--name-only", "-z", "--no-renames", &range],
        )?;
        let changed = git::split_z(&r.stdout);
        if crate::redgate::names_changed(&diag.evidence, &changed).is_some() {
            if hit.is_some() {
                return Ok(None);
            }
            hit = Some(i);
        }
        base = &l.merge;
    }
    Ok(hit)
}

/// `tests`, or of more than [`MOST`] the first of each class, one that is
/// no row of a parameterised test when there is one.
fn sample(tests: Vec<String>) -> Vec<String> {
    if tests.len() <= MOST {
        return tests;
    }
    let plain = |t: &str| !t.contains(['(', ' ']);
    let mut out: Vec<(String, String)> = Vec::new();
    for t in tests {
        let name = t.split('(').next().unwrap_or(&t);
        let class = name.rsplit_once('.').map_or(name, |(c, _)| c).to_string();
        match out.iter_mut().find(|(c, _)| *c == class) {
            Some((_, kept)) if !plain(kept) && plain(&t) => *kept = t,
            Some(_) => {}
            None => out.push((class, t)),
        }
    }
    out.truncate(MOST);
    out.into_iter().map(|(_, t)| t).collect()
}

/// The member at whose merge the failed tests first fail again.
fn by_tests(
    repo: &Repo,
    cfg: &Config,
    links: &[Link],
    main: &str,
    failed: &[String],
) -> Result<Option<(usize, Value)>> {
    let tests: Vec<String> = failed
        .iter()
        .filter(|t| !t.starts_with("holdout"))
        .cloned()
        .collect();
    let tests = sample(tests);
    if tests.is_empty() || !cfg.values.contains_key("recheck") {
        return Ok(None);
    }
    let limit = Duration::from_secs(cfg.num("gate_timeout_minutes")?.saturating_mul(60));
    let start = Instant::now();
    let mut ran = Vec::new();
    // The whole chain is known to fail: its last merge is not run again.
    for (i, l) in links.iter().enumerate().take(links.len() - 1) {
        if start.elapsed() > limit {
            return Ok(None);
        }
        let name = format!("{}-culprit", l.m.id);
        // A test an earlier merge does not have yet is no failure there.
        let Some(word) = probe(repo, cfg, &name, &l.merge, main, &tests)? else {
            return Ok(None);
        };
        ran.push(json!({"issue": l.m.id, "result": word}));
        if word == "reproduced" {
            return Ok(Some((i, json!({"by": "tests", "ran": ran}))));
        }
    }
    // Not one answer: that the last merge is left over says nothing.
    if !ran.is_empty() && ran.iter().all(|r| r["result"] == "error") {
        return Ok(None);
    }
    Ok(Some((links.len() - 1, json!({"by": "tests", "ran": ran}))))
}

/// Runs `tests` (`recheck`) on `commit`, in the gate's place: the word of
/// [`crate::recheck::judge`], `None` when it gave no result.
pub fn probe(
    repo: &Repo,
    cfg: &Config,
    name: &str,
    commit: &str,
    base: &str,
    tests: &[String],
) -> Result<Option<&'static str>> {
    let ran = rerun(repo, cfg, name, commit, base, tests)?;
    Ok(ran.map(|r| crate::recheck::judge(r.code, tests, &r.passed, &r.failed)))
}

/// Runs `tests` (`recheck`) on `commit`; `None` when it gave no result.
pub fn rerun(
    repo: &Repo,
    cfg: &Config,
    name: &str,
    commit: &str,
    base: &str,
    tests: &[String],
) -> Result<Option<gate::Ran>> {
    let dir = gate::run_dir(repo, name)?;
    let tree = git::ok(&repo.root, &["rev-parse", &format!("{commit}^{{tree}}")])?;
    let env = [
        ("GATE_CITED_TESTS", tests.join(" ")),
        ("AIQ_BASE", base.to_string()),
        ("AIQ_TIP", commit.to_string()),
        ("AIQ_TREE", tree.trim().to_string()),
        ("AIQ_JOB_TOKEN", jobs::token()),
    ];
    let r = match crate::machines::place_gate(repo, cfg)? {
        Some(m) => crate::relay::check(repo, cfg, &m, "recheck", commit, &dir, &env)?,
        None => {
            let wt = gate::worktree(repo, cfg)?;
            gate::checkout(&wt, commit)?;
            gate::run(repo, cfg, "recheck", &wt, &dir, &env, &mut |_| Ok(()))?
        }
    };
    Ok(r.filter(|r| r.code.is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_failed_tests_are_sampled_one_per_class() {
        let few = vec!["A.X(1)".to_string(), "A.Y".to_string()];
        assert_eq!(sample(few.clone()), few);
        let mut many: Vec<String> = (0..12).map(|n| format!("N.Cart.Row({n}.5)")).collect();
        many.push("N.Cart.Adds".into());
        many.extend((0..9).map(|n| format!("N.Door.T{n}")));
        assert_eq!(sample(many), ["N.Cart.Adds", "N.Door.T0"]);
        let wide: Vec<String> = (0..30).map(|n| format!("C{n}.T")).collect();
        assert_eq!(sample(wide).len(), MOST);
    }
}
