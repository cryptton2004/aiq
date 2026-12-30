//! The full run on main that a gate of less than every test owes. While
//! `gate_scope = affected` (or after a landing without a gate), main's
//! newest commit with a full green run is `refs/aiq/verified`. A run is owed
//! after `full_run_landings` commits or `full_run_hours`; it then goes
//! before every other gate and nothing is published until it has passed.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::redgate::Class;
use crate::{git, jobs, mainred, publish};
use serde_json::{Value, json};

pub const REF: &str = "refs/aiq/verified";
/// kv `{sha, why}`: a landing without a gate; a run is owed at once until
/// main's last full run has seen it.
const DUE: &str = "full_run_due";
/// kv `{main, n, at, why}`: a run that could not say anything about main.
const RETRY: &str = "full_run_retry";
const RETRY_MS: i64 = 15 * 60_000;
/// Runs of one main red on known-flaky tests only before that red counts.
const FLAKY_RUNS: i64 = 3;

/// Where main stands against its last full green run.
#[derive(Default)]
pub struct State {
    pub verified: Option<String>,
    /// Commits on main's first-parent line since then, newest first.
    pub pending: Vec<String>,
    /// Why a full run is owed now, if it is.
    pub owed: Option<String>,
}

/// The newest commit of `main`'s own line with a full green run.
pub fn verified(repo: &Repo, main: &str) -> Result<Option<String>> {
    match git::commit(&repo.root, REF)? {
        Some(v) if git::is_ancestor(&repo.root, &v, main)? => Ok(Some(v)),
        _ => Ok(None),
    }
}

/// Before something lands on `main` without a gate: a main that a full gate
/// passed is what the next full run is compared with.
pub fn base(repo: &Repo, cfg: &Config, main: &str) -> Result<()> {
    if jobs::proven(repo, cfg, &mainred::tree_of(repo, main)?)? {
        mark(repo, main)?;
    }
    Ok(())
}

/// Asks for a full run at once, as soon as `sha` is on main.
pub fn due(repo: &Repo, sha: &str, why: &str) -> Result<()> {
    let c = db::open()?;
    let v = json!({"sha": sha, "why": why});
    db::kv_set(&c, &repo.project, DUE, &v.to_string())
}

/// Why a run is owed at once, if one is.
fn asked(repo: &Repo, main: &str, verified: Option<&str>) -> Result<Option<String>> {
    let Some(v) = kept(repo, DUE)?.and_then(|v| serde_json::from_str::<Value>(&v).ok()) else {
        return Ok(None);
    };
    let sha = v["sha"].as_str().unwrap_or("");
    if git::commit(&repo.root, sha)?.is_none() || !git::is_ancestor(&repo.root, sha, main)? {
        return Ok(None);
    }
    if let Some(seen) = verified
        && git::is_ancestor(&repo.root, sha, seen)?
    {
        return Ok(None);
    }
    Ok(v["why"].as_str().map(str::to_string))
}

fn kept(repo: &Repo, key: &str) -> Result<Option<String>> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, key)?.filter(|v| !v.is_empty()))
}

/// What main owes, read only. All empty for a project whose every gate is
/// full and that never landed anything without one.
pub fn state(repo: &Repo, cfg: &Config, main: &str) -> Result<State> {
    let on = cfg.get("gate_scope", "full") == "affected";
    let known = verified(repo, main)?;
    let due = asked(repo, main, known.as_deref())?;
    if !on && due.is_none() {
        // Every gate is full: the next landing proves main again.
        return Ok(State::default());
    }
    let Some(v) = known else {
        return Ok(State {
            owed: Some(due.unwrap_or_else(|| "main has no full run to build on yet".to_string())),
            ..State::default()
        });
    };
    let range = format!("{v}..{main}");
    let log = git::ok(
        &repo.root,
        &["log", "--first-parent", "--format=%H %ct", &range],
    )?;
    let pending: Vec<(String, i64)> = log
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter_map(|(s, t)| Some((s.to_string(), t.parse::<i64>().ok()? * 1000)))
        .collect();
    let most = cfg.num("full_run_landings")?;
    let hours = cfg.num("full_run_hours")?;
    let age = pending.last().map_or(0, |(_, at)| now_i64() - at);
    let owed = if pending.is_empty() {
        None
    } else if due.is_some() {
        due
    } else if pending.len() as u64 >= most {
        Some(format!(
            "{} commits landed on main since its last full run",
            pending.len()
        ))
    } else if age >= i64::try_from(hours).unwrap_or(0) * 3_600_000 {
        Some(format!("main's last full run is over {hours} h behind it"))
    } else {
        None
    };
    Ok(State {
        verified: Some(v),
        pending: pending.into_iter().map(|(s, _)| s).collect(),
        owed,
    })
}

/// Why nothing may be published now: a full run on main is owed. Once that
/// run has found main red, the fix must land, so nothing is held for it.
pub fn barrier(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    if let Some(why) = crate::revert::active(repo)? {
        return Ok(Some(why));
    }
    if mainred::current(repo)?.is_some() {
        return Ok(None);
    }
    let main = publish::main_sha(repo, cfg)?;
    if clear(repo, cfg, &main)? {
        return Ok(None);
    }
    Ok(state(repo, cfg, &main)?.owed.map(|why| held(&why)))
}

/// Whether `sha` is the merge of the bug a broken-environment hold lets
/// through: a full run cannot pass before it has landed, so it alone goes
/// past the barrier.
pub fn repairs(repo: &Repo, sha: &str) -> Result<bool> {
    if crate::revert::active(repo)?.is_some() {
        return Ok(false);
    }
    let Some(bug) = crate::envhold::machine(repo)?.filter(|b| !b.is_empty()) else {
        return Ok(false);
    };
    let text = git::ok(&repo.root, &["log", "-1", "--format=%B", sha])?;
    Ok(crate::proof::issue_id(&text).as_deref() == Some(bug.as_str()))
}

fn held(why: &str) -> String {
    format!("{why}: the full run on main goes first, and nothing is published until it has passed")
}

/// Moves the verified mark to `main` when a full gate already passed its
/// tree. The first mark needs a run of its own.
fn clear(repo: &Repo, cfg: &Config, main: &str) -> Result<bool> {
    let Some(v) = verified(repo, main)? else {
        return Ok(false);
    };
    if v == main {
        return Ok(true);
    }
    if !jobs::proven(repo, cfg, &mainred::tree_of(repo, main)?)? {
        return Ok(false);
    }
    mark(repo, main)?;
    Ok(true)
}

fn mark(repo: &Repo, main: &str) -> Result<()> {
    git::ok(
        &repo.root,
        &["update-ref", "-m", "aiq: full run passed", REF, main],
    )?;
    let c = db::open()?;
    c.execute(
        "DELETE FROM kv WHERE project = ?1 AND key = ?2",
        rusqlite::params![repo.project, RETRY],
    )
    .db()?;
    events::append(repo, None, "main", "verified", json!({"sha": main}))
}

/// Whether an integration pass has work here though nothing is in review.
pub fn wanted(repo: &Repo, cfg: &Config) -> Result<bool> {
    if crate::revert::active(repo)?.is_some() {
        return Ok(true);
    }
    let main = publish::main_sha(repo, cfg)?;
    Ok(!clear(repo, cfg, &main)? && state(repo, cfg, &main)?.owed.is_some())
}

/// Runs the full run main owes, under the gate lock. `Some(why)`: every
/// gate waits.
pub fn pass(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    if let Some(why) = crate::revert::resume(ait, repo, cfg)? {
        return Ok(Some(why));
    }
    let main = publish::main_sha(repo, cfg)?;
    if clear(repo, cfg, &main)? {
        return Ok(None);
    }
    let now = state(repo, cfg, &main)?;
    let Some(why) = now.owed else {
        return Ok(None);
    };
    // A red main, or a broken gate environment, has its own checks.
    let asked = mainred::current(repo)?.is_some() || crate::envhold::machine(repo)?.is_some();
    if mainred::check(ait, repo, cfg, &main)?.is_some() {
        return Ok(None);
    }
    // That check gated this very main in full just now.
    if asked && jobs::proven(repo, cfg, &mainred::tree_of(repo, &main)?)? {
        mark(repo, &main)?;
        return Ok(None);
    }
    let last: Value = kept(repo, RETRY)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .filter(|v: &Value| v["main"] == main.as_str())
        .unwrap_or(Value::Null);
    if last["next"].as_i64().is_some_and(|n| now_i64() < n) {
        return Ok(Some(held(last["why"].as_str().unwrap_or(&why))));
    }
    let red = match mainred::gate_main(repo, cfg, &main, true, &[])? {
        Err(wait) => return Ok(Some(held(&format!("{why}; {wait}")))),
        Ok(None) => {
            mark(repo, &main)?;
            return Ok(None);
        }
        Ok(Some(red)) => red,
    };
    let n = last["n"].as_i64().unwrap_or(0) + 1;
    let again = if let Some(what) = red.machine() {
        Some((
            format!(
                "main's full run hit machine trouble ({what}) and is tried again in {} min",
                RETRY_MS / 60_000
            ),
            RETRY_MS,
        ))
    } else if matches!(red.class, Class::Flake(..) | Class::Broken(_)) && n < FLAKY_RUNS {
        Some((
            "main's full run failed only on known-flaky tests and is run again".to_string(),
            0,
        ))
    } else {
        None
    };
    if let Some((why, wait)) = again {
        let c = db::open()?;
        let v = json!({"main": main, "n": n, "next": now_i64() + wait, "why": why});
        db::kv_set(&c, &repo.project, RETRY, &v.to_string())?;
        return Ok(Some(held(&why)));
    }
    if crate::revert::start(repo, cfg, &main, &now.pending, &red.tests)? {
        let wait = crate::revert::resume(ait, repo, cfg)?;
        // Taken back already: its gate was main's full run.
        clear(repo, cfg, &publish::main_sha(repo, cfg)?)?;
        return Ok(wait);
    }
    mainred::file(ait, repo, cfg, None, &main, &red.names())?;
    Ok(None)
}

/// For `aiq status` and the Gate page: null when the project owes nothing.
pub fn view(repo: &Repo, cfg: &Config) -> Result<Value> {
    let s = state(repo, cfg, &publish::main_sha(repo, cfg)?)?;
    if s.verified.is_none() && s.owed.is_none() {
        return Ok(Value::Null);
    }
    Ok(json!({"verified": s.verified, "pending": s.pending.len(), "owed": s.owed}))
}

/// [`view`] in words.
pub fn words(v: &Value) -> String {
    let n = v["pending"].as_u64().unwrap_or(0);
    let since = match v["verified"].as_str() {
        Some(s) if n == 0 => format!("main passed its full run ({})", crate::reconcile::short(s)),
        Some(s) => format!(
            "main's last full run is {n} commit(s) back ({})",
            crate::reconcile::short(s)
        ),
        None => "main has had no full run yet".to_string(),
    };
    match v["owed"].as_str() {
        Some(why) => format!("full run: due now: {why}"),
        None => format!("full run: {since}"),
    }
}
