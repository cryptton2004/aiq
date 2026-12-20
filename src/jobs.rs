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

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::gate;
use rusqlite::params;
use serde_json::{Value, json};
use std::process::{Command, Stdio};

/// A job left `running`: id, issue, pid, token, program.
type Running = (i64, Option<String>, Option<u32>, String, Option<String>);

pub enum Outcome {
    Green {
        passed: Vec<String>,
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

fn token() -> String {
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
    /// Run the gate even when a result for this tree is kept: what the
    /// cache says is what is in doubt (main proven afresh).
    pub fresh: bool,
}

/// The referee a gate result is earned under: a digest of the gate,
/// evidence check and holdout commands in force.
pub fn referee(cfg: &Config) -> String {
    let mut text = String::new();
    for k in ["gate", "evidence_check", "holdout"] {
        text.push_str(cfg.values.get(k).map_or("", String::as_str));
        text.push('\0');
    }
    crate::sha256::hex(text.as_bytes())
}

/// The gate result for `t.tree`: from the cache when it is green there with
/// every cited test passed (or red and not yet charged), else by running
/// the evidence check and the gate on `t.merge` in the gate worktree.
pub fn gate_tree(repo: &Repo, cfg: &Config, t: &Tree) -> Result<Outcome> {
    // A batch's events name no single issue; their data lists the members.
    let issue = (t.members.len() == 1).then_some(t.id);
    let c = db::open()?;
    // A result counts only under the referee it was earned under: the
    // gate, evidence and holdout commands (the dashboard may change them).
    let fair = referee(cfg);
    let mark = format!("gate_referee:{}", t.tree);
    let same = db::kv_get(&c, &repo.project, &mark)?.is_none_or(|r| r == fair);
    if let Some(g) = db::gate_get(&c, &repo.project, t.tree)?.filter(|_| same && !t.fresh) {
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
        {
            events::append(
                repo,
                issue,
                "gate",
                "cached",
                json!({"tree": t.tree, "merge": t.merge, "members": t.members}),
            )?;
            return Ok(Outcome::Green { passed: g.passed });
        }
        if g.result == "red" && !g.charged {
            // A cached red keeps no stop reason of its own: the line aiq
            // writes at the end of a hung gate's log says it hung.
            let log = std::path::Path::new(&g.log);
            let hung = g.code.is_none()
                && std::fs::read_to_string(log).is_ok_and(|l| l.contains(crate::gate::HUNG));
            return red(repo, cfg, t, g.code, hung, &g.failed, log);
        }
    }
    let place = crate::machines::place_gate(repo, cfg)?;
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
    let env = [
        ("GATE_CITED_TESTS", t.cited.join(" ")),
        ("AIQ_ISSUE", t.members.join(" ")),
        ("AIQ_BASE", t.main.to_string()),
        ("AIQ_TIP", t.tip.to_string()),
        ("AIQ_JOB_TOKEN", tok.clone()),
    ];
    if let Some(r) = step("evidence_check", &dir, &env, &mut |_| Ok(()))?
        && r.code != Some(0)
    {
        return Ok(Outcome::EvidenceFailed(format!(
            "{}'s evidence check failed ({}): {}",
            t.id,
            r.code
                .map(|c| format!("exit {c}"))
                .unwrap_or_else(|| "timed out".into()),
            crate::proc::tail(&r.log, 3)
        )));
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
            let _ = c.execute(
                "UPDATE jobs SET state = 'interrupted', ended = ?1 WHERE id = ?2",
                params![now_i64(), job],
            );
        }
    })?;
    let Some(mut ran) = ran else {
        return Err(
            crate::error::AiqError::config("no gate command is configured")
                .next("set `gate = <command>` in tools/aiq/default.cfg"),
        );
    };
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
    let green = ran.code == Some(0);
    let log = ran.log.to_string_lossy().to_string();
    db::write(&c, |c| {
        c.execute(
            "INSERT INTO gates(project, tree, base_main, members, result, passed_keys, failed_tests,
                               code, seconds, finished, log, charged)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)
             ON CONFLICT(project, tree) DO UPDATE SET base_main = excluded.base_main,
               members = excluded.members, result = excluded.result,
               passed_keys = excluded.passed_keys, failed_tests = excluded.failed_tests,
               code = excluded.code, seconds = excluded.seconds, finished = excluded.finished,
               log = excluded.log, charged = 0",
            params![
                repo.project,
                t.tree,
                t.main,
                db::json_list(t.members),
                if green { "green" } else { "red" },
                crate::passed::encode(c, &repo.project, &ran.passed)?,
                db::json_list(&ran.failed),
                ran.code,
                i64::try_from(ran.seconds).unwrap_or(0),
                now_i64(),
                log,
            ],
        )
        .db()?;
        db::kv_set(c, &repo.project, &mark, &fair)?;
        c.execute(
            "UPDATE jobs SET state = ?1, ended = ?2, log = ?3 WHERE id = ?4",
            params![if green { "ok" } else { "failed" }, now_i64(), log, job],
        )
        .db()?;
        Ok(())
    })?;
    let mut ev = json!({"tree": t.tree, "merge": t.merge, "members": t.members, "seconds": ran.seconds, "code": ran.code, "log": log, "job": job, "failed": ran.failed});
    if let Some(h) = holdout_seconds {
        ev["holdout_seconds"] = json!(h);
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
    let out = if green {
        crate::redgate::env_clear(repo, cfg)?;
        Outcome::Green { passed: ran.passed }
    } else {
        let o = red(repo, cfg, t, ran.code, ran.hung, &ran.failed, &ran.log)?;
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
    }
    Ok(out)
}

/// Whether the gate of `tree` ran on this PC (an agent's is named).
fn local_gate(repo: &Repo, tree: &str) -> Result<bool> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, &format!("gate_place:{tree}"))?.is_none_or(|m| m.is_empty()))
}

/// A red gate as integration reads it: the reason with the failing step and
/// its first error, and whose fault it was (`redgate`).
fn red(
    repo: &Repo,
    cfg: &Config,
    t: &Tree,
    code: Option<i32>,
    hung: bool,
    failed: &[String],
    log: &std::path::Path,
) -> Result<Outcome> {
    let minutes = cfg.num("gate_timeout_minutes")?;
    let results = log.parent().map(|d| d.join("results"));
    let strip = repo.gate_worktree(cfg).to_string_lossy().to_string();
    let diag = crate::redgate::diagnose(log, results.as_deref(), &strip);
    let flaky = crate::measures::flaky_tests(&repo.project)?;
    let hung = hung && code.is_none();
    let mut class = if hung {
        crate::redgate::Class::Hung
    } else {
        let words = crate::redwords::configured(&cfg.get("environment_words", ""));
        let reported = crate::diagnose::reported(results.as_deref());
        crate::redgate::classify_with(
            &diag,
            failed,
            &flaky,
            code.is_none(),
            &words,
            reported.as_deref(),
        )
    };
    let changed = changed_paths(repo, t);
    // The failure names a file this change touched (a test whose input is
    // the whole tree, 2026-12-07): the branch's, never a flake.
    let named = crate::redgate::names_changed(&diag.evidence, &changed);
    if matches!(class, crate::redgate::Class::Flake(..)) && named.is_some() {
        class = crate::redgate::Class::Branch;
    }
    if let Some(b) = crate::broken::class(repo, cfg, t, failed, named.is_some(), &class)? {
        class = b;
    }
    // The gate ran through a memory peak on this PC: the machine's, once
    // per tip (crate::gatemem::machine_red).
    if class == crate::redgate::Class::Branch
        && named.is_none()
        && t.members.len() == 1
        && local_gate(repo, t.tree)?
        && let Some(why) = crate::gatemem::machine_red(
            repo,
            t.id,
            t.tip,
            t.tree,
            failed,
            crate::gatemem::floor_mb(cfg)?,
            || passing_on_main(repo, cfg, failed, &changed),
        )?
    {
        class = crate::redgate::Class::Environment(why);
    }
    if class == crate::redgate::Class::Branch {
        if let Some(why) = crate::redgate::others(&diag, t.members) {
            class = crate::redgate::Class::Others(why);
        } else if named.is_none()
            && crate::redgate::suspect(
                failed,
                &passing_on_main(repo, cfg, failed, &changed)?,
                code.is_none(),
            )
        {
            class = crate::redgate::Class::Suspect(
                failed.to_vec(),
                crate::redgate::signature(&diag.errors),
            );
        } else if code.is_none() && failed.is_empty() && diag.step.is_none() {
            // Stopped at the time limit with nothing else wrong: slow, not
            // yet the branch's (gated once more, alone, before a charge).
            class = crate::redgate::Class::TimedOut(minutes);
        }
    }
    let head = if hung {
        let m = cfg.num("gate_hang_minutes")?;
        format!("the gate hung (no CPU use for {m} minutes) and aiq stopped it")
    } else {
        crate::redgate::red_text(&diag, code, failed, minutes)
    };
    let msg = format!(
        "{head}; main is unchanged; the gate's log is {}",
        log.display()
    );
    Ok(Outcome::Red {
        msg,
        diag,
        class,
        failed: failed.to_vec(),
        explained: named.is_some(),
    })
}

/// The paths the gated change touches (main to the merged tree).
fn changed_paths(repo: &Repo, t: &Tree) -> Vec<String> {
    let range = format!("{}..{}", t.main, t.merge);
    crate::git::run(
        &repo.root,
        &["diff", "--name-only", "-z", "--no-renames", &range],
    )
    .ok()
    .filter(|r| r.ok)
    .map(|r| crate::git::split_z(&r.stdout))
    .unwrap_or_default()
}

/// Of the `failed` tests, those that passed on one of main's last
/// `flaky_main_gates` green gates and that name no file the gated change
/// touches (`changed`).
fn passing_on_main(
    repo: &Repo,
    cfg: &Config,
    failed: &[String],
    changed: &[String],
) -> Result<Vec<String>> {
    let gates = cfg.num("flaky_main_gates")?;
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT passed_keys FROM gates WHERE project = ?1 AND result = 'green'
             ORDER BY finished DESC LIMIT ?2",
        )
        .db()?;
    let passed: Vec<String> = st
        .query_map(params![repo.project, gates as i64], |r| {
            r.get::<_, String>(0)
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?
        .iter()
        .map(|p| crate::passed::decode(&c, &repo.project, p))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    Ok(failed
        .iter()
        .filter(|f| passed.contains(f) && !crate::mainred::touches(f, changed))
        .cloned()
        .collect())
}

/// Records that the red gate of `tree` was written to ait as a refusal.
pub fn charged(repo: &Repo, tree: &str) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE gates SET charged = 1 WHERE project = ?1 AND tree = ?2",
        params![repo.project, tree],
    )
    .db()?;
    Ok(())
}

/// After a crash: jobs this project left `running` become `interrupted`, and
/// a gate process one of them left behind is stopped. The caller holds the
/// gate lock, so no live aiq owns those jobs.
pub fn recover(repo: &Repo) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare("SELECT id, issue, pid, token, program FROM jobs WHERE project = ?1 AND kind = 'gate' AND state = 'running'")
        .db()?;
    let rows: Vec<Running> = st
        .query_map(params![repo.project], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    drop(st);
    let mut out = Vec::new();
    for (id, issue, pid, tok, program) in rows {
        let stopped = pid.is_some_and(|p| stop_orphan(p, &tok, program.as_deref().unwrap_or("")));
        c.execute(
            "UPDATE jobs SET state = 'interrupted', ended = ?1 WHERE id = ?2 AND state = 'running'",
            params![now_i64(), id],
        )
        .db()?;
        events::append(
            repo,
            issue.as_deref(),
            "job",
            "interrupted",
            json!({"job": id, "pid": pid, "stopped": stopped}),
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

/// Like [`is_ours`], but on Windows any live process with that pid counts
/// (the image name check can miss, and a wrong "yes" here only makes an
/// update wait).
pub fn may_be_ours(pid: u32, token: &str, program: &str) -> bool {
    if !cfg!(windows) {
        return is_ours(pid, token, program);
    }
    // Bounded; an unreadable list counts as running, so an update waits.
    crate::alive::list(true).is_none_or(|procs| procs.iter().any(|(p, _)| *p == pid))
}

/// Stops `pid` and its children if it is still the job's process
/// ([`is_ours`]). Anything else is left alone.
pub fn stop_orphan(pid: u32, token: &str, program: &str) -> bool {
    if !is_ours(pid, token, program) {
        return false;
    }
    let mut c = if cfg!(windows) {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        c
    } else {
        let mut c = Command::new("kill");
        c.args(["-KILL", &pid.to_string()]);
        c
    };
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c.status().is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use crate::config::Config;

    #[test]
    fn a_gate_result_belongs_to_its_referee() {
        let a = Config::from_text("gate = sh gate.sh\n").unwrap();
        let b = Config::from_text("gate = sh gate.sh --quick\n").unwrap();
        let c = Config::from_text("gate = sh gate.sh\nholdout = sh h.sh\n").unwrap();
        let d = Config::from_text("gate = sh gate.sh\nworkers = 4\n").unwrap();
        assert_ne!(super::referee(&a), super::referee(&b));
        assert_ne!(super::referee(&a), super::referee(&c));
        assert_eq!(super::referee(&a), super::referee(&d));
    }
}
