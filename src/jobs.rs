//! Gate runs as jobs, the tree-keyed gate cache, and recovery after a crash
//! (design §3, slice S3). A restart loses at most one gate:
//!
//! - killed during a gate: no `gates` row exists, so the next tick gates the
//!   tree again; the job left `running` becomes `interrupted`, and the gate
//!   process it left behind is stopped once it is proven to be that job's;
//! - killed after a green gate: the next tick finds the tree green in the
//!   cache and publishes without a gate;
//! - killed after a red gate, before the refusal was written: the cached red
//!   is charged then (`charged` makes sure it is charged once);
//! - killed after the publish: the `Issue-ID` merge on main is found and the
//!   issue is closed (reconcile).

pub mod end;
pub mod rerun;
pub use rerun::cleared;
mod runs;
pub use runs::{Scope, any_green, charged, earned_under, failed_of, forget, passed_for, proven};
pub mod scope;
mod verdict;

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::failcause::Cause;
use crate::gate;
use crate::referee;
use end::End;
use rusqlite::params;
use serde_json::{Value, json};

pub enum Outcome {
    Green {
        passed: Vec<String>,
        /// Tests that failed in this gate and passed when run again.
        flaky: Vec<String>,
    },
    Red {
        msg: String,
        /// The failing step and its first errors, and whose fault it was.
        diag: crate::redgate::Diagnosis,
        class: crate::redgate::Class,
        /// Every test the gate reported failing.
        failed: Vec<String>,
        /// The failure names a file the change touched: the branch's own,
        /// never evidence that main is red.
        explained: bool,
    },
    /// The project's evidence check failed before the gate.
    EvidenceFailed(String),
    /// Not run yet: this PC has no memory headroom for a gate (see
    /// [`crate::gatemem`]). Nothing is charged; the members wait.
    Waiting(String),
}

/// Test-only fault points (`AIQ_FAULT`): the process exits with code 9 at
/// that point, exactly as a crash or a kill would leave things.
pub fn fault(point: &str) {
    if std::env::var("AIQ_FAULT").ok().as_deref() == Some(point) {
        std::process::exit(9);
    }
}

/// Test-only failure points (`AIQ_FAULT_ERR`): at that point an error is
/// returned, as a failed git or disk call would return one.
pub fn fail(point: &str) -> crate::error::Result<()> {
    if std::env::var("AIQ_FAULT_ERR").ok().as_deref() == Some(point) {
        return Err(crate::error::AiqError::new(
            "IO_ERROR",
            format!("test failure at {point}"),
        ));
    }
    Ok(())
}

pub fn token() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{n:x}-{:x}", std::process::id())
}

pub struct Tree<'a> {
    /// The issue, or the batch's issues joined by `+`.
    pub id: &'a str,
    /// The issues whose merges make up the tree, oldest first.
    pub members: &'a [String],
    pub main: &'a str,
    pub tip: &'a str,
    pub tree: &'a str,
    pub merge: &'a str,
    pub cited: &'a [String],
    /// The proof asked for: a full request is met only by a full run.
    pub scope: Scope,
    /// Run the gate even when a result for this tree is kept: what the
    /// cache says is what is in doubt (main proven afresh).
    pub fresh: bool,
}

/// The gate result for `t.tree`: from the cache when it is green there with
/// every cited test passed (or red and not yet charged), else by running
/// the evidence check and the gate on `t.merge` in the gate worktree.
pub fn gate_tree(repo: &Repo, cfg: &Config, t: &Tree) -> Result<Outcome> {
    // A batch's events name no single issue; their data lists the members.
    let issue = (t.members.len() == 1).then_some(t.id);
    let c = db::open()?;
    // A result counts only under the referee it was earned under.
    let before = referee::seen(repo, cfg)?;
    let fair = before.digest.clone();
    let kept = if t.fresh {
        None
    } else {
        runs::cached(&c, repo, t, &fair)?
    };
    if let Some(g) = kept {
        // With `test_keys` set, reuse holds only for exact names (a pass of
        // one row is not another's): a miss runs the gate.
        let exact = crate::listkeys::command(cfg).is_some();
        if g.result == "green"
            && t.cited.iter().all(|k| {
                if exact {
                    crate::listkeys::holds(k, &g.passed)
                } else {
                    crate::proof::test_match(k, &g.passed) != crate::proof::TestMatch::Missing
                }
            })
            && referee::same_print(repo, cfg, t.tree)?
        {
            // The criteria may have changed since: their evidence is read
            // again, whoever passed the tests.
            if let Some(o) = evidence_again(repo, cfg, t)? {
                return Ok(o);
            }
            events::append(
                repo,
                issue,
                "gate",
                "cached",
                json!({"tree": t.tree, "merge": t.merge, "members": t.members}),
            )?;
            return Ok(Outcome::Green {
                passed: g.passed,
                flaky: Vec::new(),
            });
        }
        if g.result == "red" && !g.charged {
            // A cached red keeps no stop reason of its own: the line aiq
            // writes at the end of a hung gate's log says it hung.
            let log = std::path::Path::new(&g.log);
            let hung = g.code.is_none()
                && std::fs::read_to_string(log).is_ok_and(|l| l.contains(crate::gate::HUNG));
            return verdict::red(repo, cfg, t, g.code, hung, &g.failed, log);
        }
    }
    if t.scope == Scope::Full
        && let Some(why) = runs::partial_lately(repo, &fair)?
    {
        return Ok(Outcome::Waiting(why));
    }
    let place = crate::machines::place_gate(repo, cfg)?;
    if place.is_none()
        && let Some(why) = crate::lease::busy(&repo.gate_worktree(cfg))?
    {
        return Ok(Outcome::Waiting(why));
    }
    // A gate on this PC waits for memory headroom, before any lock is
    // taken, so publishing and other projects go on meanwhile. A gate on
    // an agent PC is not held by this PC's memory.
    let mut starting = None;
    if place.is_none() {
        match crate::gatemem::hold(repo, cfg)? {
            crate::gatemem::Room::Wait(why) => return Ok(Outcome::Waiting(why)),
            crate::gatemem::Room::Go(s) => starting = Some(s),
        }
    }
    {
        let c = db::open()?;
        // Where it ran, for a red read again from the cache: this PC's
        // samples say nothing about an agent's memory.
        let remote = place.as_deref().unwrap_or("");
        db::kv_set(&c, &repo.project, &format!("gate_place:{}", t.tree), remote)?;
    }
    // Another project's gate may hold a resource this one needs. The locks
    // stay here, on the host, wherever the gate runs.
    let _held = crate::share::gate_resources(cfg)?;
    let dir = gate::run_dir(repo, t.id)?;
    let wt = match &place {
        None => {
            let wt = gate::worktree(repo, cfg)?;
            gate::checkout(&wt, t.merge)?;
            wt
        }
        Some(_) => repo.gate_worktree(cfg),
    };
    let step = |key: &str,
                dir: &std::path::Path,
                env: &[(&str, String)],
                record: &mut dyn FnMut(u32) -> Result<()>|
     -> Result<Option<gate::Ran>> {
        match &place {
            None => gate::run(repo, cfg, key, &wt, dir, env, record),
            Some(m) => crate::relay::check(repo, cfg, m, key, t.merge, dir, env),
        }
    };
    let tok = token();
    let env = crate::gatewait::gate_env(t, &tok, starting.as_ref());
    // Main alone has no issue whose evidence could be checked.
    if !t.members.is_empty()
        && let Some(r) = step("evidence_check", &dir, &env, &mut |_| Ok(()))?
        && let Some(o) = no_evidence(t, &r)
    {
        return Ok(o);
    }
    let program = cfg
        .values
        .get("gate")
        .and_then(|l| crate::proc::split(l).ok())
        .and_then(|w| w.first().cloned())
        .unwrap_or_default();
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, data)
             VALUES (?1, 'gate', ?2, 'running', ?3, ?4, ?5, ?6)",
            params![
                repo.project,
                t.id,
                tok,
                program,
                now_i64(),
                json!({"tree": t.tree, "merge": t.merge, "members": t.members,
                   "machine": place})
                .to_string()
            ],
        )
        .db()?;
        Ok(c.last_insert_rowid())
    })?;
    if let Some(s) = starting.as_mut() {
        s.started(repo, true)?;
    }
    let mut record = |pid: u32| -> Result<()> {
        c.execute("UPDATE jobs SET pid = ?1 WHERE id = ?2", params![pid, job])
            .db()?;
        fault("in_gate");
        Ok(())
    };
    let ran = step("gate", &dir, &env, &mut record).inspect_err(|_| {
        // An agent that stopped answering mid-gate: this gate is over, and
        // the next tick gates the tree again.
        if place.is_some() {
            let why = "the machine that ran it stopped answering";
            let _ = end::end_on(&c, job, End::Interrupted(Cause::Machine, why));
        }
    })?;
    let Some(mut ran) = ran else {
        return Err(
            crate::error::AiqError::config("no gate command is configured")
                .next("set `gate = <command>` in tools/aiq/default.cfg"),
        );
    };
    // The failed tests again, before anything reads this run as red.
    let again = rerun::settle(repo, cfg, t, &tok, &dir, &mut ran, &mut |d, env| {
        step("recheck", d, env, &mut |_| Ok(()))
    })?;
    // Holdout checks (design §16, items 13 and 18): a command whose checks
    // workers never see, run after a green gate on the same tree.
    std::fs::create_dir_all(dir.join("holdout").join("results"))?;
    let mut holdout_seconds = None;
    if ran.code == Some(0)
        && let Some(h) = step("holdout", &dir.join("holdout"), &env, &mut |_| Ok(()))?
    {
        // Its time counts whether it passed or not; its tests are timed
        // under `holdout:`, as its failures are named.
        ran.seconds += h.seconds;
        holdout_seconds = Some(h.seconds);
        ran.times
            .extend(h.times.iter().map(|(k, s)| (format!("holdout:{k}"), *s)));
        if h.code != Some(0) {
            // A holdout aiq stopped (hung or out of time) keeps that reason.
            ran.code = h.code.map(|c| c.max(1));
            ran.hung = h.hung;
            ran.failed = if h.failed.is_empty() {
                vec!["holdout".to_string()]
            } else {
                h.failed.iter().map(|f| format!("holdout:{f}")).collect()
            };
            ran.log = h.log;
        }
    }
    let scope = runs::ran_scope(t.scope, &dir.join("results"), &tok, t.tree);
    let green = ran.code == Some(0);
    let earned = referee::earned(repo, cfg, &before, place.is_some())?;
    if green {
        referee::keep_print(repo, cfg, t.tree)?;
    }
    let log = ran.log.to_string_lossy().to_string();
    db::write(&c, |c| {
        runs::put(c, repo, t, &ran, scope, &earned, holdout_seconds.is_some())?;
        c.execute("UPDATE jobs SET log = ?1 WHERE id = ?2", params![log, job])
            .db()?;
        end::end_on(
            c,
            job,
            match ran.code {
                Some(0) => End::Ok,
                Some(_) => End::Failed(Cause::Red, "the gate is red"),
                None if ran.hung => End::Failed(Cause::Stalled, "the gate used no CPU"),
                None => End::Failed(Cause::Timeout, "the gate ran out of time"),
            },
        )
    })?;
    let mut ev = json!({"tree": t.tree, "merge": t.merge, "members": t.members, "seconds": ran.seconds, "code": ran.code, "log": log, "job": job, "failed": ran.failed, "scope": scope.word()});
    if let Some(h) = holdout_seconds {
        ev["holdout_seconds"] = json!(h);
    }
    if let Some(r) = &again {
        ev["rerun"] = r.clone();
        crate::flaky::rerun(repo, t.id, &cleared(Some(r)), "", job)?;
    }
    // Taken from the gate command alone, so a rerun's or a holdout's time
    // and log are never read as the gate's steps.
    crate::gate_steps::mark(&mut ev, &ran.steps);
    if let Some(m) = &place {
        ev["machine"] = json!(m);
    }
    if !ran.retried.is_empty() {
        ev["gate_flaky"] = json!(ran.retried.iter().take(50).collect::<Vec<_>>());
    }
    if !ran.times.is_empty() {
        let (total, slowest) = crate::gate_times::summary(&ran.times);
        ev["tests_timed"] = json!(ran.times.len());
        ev["test_seconds"] = json!(total);
        ev["slowest"] = slowest;
    }
    // The gate's result counts even if its memory record cannot be kept.
    if let Err(e) = crate::gatewait::mark(&mut ev, starting.as_ref(), ran.seconds, &ran.log) {
        ev["memory_error"] = json!(e.message);
    }
    let out = if green {
        // A run of some tests says nothing about what the others need.
        if scope == Scope::Full {
            crate::redgate::env_clear(repo, cfg)?;
        }
        Outcome::Green {
            passed: ran.passed,
            flaky: rerun::cleared(again.as_ref()),
        }
    } else {
        let o = verdict::red(repo, cfg, t, ran.code, ran.hung, &ran.failed, &ran.log)?;
        if let Outcome::Red { diag, class, .. } = &o {
            ev["step"] = json!(diag.step);
            ev["errors"] = json!(diag.errors);
            ev["class"] = json!(crate::redgate::class_name(class));
        }
        o
    };
    events::append(repo, issue, "gate", if green { "green" } else { "red" }, ev)?;
    if green {
        fault("after_gate");
        if t.scope == Scope::Full && scope != Scope::Full {
            return Ok(Outcome::Waiting(runs::partial(repo, &fair)?));
        }
    }
    Ok(out)
}

/// The refusal of a failed evidence check.
fn no_evidence(t: &Tree, r: &gate::Ran) -> Option<Outcome> {
    if r.code == Some(0) {
        return None;
    }
    let how = r
        .code
        .map_or_else(|| "timed out".into(), |c| format!("exit {c}"));
    Some(Outcome::EvidenceFailed(format!(
        "{}'s evidence check failed ({how}): {}",
        t.id,
        crate::proc::tail(&r.log, 3)
    )))
}

/// The evidence check of a green that is used again, on this PC.
fn evidence_again(repo: &Repo, cfg: &Config, t: &Tree) -> Result<Option<Outcome>> {
    if t.members.is_empty() || !cfg.values.contains_key("evidence_check") {
        return Ok(None);
    }
    if let Some(why) = crate::lease::busy(&repo.gate_worktree(cfg))? {
        return Ok(Some(Outcome::Waiting(why)));
    }
    let _held = crate::share::gate_resources(cfg)?;
    let wt = gate::worktree(repo, cfg)?;
    gate::checkout(&wt, t.merge)?;
    let dir = gate::run_dir(repo, t.id)?;
    let env = crate::gatewait::gate_env(t, &token(), None);
    let ran = gate::run(
        repo,
        cfg,
        "evidence_check",
        &wt,
        &dir,
        &env,
        &mut |_| Ok(()),
    )?;
    Ok(ran.and_then(|r| no_evidence(t, &r)))
}

/// After a crash: gate jobs this project left `running` become
/// `interrupted`, and what their gate left running is stopped where that is
/// certain (crate::lease; the gate worktree waits while it is not). The
/// caller holds the gate lock, so no live aiq owns those jobs.
pub fn recover(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare("SELECT id, issue, pid FROM jobs WHERE project = ?1 AND kind = 'gate' AND state = 'running'")
        .db()?;
    let rows: Vec<(i64, Option<String>, Option<u32>)> = st
        .query_map(params![repo.project], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    drop(st);
    let mut out = Vec::new();
    for (id, issue, pid) in rows {
        let (stopped, left) = crate::lease::clear(&repo.gate_worktree(cfg))?;
        end::end_on(
            &c,
            id,
            End::Interrupted(Cause::Machine, "the aiq that ran the gate is gone"),
        )?;
        events::append(
            repo,
            issue.as_deref(),
            "job",
            "interrupted",
            json!({"job": id, "pid": pid, "stopped": stopped, "left": left}),
        )?;
        out.push(json!({"job": id, "issue": issue, "state": "interrupted", "stopped": stopped}));
    }
    Ok(out)
}

/// True when `pid` is still the job's process: on Linux its environment
/// holds the job's token; on Windows its image is the job's program. A
/// reused pid is never taken for the job.
pub fn is_ours(pid: u32, token: &str, program: &str) -> bool {
    if cfg!(windows) {
        // A fresh, bounded list: an unreadable one is "not ours", so it
        // never leads to a kill (crate::alive).
        return crate::alive::list(false)
            .is_some_and(|procs| crate::alive::image_matches(&procs, pid, program));
    }
    let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    let want = format!("AIQ_JOB_TOKEN={token}");
    environ.split(|b| *b == 0).any(|e| e == want.as_bytes())
}
