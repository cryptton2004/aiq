//! Land now: the owner lands one reviewed issue without its gate, for a
//! hotfix that cannot wait (`aiq land-now`, a button on the Gate page). Its
//! reviews and proof must hold as for any landing. One merge is made, the
//! project's quick check (`pregate`) runs on it, and exactly that merge is
//! published, or nothing. It is recorded as landed without a gate, and
//! main's full run is owed at once.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::integrate::{self, Prep};
use crate::output::{Output, line};
use crate::publish::{self, Verdict};
use crate::reconcile::{self, short};
use crate::{batch, gate, git, glob, landed, proc, protected, queue};
use serde_json::{Value, json};
use std::time::Duration;

fn refused(id: &str, why: impl std::fmt::Display) -> AiqError {
    AiqError::new("REFUSED", format!("{id} cannot land now: {why}"))
        .next(format!("aiq gate-next {id} gates it before the others"))
}

/// Why the row `r` keeps `id` from landing; the issue it is built on lands
/// first.
fn turned_down(id: &str, r: &Value) -> AiqError {
    let e = refused(
        id,
        r["reason"].as_str().or(r["state"].as_str()).unwrap_or(""),
    );
    match r["waits_for"].as_str() {
        Some(x) => e.next(format!("aiq land-now {x}")),
        None => e,
    }
}

/// Lands `id` now or says why not; nothing is left half done.
pub fn land(repo: &Repo, cfg: &Config, id: &str) -> Result<Value> {
    if std::env::var("AIQ_JOB_TOKEN").is_ok_and(|v| !v.is_empty()) {
        return Err(AiqError::new(
            "REFUSED",
            "aiq land-now is the owner's: a worker never lands work without a gate",
        ));
    }
    let _one = queue::file_lock(repo, "land-now.lock", "another landing without a gate runs")?;
    let ait = Ait::new(repo, cfg)?;
    clear_way(repo, id)?;
    // Landing it is the owner's word on its protected paths too, this once.
    let branch = format!("refs/heads/{}", reconcile::task_branch(cfg, id));
    let hits = match git::commit(&repo.root, &branch)? {
        Some(tip) => {
            checkers(repo, cfg, id, &tip)?;
            protected::hits(repo, cfg, id, &tip)?
        }
        None => Vec::new(),
    };
    let key = format!("allow:{id}");
    let c = db::open()?;
    let before = db::kv_get(&c, &repo.project, &key)?;
    if !hits.is_empty() {
        protected::allow(repo, cfg, id)?;
    }
    let done = checked(&ait, repo, cfg, id, &hits);
    if done.is_err() && !hits.is_empty() {
        let c = db::open()?;
        match before {
            Some(v) => db::kv_set(&c, &repo.project, &key, &v)?,
            None => {
                c.execute(
                    "DELETE FROM kv WHERE project = ?1 AND key = ?2",
                    rusqlite::params![repo.project, key],
                )
                .db()?;
            }
        }
    }
    done
}

/// Nothing that must go first waits for main.
fn clear_way(repo: &Repo, id: &str) -> Result<()> {
    if let Some(why) = crate::revert::active(repo)? {
        return Err(refused(id, why));
    }
    let n = queue::list(repo)?.len();
    if n > 0 {
        let why = format!("{n} commit(s) wait in the publish queue and go first (aiq status)");
        return Err(refused(id, why));
    }
    Ok(())
}

/// A change to what checks the others never lands unchecked.
fn checkers(repo: &Repo, cfg: &Config, id: &str, tip: &str) -> Result<()> {
    let mut globs = vec!["tools/aiq/*.cfg".to_string()];
    for k in protected::referee_keys(cfg) {
        globs.extend(protected::named(cfg, &k, &repo.root).inside);
    }
    let [from, to] = protected::sides(repo, cfg, id, tip)?;
    let r = git::ok(
        &repo.root,
        &["diff", "--name-only", "--no-renames", &from, &to, "--"],
    )?;
    match r
        .lines()
        .find(|p| globs.iter().any(|g| glob::matches(g, p)))
    {
        Some(p) => Err(refused(
            id,
            format!("it changes {p}, which checks every other change"),
        )),
        None => Ok(()),
    }
}

fn checked(ait: &Ait, repo: &Repo, cfg: &Config, id: &str, hits: &[String]) -> Result<Value> {
    let queued = reconcile::queued_ids(repo, cfg)?;
    let m = match integrate::prepare(ait, repo, cfg, id, &queued)? {
        Prep::Ready(m) => std::rc::Rc::new(m),
        Prep::Row(r) => return Err(turned_down(id, &r)),
    };
    let main = publish::main_sha(repo, cfg)?;
    if let Some(r) = crate::stack::missing(ait, repo, &m, &main)? {
        return Err(turned_down(id, &r));
    }
    if let gate::Candidate::Conflict(p) = gate::candidate(&repo.root, &main, &m.auth.tip)? {
        let why = format!("it conflicts with main in {}", p.join(", "));
        return Err(refused(id, why));
    }
    let mut rows = Vec::new();
    let links = batch::build(
        ait,
        repo,
        cfg,
        &main,
        std::slice::from_ref(&m),
        1,
        &mut rows,
    )?;
    let Some(link) = links.first() else {
        let why = rows.first().and_then(|r| r["reason"].as_str());
        return Err(refused(id, why.unwrap_or("it has nothing to merge")));
    };
    let merge = link.merge.as_str();
    // Before the check as well: it may take minutes for nothing.
    can_publish(repo, cfg, id, &main, merge)?;
    let check = quick_check(repo, cfg, id, &main, &m, merge)?;
    {
        let held = landed::lock_wait(repo, Duration::from_secs(10))?;
        clear_way(repo, id)?;
        // What was reviewed and proven may have changed during the check.
        crate::memo::forget();
        match integrate::authority(ait, repo, cfg, id)? {
            Ok(a) if a.sub == m.auth.sub && a.tip == m.auth.tip => {}
            Ok(_) => return Err(refused(id, "it was submitted again meanwhile")),
            Err(why) => return Err(refused(id, why)),
        }
        can_publish(repo, cfg, id, &main, merge)?;
        crate::fullrun::base(repo, cfg, &main)?;
        crate::fullrun::due(repo, merge, &format!("{id} landed without a gate"))?;
        if let Err(v) = landed::publish_one(repo, cfg, &held, merge, "land-now")? {
            return Err(refused(id, words(&v)));
        }
        let data = json!({"merge": merge, "check": check, "protected": hits,
            "reason": format!("landed {id} without a gate")});
        events::append(repo, Some(id), "owner", "landed-without-gate", data)?;
    }
    let after = ait
        .note(
            id,
            &format!(
                "landed without gate by the owner as {} ({check}); main's full run follows",
                short(merge)
            ),
        )
        .and_then(|_| reconcile::complete(ait, repo, cfg, id, merge));
    let mut out = json!({"issue": id, "state": "published", "merge": merge, "check": check,
        "protected": hits});
    if let Err(e) = after {
        // It is on main; the next tick closes it from its merge.
        out["closing"] = json!(e.message);
    }
    Ok(out)
}

fn words(v: &Verdict) -> String {
    match v {
        Verdict::Held { paths, reason } if paths.is_empty() => reason.clone(),
        Verdict::Held { paths, reason } => format!("{reason}: {}", paths.join(", ")),
        Verdict::Stale { .. } => "main moved meanwhile; try again".to_string(),
        Verdict::Done | Verdict::Ready => "it is on main already".to_string(),
    }
}

/// Publishing `merge` would go through this moment, from `main`.
fn can_publish(repo: &Repo, cfg: &Config, id: &str, main: &str, merge: &str) -> Result<()> {
    let c = publish::check(repo, cfg, merge)?;
    if c.main != main {
        return Err(refused(id, "main moved meanwhile; try again"));
    }
    match c.verdict {
        Verdict::Ready => Ok(()),
        v => Err(refused(id, words(&v))),
    }
}

/// `pregate` on the very merge that lands, in a worktree of its own (a
/// gate may be using the gate's). Says what was checked.
fn quick_check(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    main: &str,
    m: &integrate::Member,
    merge: &str,
) -> Result<String> {
    let Some(line_) = cfg.values.get("pregate").filter(|l| !l.trim().is_empty()) else {
        return Ok("no quick check: pregate is not set".to_string());
    };
    let words = proc::split(line_)?;
    let dir = gate::run_dir(repo, &format!("{id}-land-now"))?;
    let wt = repo.worktrees_dir(cfg).join(format!("land-now-{id}"));
    let w = wt.to_string_lossy().to_string();
    crate::lease::free(&wt)?;
    let gone = || {
        let _ = git::run(&repo.root, &["worktree", "remove", "--force", &w]);
        let _ = git::run(&repo.root, &["worktree", "prune"]);
    };
    gone();
    git::ok(
        &repo.root,
        &["worktree", "add", "-q", "-f", "--detach", &w, merge],
    )?;
    let log = dir.join("check.log");
    let limit = cfg
        .num("pregate_minutes")?
        .saturating_mul(crate::worker::minute_ms());
    let ran = proc::cpu::gate(&words, &wt, &cfg.get("worker_env_drop", "")).and_then(|mut c| {
        c.env("GATE_RESULTS_DIR", dir.join("results"))
            .env("GATE_CITED_TESTS", crate::proof::cited_env(&m.cited))
            .env("AIQ_ISSUE", id)
            .env("AIQ_BASE", main)
            .env("AIQ_TIP", &m.auth.tip);
        if let Some(a) = crate::ait::program(repo, cfg) {
            c.env("AIT_EXE", a);
        }
        crate::lease::run(
            c,
            &wt,
            &log,
            Duration::from_millis(limit),
            None,
            &mut |_| Ok(()),
            &mut || (),
        )
    });
    gone();
    match ran?.code {
        Some(0) => Ok("the quick check passed".to_string()),
        code => Err(AiqError::new(
            "CHECK_FAILED",
            format!(
                "{id} did not land: its quick check {}; the log is {}: {}",
                code.map_or("ran out of time".to_string(), |c| format!(
                    "failed (exit {c})"
                )),
                log.display(),
                line(&proc::tail(&log, 3), 400)
            ),
        )
        .next("fix it, or let it take its ordinary gate")),
    }
}

pub fn cmd(repo: &Repo, cfg: &Config, id: &str) -> Result<Output> {
    let v = land(repo, cfg, id)?;
    let mut text = format!(
        "{id} is on {} without a gate ({}); main's full run comes next",
        cfg.main_branch,
        v["check"].as_str().unwrap_or("")
    );
    if v["protected"].as_array().is_some_and(|p| !p.is_empty()) {
        text.push_str("\nIt changed protected paths; landing it allowed them this once.");
    }
    if let Some(e) = v["closing"].as_str() {
        text.push_str(&format!("\nThe next tick closes it: {e}"));
    }
    text.push_str("\nNEXT: aiq status");
    Ok(Output::new(v, text))
}

/// kv `{state, text, at}`: what the button's last landing of an issue did.
fn key(id: &str) -> String {
    format!("land_now:{id}")
}

fn said(repo: &Repo, id: &str, state: &str, text: &str) -> Result<()> {
    let c = db::open()?;
    let v = json!({"state": state, "text": text, "at": now_i64()});
    db::kv_set(&c, &repo.project, &key(id), &v.to_string())
}

/// The button: checked at once for what refuses it, then landed beside the
/// page, which shows how it went ([`shown`]). Never over the LAN.
pub fn begin(repo: &Repo, cfg: &Config, id: &str, lan: bool) -> Result<Value> {
    if lan {
        return Err(AiqError::new(
            "REFUSED",
            "landing without a gate is done on this PC's own dashboard, never over the LAN",
        ));
    }
    clear_way(repo, id)?;
    said(repo, id, "running", "landing now")?;
    let (r, c, i) = (repo.clone(), cfg.clone(), id.to_string());
    std::thread::spawn(move || {
        let _ = match land(&r, &c, &i) {
            Ok(_) => said(&r, &i, "done", "landed without a gate"),
            Err(e) => said(&r, &i, "refused", &e.message),
        };
    });
    Ok(json!({"issue": id, "state": "landing"}))
}

/// What the page says about `id`'s last landing by button, for an hour.
pub fn shown(repo: &Repo, id: &str) -> Result<Option<(bool, String)>> {
    let c = db::open()?;
    let v: Value = db::kv_get(&c, &repo.project, &key(id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    let fresh = v["at"]
        .as_i64()
        .is_some_and(|at| now_i64() - at < 3_600_000);
    Ok(fresh.then(|| {
        (
            v["state"] == "running",
            v["text"].as_str().unwrap_or("").to_string(),
        )
    }))
}
