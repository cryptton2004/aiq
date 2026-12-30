//! aiq runs `pregate` itself before a finished build goes to review: on its
//! tip merged with current main, in a process of its own (`aiq worker <job>`
//! on a build already ended), so the build's worker slot is free meanwhile.
//! Only a check that fails on the change and passes on main sends work back;
//! whatever aiq cannot pin on the change goes on, and the gate decides.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::output::Output;
use crate::{gate, git, proc, proof};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Checks that run at once on this PC, over all projects.
const AT_ONCE: i64 = 2;

fn command(cfg: &Config) -> Option<&String> {
    cfg.values
        .get("pregate")
        .filter(|c| cfg.on("pregate_run") && !c.trim().is_empty())
}

/// Whether aiq runs `pregate` for the builder.
pub fn on(cfg: &Config) -> bool {
    command(cfg).is_some()
}

/// The kept check of job data `d`, when it is of this tip and command.
fn of<'a>(cfg: &Config, d: &'a Value, tip: &str) -> Option<&'a Value> {
    let p = &d["precheck"];
    (p["tip"] == tip && command(cfg).is_some_and(|l| p["line"] == l.as_str())).then_some(p)
}

/// Why a finished build goes back: its check failed on the change.
pub fn refusal(cfg: &Config, d: &Value, tip: &str) -> Option<String> {
    of(cfg, d, tip)
        .filter(|p| p["result"] == "change fails")
        .and_then(|p| p["why"].as_str())
        .map(str::to_string)
}

/// Starts the check of a finished build, or looks at it: a `held` row while
/// it waits or runs, `None` when the build may go on.
pub fn hold(
    repo: &Repo,
    cfg: &Config,
    job: i64,
    id: &str,
    d: &Value,
    tip: &str,
    show: &Value,
) -> Result<Option<Value>> {
    let Some(line) = command(cfg) else {
        return Ok(None);
    };
    let row = |why: String| {
        Ok(Some(
            json!({"issue": id, "job": job, "state": "held", "sha": tip, "reason": why}),
        ))
    };
    let mut p = match of(cfg, d, tip) {
        Some(p) => p.clone(),
        None => match earlier(repo, job, id, line, tip)? {
            // The same commit was checked for an earlier build of it.
            Some(p) => {
                keep(job, &p)?;
                if p["result"] == "change fails" {
                    return row("the same commit failed its pre-queue check before".into());
                }
                p
            }
            None => new(repo, cfg, id, line, tip, show)?,
        },
    };
    if p["state"] == "done" {
        return Ok(None);
    }
    let minute = i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000);
    let end = p["asked"].as_i64().unwrap_or(0) + p["minutes"].as_i64().unwrap_or(20) * minute;
    if p["state"] == "waiting" {
        if let Some(why) = crate::health::paused(&repo.project, "pregate", line)? {
            return give_up(repo, job, id, p, &format!("{NOT_RUN}{why}"));
        }
        if now_i64() > end {
            return give_up(repo, job, id, p, NO_SLOT);
        }
        if busy()? >= AT_ONCE {
            keep(job, &p)?;
            return row(format!(
                "its pre-queue check waits: {AT_ONCE} run on this PC already"
            ));
        }
        let token = crate::jobs::token();
        p["state"] = json!("running");
        p["token"] = json!(token);
        p["started"] = json!(now_i64());
        keep(job, &p)?;
        let started = Command::new(std::env::current_exe()?)
            .args(["worker", &job.to_string()])
            .env("AIQ_JOB_TOKEN", &token)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Err(e) = started {
            return give_up(repo, job, id, p, &format!("it could not start: {e}"));
        }
        return row("its pre-queue check runs".to_string());
    }
    // Running: over when its process is gone or its time is up. One that has
    // not written its pid yet gets a minute.
    let token = p["token"].as_str().unwrap_or("");
    let alive = match p["pid"].as_u64().and_then(|n| u32::try_from(n).ok()) {
        Some(pid) => crate::jobs::is_ours(pid, token, &program()),
        None => now_i64() < p["started"].as_i64().unwrap_or(0) + 60_000,
    };
    if !alive || now_i64() > end + 2 * minute {
        // What it left running is stopped, or the next check there waits.
        let wt = PathBuf::from(p["worktree"].as_str().unwrap_or(""));
        crate::lease::busy(&wt)?;
        return give_up(repo, job, id, p, LOST);
    }
    row("its pre-queue check runs".to_string())
}

fn program() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// The reason a check that ran out of its time gives, before any detail.
pub(super) const LATE: &str = "it ran out of time";
/// The reason of one that never got a slot.
pub(super) const NO_SLOT: &str = "no check slot came free in time";
/// The reason of one whose process is gone.
pub const LOST: &str = "it stopped without a result";
/// How the reason of one aiq did not start begins.
pub(super) const NOT_RUN: &str = "not run: ";

/// Ends a check aiq gave up on, unless it finished in the meantime: then
/// the next tick reads its result.
fn give_up(repo: &Repo, job: i64, id: &str, mut p: Value, why: &str) -> Result<Option<Value>> {
    if finish(&repo.project, job, id, &mut p, "undecided", why)? {
        return Ok(None);
    }
    Ok(Some(
        json!({"issue": id, "job": job, "state": "held", "sha": p["tip"],
        "reason": "its pre-queue check just ended"}),
    ))
}

fn keep(job: i64, p: &Value) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.precheck', json(?1)) WHERE id = ?2",
        params![p.to_string(), job],
    )
    .db()?;
    Ok(())
}

/// Checks running now in any project, on this PC.
fn busy() -> Result<i64> {
    let c = db::open()?;
    c.query_row(
        "SELECT COUNT(*) FROM jobs WHERE kind IN ('build', 'refine') AND state = 'exited'
         AND json_extract(data, '$.precheck.state') = 'running'",
        [],
        |r| r.get(0),
    )
    .db()
}

/// The finished check of an earlier build of `id` on this very commit.
fn earlier(repo: &Repo, job: i64, id: &str, line: &str, tip: &str) -> Result<Option<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT json_extract(data, '$.precheck') FROM jobs
             WHERE project = ?1 AND kind IN ('build', 'refine') AND issue = ?2 AND id != ?3
             AND json_extract(data, '$.precheck.tip') = ?4
             AND json_extract(data, '$.precheck.line') = ?5
             AND json_extract(data, '$.precheck.result') IN ('passed', 'change fails')
             ORDER BY id DESC LIMIT 1",
        )
        .db()?;
    let found: Vec<String> = st
        .query_map(params![repo.project, id, job, tip, line], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    Ok(found.first().and_then(|v| serde_json::from_str(v).ok()))
}

fn new(repo: &Repo, cfg: &Config, id: &str, line: &str, tip: &str, show: &Value) -> Result<Value> {
    let below = crate::stack::below(repo, id, &repo.main_ref(cfg), tip)?;
    let runs = cfg.num("burn_in")?;
    let burn = match cfg.values.get("recheck") {
        Some(l) if runs > 0 => json!({"words": proc::split(l)?, "runs": runs}),
        _ => Value::Null,
    };
    Ok(json!({
        "state": "waiting", "asked": now_i64(), "tip": tip, "line": line,
        "words": proc::split(line)?, "burn": burn, "issue": id,
        "recheck": cfg.values.get("recheck").map(|l| proc::split(l)).transpose()?,
        "minutes": cfg.num("pregate_minutes")?,
        "root": repo.root.to_string_lossy(),
        "main": repo.main_ref(cfg),
        "below": crate::stack::shas(&below),
        "worktree": repo.worktrees_dir(cfg).join(format!("recheck-{id}")).to_string_lossy(),
        "runs": gate::run_dir(repo, &format!("{id}-prequeue"))?.to_string_lossy(),
        "cited": proof::cited_tests(&crate::integrate::criteria(show)),
        "environment_words": cfg.get("environment_words", ""),
        "ait": crate::ait::program(repo, cfg).map(|p| p.to_string_lossy().to_string()),
    }))
}

/// Writes a check's result once; false when it had one already.
fn finish(
    project: &str,
    job: i64,
    id: &str,
    p: &mut Value,
    result: &str,
    why: &str,
) -> Result<bool> {
    p["state"] = json!("done");
    p["result"] = json!(result);
    p["why"] = json!(why);
    p["ended"] = json!(now_i64());
    let n = db::open()?
        .execute(
            "UPDATE jobs SET data = json_set(data, '$.precheck', json(?1)) WHERE id = ?2
             AND COALESCE(json_extract(data, '$.precheck.state'), '') != 'done'",
            params![p.to_string(), job],
        )
        .db()?;
    if n == 0 {
        return Ok(false);
    }
    let data =
        json!({"job": job, "result": result, "reason": why, "tip": p["tip"], "log": p["log"]});
    events::append_for(project, Some(id), "build", "prechecked", data)?;
    let ran = match result {
        "undecided" if why.starts_with(LATE) => Some(crate::health::Ran::TimedOut),
        // In time, whatever it said.
        "passed" | "change fails" => Some(crate::health::Ran::Ok),
        _ => None,
    };
    if let (Some(ran), Some(line)) = (ran, p["line"].as_str()) {
        crate::health::note(project, "pregate", line, id, &ran)?;
    }
    Ok(true)
}

/// `aiq worker <job>` on a build (or refine job) that has ended and whose check is due.
pub fn worker(project: &str, job: i64, data: &str, token: &str) -> Result<Output> {
    let d: Value = serde_json::from_str(data).unwrap_or(Value::Null);
    let mut p = d["precheck"].clone();
    if p["state"] != "running" || !p["pid"].is_null() {
        return Err(AiqError::new(
            "REFUSED",
            format!("job {job} has no check to run"),
        ));
    }
    if p["token"].as_str() != Some(token) {
        return Err(crate::worker::not_its_worker(job));
    }
    p["pid"] = json!(std::process::id());
    keep(job, &p)?;
    crate::jobs::fault("in_check");
    let wt = PathBuf::from(p["worktree"].as_str().unwrap_or(""));
    let root = PathBuf::from(p["root"].as_str().unwrap_or("."));
    let (result, why) = check(project, &mut p, &d["cpu"], &root, &wt)
        .unwrap_or_else(|e| ("undecided", format!("it could not run: {}", e.message)));
    let w = wt.to_string_lossy().to_string();
    let _ = git::run(&root, &["worktree", "remove", "--force", &w]);
    let _ = git::run(&root, &["worktree", "prune"]);
    let id = p["issue"].as_str().unwrap_or("").to_string();
    finish(project, job, &id, &mut p, result, &why)?;
    Ok(Output::new(
        json!({"job": job, "result": result, "why": why}),
        format!("job {job}: pre-queue check {result}: {why}"),
    ))
}

/// One run of a check command: how it ended and the tests it reported.
struct Ran {
    code: Option<i32>,
    log: PathBuf,
    results: PathBuf,
    passed: Vec<String>,
    failed: Vec<String>,
}

struct Place<'a> {
    p: &'a Value,
    cpu: &'a Value,
    wt: &'a Path,
    main: String,
    until: Instant,
}

impl Place<'_> {
    /// Runs `words` in the worktree within the check's remaining time.
    fn run(&self, words: &Value, name: &str, cited: &[String]) -> Result<Ran> {
        let words: Vec<String> = words
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect();
        let dir = PathBuf::from(self.p["runs"].as_str().unwrap_or(".")).join(name);
        let results = dir.join("results");
        std::fs::create_dir_all(&results)?;
        let mut c = proc::cpu::worker(&words, self.wt, self.cpu)?;
        c.env("GATE_RESULTS_DIR", &results)
            .env("GATE_CITED_TESTS", crate::proof::cited_env(cited))
            .env("AIQ_ISSUE", self.p["issue"].as_str().unwrap_or(""))
            .env("AIQ_BASE", &self.main)
            .env("AIQ_TIP", self.p["tip"].as_str().unwrap_or(""));
        if let Some(a) = self.p["ait"].as_str() {
            c.env("AIT_EXE", a);
        }
        let log = dir.join("check.log");
        let left = self.until.saturating_duration_since(Instant::now());
        let ended = crate::lease::run(c, self.wt, &log, left, None, &mut |_| Ok(()), &mut || ())?;
        let (passed, failed, _, _) = gate::results(&results);
        Ok(Ran {
            code: ended.code,
            log,
            results,
            passed,
            failed,
        })
    }
}

fn check(
    project: &str,
    p: &mut Value,
    cpu: &Value,
    root: &Path,
    wt: &Path,
) -> Result<(&'static str, String)> {
    let tip = p["tip"].as_str().unwrap_or("").to_string();
    let Some(main) = git::commit(root, p["main"].as_str().unwrap_or(""))? else {
        return Ok(("undecided", "main was not found".into()));
    };
    // Main with what the change is built on: only its own work is judged.
    let below: Vec<String> = serde_json::from_value(p["below"].clone()).unwrap_or_default();
    let on: Vec<String> = std::iter::once(main).chain(below).collect();
    let Some(main) = crate::own::merged(root, &on)? else {
        return Ok((
            "undecided",
            "what it is built on conflicts with main".into(),
        ));
    };
    let gate::Candidate::Tree(tree) = gate::candidate(root, &main, &tip)? else {
        return Ok(("undecided", "it conflicts with main".into()));
    };
    let merged = gate::commit(root, &tree, &main, &tip, ["Check", "aiq", "pre-queue"])?;
    p["base"] = json!(main);
    crate::lease::free(wt)?;
    let w = wt.to_string_lossy().to_string();
    let _ = git::run(root, &["worktree", "remove", "--force", &w]);
    git::ok(
        root,
        &["worktree", "add", "-q", "-f", "--detach", &w, &merged],
    )?;
    // Waiting for a slot counts too: one limit from the asking on.
    let minute = i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000);
    let left =
        p["asked"].as_i64().unwrap_or(0) + p["minutes"].as_i64().unwrap_or(20) * minute - now_i64();
    let place = Place {
        p: &p.clone(),
        cpu,
        wt,
        main: main.clone(),
        until: Instant::now() + Duration::from_millis(u64::try_from(left).unwrap_or(0)),
    };
    let cited: Vec<String> = p["cited"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    let ran = place.run(&p["words"], "pregate", &cited)?;
    p["log"] = json!(ran.log.to_string_lossy());
    match ran.code {
        Some(0) => return burn_in(&place, p, root, &cited, &ran, &merged),
        None if ran.failed.is_empty() => return Ok(("undecided", LATE.into())),
        None => {
            let failed = ran.failed.join(", ");
            let why = format!("{LATE}; these tests had failed by then: {failed}");
            return Ok(("undecided", why));
        }
        Some(_) => {}
    }
    let diag = crate::redgate::diagnose(&ran.log, Some(&ran.results), &w);
    let words = crate::redwords::configured(p["environment_words"].as_str().unwrap_or(""));
    let reported = crate::diagnose::reported(Some(&ran.results));
    if let crate::redgate::Class::Environment(why) =
        crate::redgate::classify_with(&diag, &ran.failed, &[], false, &words, reported.as_deref())
    {
        return Ok(("undecided", why));
    }
    // Before anyone is blamed: does main pass the same?
    if let Some(why) = main_fails(project, &place, p, &main, &ran, &diag, &merged)? {
        return Ok(("undecided", why));
    }
    let text = crate::redgate::red_text(&diag, ran.code, &ran.failed, 0);
    let said = text.strip_prefix("gate red").unwrap_or(&text);
    Ok((
        "change fails",
        format!(
            "the pre-queue check fails{said} on the work merged with main, and passes on main; \
             its log is {}: {}",
            ran.log.display(),
            proc::tail(&ran.log, 5).trim()
        ),
    ))
}

/// Why the failure is not the change's, `None` when main passes what
/// failed. What aiq already knows of this main comes first; then main is
/// asked about the failed tests alone (`recheck`), or, when no test is
/// named, by the whole check.
fn main_fails(
    project: &str,
    place: &Place,
    p: &Value,
    main: &str,
    ran: &Ran,
    diag: &crate::redgate::Diagnosis,
    merged: &str,
) -> Result<Option<String>> {
    let root = PathBuf::from(p["root"].as_str().unwrap_or("."));
    let tree = git::ok(&root, &["rev-parse", &format!("{main}^{{tree}}")])?;
    let known = crate::mainred::known::failing(project, main, tree.trim())?;
    let is_known = |t: &str| known.iter().any(|k| super::same_test(t, k));
    let left: Vec<String> = ran
        .failed
        .iter()
        .filter(|t| !is_known(t))
        .cloned()
        .collect();
    if left.is_empty() && !ran.failed.is_empty() {
        let names = ran.failed.join(", ");
        return Ok(Some(format!("main is known to fail {names}")));
    }
    let step = diag.step.as_deref().unwrap_or("");
    if left.is_empty() && !step.is_empty() && known.iter().any(|k| k.starts_with(step)) {
        return Ok(Some(format!("main is known to fail {step}")));
    }
    if left.is_empty() || p["recheck"].is_null() {
        return Ok(match main_passes(project, place, p, main)? {
            Some(true) => None,
            Some(false) => Some("main fails the same check".into()),
            None => Some("main's own check did not finish".into()),
        });
    }
    gate::checkout(place.wt, main)?;
    let r = place.run(&p["recheck"], "main", &left)?;
    let names = left.join(", ");
    let is_new = || {
        let added = added(&root, main, merged);
        r.code.is_some() && left.iter().any(|t| crate::mainred::touches(t, &added))
    };
    Ok(match super::judge(r.code, &left, &r.passed, &r.failed) {
        "green" => None,
        "reproduced" => Some(format!("main fails {names} too")),
        // Main has no such test and the change adds its file: it is new.
        "not run" | "error" if is_new() => None,
        word => Some(format!("main gave no answer about {names} ({word})")),
    })
}

/// The files the change adds.
fn added(root: &Path, main: &str, merged: &str) -> Vec<String> {
    let range = format!("{main}..{merged}");
    let args = [
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
        "--diff-filter=A",
        &range,
    ];
    git::run(root, &args)
        .ok()
        .filter(|r| r.ok)
        .map(|r| git::split_z(&r.stdout))
        .unwrap_or_default()
}

/// Whether main passes the check, kept per main commit and command.
fn main_passes(project: &str, place: &Place, p: &Value, main: &str) -> Result<Option<bool>> {
    let line = p["line"].as_str().unwrap_or("");
    let key = "prequeue_main";
    let id = crate::sha256::hex(format!("{main}\0{line}").as_bytes());
    let c = db::open()?;
    if let Some(v) = db::kv_get(&c, project, key)?
        && let Some((k, ok)) = v.split_once(' ')
        && k == id
    {
        return Ok(Some(ok == "ok"));
    }
    drop(c);
    gate::checkout(place.wt, main)?;
    let ran = place.run(&p["words"], "main", &[])?;
    let Some(code) = ran.code else {
        return Ok(None);
    };
    let v = format!("{id} {}", if code == 0 { "ok" } else { "red" });
    let c = db::open()?;
    db::kv_set(&c, project, key, &v)?;
    Ok(Some(code == 0))
}

/// The tests in files the change adds, run `burn_in` times with `recheck`.
fn burn_in(
    place: &Place,
    p: &mut Value,
    root: &Path,
    cited: &[String],
    ran: &Ran,
    merged: &str,
) -> Result<(&'static str, String)> {
    let burn = p["burn"].clone();
    if burn.is_null() {
        return Ok(("passed", "it passed".into()));
    }
    let added = added(root, &place.main, merged);
    let mut tests: Vec<String> = Vec::new();
    for t in cited.iter().chain(&ran.passed) {
        if crate::mainred::touches(t, &added) && !tests.contains(t) {
            tests.push(t.clone());
        }
    }
    if tests.is_empty() {
        return Ok(("passed", "it passed".into()));
    }
    let runs = burn["runs"].as_u64().unwrap_or(5);
    let mut good = 0;
    for n in 1..=runs {
        if Instant::now() >= place.until {
            break;
        }
        let r = place.run(&burn["words"], &format!("burn-in-{n}"), &tests)?;
        match super::judge(r.code, &tests, &r.passed, &r.failed) {
            "green" => good += 1,
            "reproduced" => {
                let bad: Vec<&String> = tests
                    .iter()
                    .filter(|t| r.failed.iter().any(|f| super::same_test(t, f)))
                    .collect();
                let bad = bad
                    .iter()
                    .map(|t| t.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                p["log"] = json!(r.log.to_string_lossy());
                return Ok((
                    "change fails",
                    format!(
                        "the new test {bad} does not pass every time: it failed run {n} of {runs} \
                         on the same code; find what makes its result vary. Its log is {}: {}",
                        r.log.display(),
                        proc::tail(&r.log, 5).trim()
                    ),
                ));
            }
            // The command could not run them: nothing learned.
            _ => break,
        }
    }
    p["burn_in"] = json!({"tests": tests, "runs": good});
    let short = if good < runs {
        "; the time or the command did not allow the rest"
    } else {
        ""
    };
    Ok((
        "passed",
        format!("it passed; its new tests were repeated {good} of {runs} times{short}"),
    ))
}
