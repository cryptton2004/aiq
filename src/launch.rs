//! Starting one build job (design §3, §11, §16; slice S5): the claim, the
//! task worktree, the engine command, the brief, and `aiq worker` detached.
//!
//! - **Engine and model** come from the issue's tier (`tier.<agent>`,
//!   default standard): `engine:model`. The command is `engine.<name>`;
//!   resuming a session uses `resume.<name>` when set.
//! - **Clean room** (§16, item 1): a per-project switch, off by default,
//!   flipped with `aiq clean-room on|off` (an event marks the change). When
//!   on, `clean.<name>` (and `clean-resume.<name>`) replace the commands, so
//!   a worker loads only the brief, the rules file and its pack.
//! - **Packs** (§16, item 2): `pack.build.<PREFIX>`, else `pack.build`, names
//!   a folder in the repository; aiq copies it into the job's own folder and
//!   puts that path where the command says `{pack}`. No classifier.
//! - **Placeholders:** `{model}`, `{session}` (the engine session, a UUID
//!   kept across resumes), `{pack}`.
//! - **Tools:** `tools.<kind>` is appended to the command of every job of
//!   that kind (build, verify, evidence, frame, refine, retro).

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
pub use crate::rework::rework;
use crate::rework::{choose_session, first_builds, stopped_at_ceiling};
use crate::{brief, git, proof, reconcile};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What a new job continues from.
pub struct Resume {
    pub engine_session: String,
    /// The run number of the new job.
    pub attempt: i64,
    /// Stops counted so far (a budget pause is not one).
    pub stops: i64,
    /// The job it resumes.
    pub from: Option<i64>,
    /// Why, as the brief says it.
    pub why: String,
    /// A time limit for this run in place of `timeout.build` (a timed-out
    /// build's one continuation).
    pub minutes: Option<u64>,
}

pub fn clean_room(repo: &Repo) -> Result<bool> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, "clean_room")?.as_deref() == Some("on"))
}

/// `aiq clean-room [on|off]`.
pub fn cmd_clean_room(repo: &Repo, to: Option<&str>) -> Result<crate::output::Output> {
    if let Some(v) = to {
        if v != "on" && v != "off" {
            return Err(AiqError::usage("clean-room takes on or off"));
        }
        let c = db::open()?;
        db::kv_set(&c, &repo.project, "clean_room", v)?;
        events::append(repo, None, "setting", v, json!({"setting": "clean_room"}))?;
    }
    let on = clean_room(repo)?;
    Ok(crate::output::Output::new(
        json!({"project": repo.project, "clean_room": on}),
        format!(
            "clean room is {} for {}",
            if on { "on" } else { "off" },
            repo.project
        ),
    ))
}

pub fn launch(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    lane: i64,
    resume: Option<&Resume>,
) -> Result<Value> {
    let prefix = cfg.get("session_prefix", "aiq-");
    let session = format!("{prefix}build-{id}");
    let me = ait.as_session(&session);
    let timeout = cfg.num("timeout.build")?;
    let show = ait.show(id)?;
    let tier = show["issue"]["agent"].as_str().unwrap_or("standard");
    let default = match tier {
        "light" => "claude:haiku",
        "deep" => "claude:opus",
        _ => "claude:sonnet",
    };
    let pick = cfg.get(&format!("tier.{tier}"), default);
    let (engine, model) = pick.split_once(':').unwrap_or((pick.as_str(), ""));
    let clean = clean_room(repo)?;
    // A tier whose engine is not set fails here, before the claim, so it
    // holds no claim for hours.
    let first = template(cfg, engine, tier, clean, false)?.0;
    let enrolled =
        crate::lead::before_claim(repo, cfg, id, &show, &with_tools(cfg, "build", &first))?;
    let claim = me.claim(id, timeout.div_ceil(60) + 1)?;
    let generation = claim["claim"]["generation"].to_string();
    let branch = reconcile::task_branch(cfg, id);
    // The worker makes the worktree (crate::prepare): no checkout here.
    let (dir, make) = crate::prepare::task_dir(repo, cfg, id, &branch)?;
    let main_ref = repo.main_ref(cfg);
    let start_tip = match git::commit(&repo.root, &format!("refs/heads/{branch}"))? {
        Some(t) => t,
        None => git::commit(&repo.root, &main_ref)?.unwrap_or_default(),
    };
    let parent = match show["issue"]["parent"].as_str() {
        Some(p) => Some(ait.show(p)?),
        None => None,
    };
    // Resume or start fresh, by what a resume would cost: every request of
    // a resume re-reads the whole earlier context (APP-7-05's rework read
    // 430k tokens per request, 12.6M in one job). A fresh session gets the
    // same brief, with the handoff, the exact failure and the branch's diff.
    let choice = match resume.and_then(|r| r.from) {
        Some(from) => Some(choose_session(
            crate::worker::context_of(from)?,
            stopped_at_ceiling(from)?,
        )),
        None => None,
    };
    let heavy = choice.as_ref().is_some_and(|c| !c.0);
    // Only a session whose first turn aiq saw, on this engine and model,
    // is resumed: another fails at once (src/faults.rs).
    let known = match resume {
        Some(r) if !r.engine_session.is_empty() => match r.from {
            Some(from) => crate::faults::resumable(from, engine, model)?,
            None => true,
        },
        _ => false,
    };
    let (template, resumed) = template(cfg, engine, tier, clean, known && !heavy)?;
    // Without a resume command the engine starts a new session.
    let reused = resume.filter(|r| resumed && !r.engine_session.is_empty());
    let engine_session = reused.map_or_else(uuid, |r| r.engine_session.clone());
    let attempt = resume.map_or(1, |r| r.attempt);
    let token = format!("{:x}-{:x}-{}", now_i64(), std::process::id(), attempt);
    let exe = std::env::current_exe()?;
    let c = db::open()?;
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, session, attempt, data)
             VALUES (?1, 'build', ?2, 'starting', ?3, ?4, ?5, ?6, ?7, '{}')",
            params![repo.project, id, token, exe.to_string_lossy(), now_i64(), session, attempt],
        )
        .db()?;
        Ok(c.last_insert_rowid())
    })?;
    let logs = crate::home::dir()?
        .join("logs")
        .join(&repo.project)
        .join(job.to_string());
    std::fs::create_dir_all(&logs)?;
    let pack = pack(repo, cfg, "build", id, &logs)?;
    let why = resume.map(|r| r.why.as_str());
    let tools = with_tools(cfg, "build", &template);
    let lead = crate::lead::for_build(repo, cfg, enrolled.as_ref(), why, tools)?;
    let mut words: Vec<String> = crate::proc::split(&lead.line)?
        .into_iter()
        .map(|w| {
            w.replace("{model}", model)
                .replace("{session}", &engine_session)
                .replace("{pack}", &pack.to_string_lossy())
        })
        .collect();
    let effort = crate::effort::apply(cfg, tier, &mut words)?;
    let work = match resume {
        Some(r) => crate::rework::work_of(&r.why, r.from)?,
        None => None,
    };
    let b = brief::Brief {
        id,
        show: &show,
        parent: parent.as_ref(),
        generation: &generation,
        branch: &branch,
        resumed: resume.map(|r| r.why.as_str()),
        work: work.as_deref(),
        fresh: resume.is_some() && reused.is_none(),
    };
    let text = brief::build(repo, cfg, &b)?
        + &lead.section
        + &crate::skills::section("build", &pack, &words);
    let brief_path = logs.join("brief.md");
    std::fs::write(&brief_path, &text)?;
    let ait_line = ait
        .words()
        .iter()
        .map(|w| {
            if w.contains(' ') {
                format!("\"{w}\"")
            } else {
                w.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let budget = cfg.num("budget.build")?;
    // Every build, the first one too, stops once it has read three times
    // the project's median first build (first builds of 200k to 465k
    // context ran with no limit until 2026-12-12).
    let first = resume.is_none_or(|r| r.attempt <= 1);
    let (ceiling, ceiling_why) = if first && !cfg.on("first_build_ceiling") {
        (0, String::new())
    } else {
        let (c, why, known) = crate::rework::ceiling(&first_builds(&repo.project)?);
        if known {
            let k = db::open()?;
            db::kv_set(
                &k,
                &repo.project,
                crate::rework::LAST_CEILING,
                &c.to_string(),
            )?;
        }
        (c, why)
    };
    let mut data = json!({
        "words": words,
        "dir": dir.to_string_lossy(),
        "env": [
            ["AIT_SESSION", session],
            ["AIQ_ISSUE", id],
            ["AIQ_GEN", generation],
            ["AIQ_ATTEMPT", attempt.to_string()],
            ["AIQ_AIT", ait_line],
            ["AIQ_JOB_TOKEN", token],
            ["AIQ_KIND", "build"],
        ],
        "brief": brief_path.to_string_lossy(),
        "log": logs.join("engine.log").to_string_lossy(),
        "timeout_min": resume.and_then(|r| r.minutes).unwrap_or(timeout),
        // Where the branch stood when this run began: its own commits are
        // the ones after it (crate::overtime).
        "start_tip": start_tip,
        "stall_min": cfg.num("stall_minutes")?,
        "tool_stall_min": cfg.num("stall_tool_minutes")?,
        "budget": budget,
        "engine": engine,
        "model": model,
        "tier": tier,
        "clean_room": clean,
        "pack": pack.to_string_lossy(),
        "engine_session": engine_session,
        // A resumed session replays its history in its first request, so
        // its start-up cost is not measured (only fresh sessions are).
        "resumed_session": reused.is_some(),
        "lane": lane,
        "arm": crate::prompts::arm(cfg, id),
        "lead": lead.data,
        "stops": resume.map_or(0, |r| r.stops),
        "resume_why": resume.map(|r| r.why.as_str()),
        "work_why": work,
        "resumes": resume.and_then(|r| r.from),
        "session_choice": choice.map(|(resume, why)| json!({"resume": resume && reused.is_some(), "why": why})),
        "ceiling": ceiling,
        "ceiling_why": ceiling_why,
        "recheck": crate::recheck::spec(repo, cfg, id, &show)?,
    });
    effort.stamp(&mut data);
    if make {
        // A new branch starts at the commit `start_tip` names, not at
        // wherever main has moved by the time the worker runs.
        let base = if start_tip.is_empty() {
            &main_ref
        } else {
            &start_tip
        };
        data["prepare"] = json!({"worktree": crate::prepare::task(repo, &dir, &branch, base)});
    }
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    spawn(repo, cfg, job, &token)?;
    events::append(
        repo,
        Some(id),
        "build",
        "started",
        json!({"job": job, "effort": effort.level, "attempt": attempt, "engine": engine, "model": model, "clean_room": clean}),
    )?;
    Ok(
        json!({"issue": id, "job": job, "state": "started", "attempt": attempt,
        "engine": engine, "model": model, "session": session, "clean_room": clean}),
    )
}

/// Starts `aiq worker <job>` detached. When this PC has no room for it and
/// an agent does, the job is placed on that agent (`data.machine`): the
/// worker then hands it over and waits for it (`src/relay.rs`).
pub fn spawn(repo: &Repo, cfg: &Config, job: i64, token: &str) -> Result<()> {
    // The tokens its brief may use, for the worker to check before it
    // starts the engine (crate::context), whatever the kind of job.
    let c = db::open()?;
    let model: String = c
        .query_row(
            "SELECT COALESCE(json_extract(data, '$.model'), '') FROM jobs WHERE id = ?1",
            params![job],
            |r| r.get(0),
        )
        .db()?;
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.brief_room', ?1) WHERE id = ?2",
        params![
            i64::try_from(crate::context::room(cfg, &model)?).unwrap_or(i64::MAX),
            job
        ],
    )
    .db()?;
    let machine = crate::machines::place_job(repo, cfg, job)?;
    crate::proc::cpu::stamp(repo, cfg, job, machine.as_deref())?;
    if let Some(m) = machine {
        let c = db::open()?;
        c.execute(
            "UPDATE jobs SET data = json_set(data, '$.machine', ?1) WHERE id = ?2",
            params![m, job],
        )
        .db()?;
    }
    // Takes the test's place now, so this tick starts no second one; the
    // worker asks again and keeps to the answer.
    let _ = crate::account::admit(job)?;
    Command::new(std::env::current_exe()?)
        .args(["worker", &job.to_string()])
        .env("AIQ_JOB_TOKEN", token)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| AiqError::config(format!("could not start aiq worker: {e}")))?;
    Ok(())
}

/// `template` with `tools.<kind>` appended: the engine words that limit the
/// tools a job of this kind gets (fewer tools, fewer start-up tokens).
/// When they name `--tools`, the command's own `--tools` is dropped: a
/// second `--tools` would add to the first, not replace it.
/// The result is then made lean (`crate::lean`): no MCP servers, a short
/// tool list when none is named, no subagents unless `subagents = on`, and
/// only this kind's skills (`crate::skills`).
pub fn with_tools(cfg: &Config, kind: &str, template: &str) -> String {
    crate::lean::apply(cfg, kind, &tools_appended(cfg, kind, template))
}

fn tools_appended(cfg: &Config, kind: &str, template: &str) -> String {
    match cfg.values.get(&format!("tools.{kind}")) {
        Some(t) if !t.trim().is_empty() => {
            let base = if crate::proc::names_tools(t) {
                crate::proc::without_tools(template)
            } else {
                template.to_string()
            };
            format!("{base} {t}")
        }
        _ => template.to_string(),
    }
}

/// The engine command for this launch, and whether it resumes a session.
pub fn template(
    cfg: &Config,
    engine: &str,
    tier: &str,
    clean: bool,
    resume: bool,
) -> Result<(String, bool)> {
    let mut keys = Vec::new();
    if clean {
        if resume {
            keys.push(format!("clean-resume.{engine}"));
        }
        keys.push(format!("clean.{engine}"));
    } else {
        if resume {
            keys.push(format!("resume.{engine}"));
        }
        keys.push(format!("engine.{engine}"));
    }
    let want = keys.last().cloned().unwrap_or_default();
    keys.iter()
        .find_map(|k| cfg.values.get(k).map(|v| (v.clone(), *k != want)))
        .ok_or_else(|| {
            AiqError::config(format!(
                "tier {tier} uses engine '{engine}', but {want} is not set"
            ))
            .next(format!("set {want} = <command> in tools/aiq/default.cfg"))
        })
}

/// The job's pack folder: a copy of `pack.<kind>.<PREFIX>` (else
/// `pack.<kind>`), or an empty folder, with this kind's skills
/// (`crate::skills`) in it.
pub fn pack(repo: &Repo, cfg: &Config, kind: &str, id: &str, logs: &Path) -> Result<PathBuf> {
    let to = logs.join("pack");
    std::fs::create_dir_all(&to)?;
    let prefix = id.split('-').next().unwrap_or(id);
    let from = cfg
        .values
        .get(&format!("pack.{kind}.{prefix}"))
        .or_else(|| cfg.values.get(&format!("pack.{kind}")));
    if let Some(f) = from {
        let src = repo.root.join(f);
        if !src.is_dir() {
            return Err(AiqError::config(format!(
                "pack {f} is not a folder in the repository"
            )));
        }
        copy_dir(&src, &to)?;
    }
    crate::skills::prepare(repo, cfg, kind, id, &to)?;
    Ok(to)
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_dir(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

/// A random version-4 UUID (for `claude --session-id`), from std's random
/// hasher keys.
pub fn uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut b = [0u8; 16];
    for (i, half) in b.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_i64(now_i64());
        h.write_usize(i);
        h.write_u32(std::process::id());
        half.copy_from_slice(&h.finish().to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x: String = b.iter().map(|v| format!("{v:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &x[0..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..32]
    )
}

/// The handoff aiq writes (as the builder) when it stops a build at its
/// token budget: why, and the task tip and main it was written at.
pub fn budget_handoff(
    me: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    dir: &str,
    b: &str,
) -> Result<()> {
    let branch = reconcile::task_branch(cfg, id);
    let tip = git::commit(&repo.root, &format!("refs/heads/{branch}"))?.unwrap_or_default();
    let main = git::commit(&repo.root, &repo.main_ref(cfg))?.unwrap_or_default();
    let dirty = git::run(Path::new(dir), &["status", "--porcelain"])
        .map(|r| !r.out().trim().is_empty())
        .unwrap_or(false);
    me.call(&[
            "handoff",
            id,
            &format!(
                "aiq stopped this build at its token budget ({b}). {branch} at {tip}; main at {main}.{}",
                if dirty {
                    " Uncommitted changes are in the task folder."
                } else {
                    ""
                }
            ),
        ])?;
    Ok(())
}

/// A review child for `id` (design §3); a risk-low issue's review is closed
/// at once by aiq (no review beyond the gate, §16 item 4).
pub fn add_review(ait: &Ait, cfg: &Config, id: &str, show: &Value) -> Result<(Value, bool)> {
    let title = show["issue"]["title"].as_str().unwrap_or("");
    let title = format!("Review {id}: {title}");
    let tier = crate::review::review_tier(cfg, &show["issue"]);
    let rev = crate::ait::add_child(ait, id, &title, &["--type", "review", "--agent", &tier])?;
    // A criterion only the reviewer can prove keeps its review.
    let low = crate::dispatch::risk_low(show)
        && !crate::proofkinds::needs_review(&crate::integrate::criteria(show));
    if low && let Some(r) = rev["issue"]["id"].as_str() {
        let g = ait.claim(r, 1)?["claim"]["generation"].to_string();
        ait.call(&[
            "done",
            r,
            "--summary",
            "risk-low: no review beyond the gate",
            "--gen",
            &g,
        ])?;
    }
    Ok((rev, low))
}

/// What must hold before aiq submits a build (a worker's or an interactive
/// session's): commits on the task branch, every criterion proven, progress
/// on what a refusal named, and the `evidence_check`, run in `dir`.
/// `Ok(Err(why))` when it does not; else the tip.
pub fn submit_checks(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    show: &Value,
    dir: &Path,
    rechecked: bool,
) -> Result<std::result::Result<String, String>> {
    let branch = reconcile::task_branch(cfg, id);
    let Some(tip) = git::commit(&repo.root, &format!("refs/heads/{branch}"))? else {
        return Ok(Err(format!("it left no branch {branch}")));
    };
    if git::is_ancestor(&repo.root, &tip, &repo.main_ref(cfg))? {
        return Ok(Err(format!("it exited without a commit on {branch}")));
    }
    let crit = show["criteria"].as_array().cloned().unwrap_or_default();
    if let Some(why) = proof::criteria_refusal(&crit) {
        return Ok(Err(format!(
            "it stopped before its criteria were proven: {why}"
        )));
    }
    // A key with spaces is criterion text, not a test: it goes straight
    // back, before a review or a gate is spent on it.
    if let Some(why) = crate::testkeys::shape_refusal(&crit) {
        return Ok(Err(format!(
            "it stopped before its criteria were proven: {why}"
        )));
    }
    // A criterion whose test did not hold keeps a test; with `test_keys`
    // set, a test is cited by a name it prints, exactly: a wrong one goes
    // back in seconds, not after a review and a gate.
    let why = match crate::listkeys::kept_refusal(repo, id, &crit)? {
        Some(why) => Some(why),
        None => crate::listkeys::refusal(repo, cfg, id, &tip, &crit, dir)?,
    };
    // Without such a command, a key no gate passed and the change does not
    // add goes back now too.
    let why = match why {
        Some(w) => Some(w),
        None => crate::submitkeys::refusal(repo, cfg, &crit, &tip)?,
    };
    if let Some(why) = why {
        return Ok(Err(format!(
            "it stopped before its criteria were proven: {why}"
        )));
    }
    // A cited check that fails goes back now, before a review is spent.
    if let Some(why) = crate::checks::at_submit(repo, cfg, id, &tip, &crit)? {
        return Ok(Err(format!(
            "it stopped before its criteria were proven: {why}"
        )));
    }
    if !rechecked && let Some(why) = crate::repairs::no_progress(repo, cfg, show, &tip)? {
        return Ok(Err(why));
    }
    if cfg.values.contains_key("evidence_check") {
        let run = crate::gate::run_dir(repo, &format!("{id}-evidence"))?;
        let env = [
            ("AIQ_ISSUE", id.to_string()),
            ("AIQ_TIP", tip.clone()),
            (
                "GATE_CITED_TESTS",
                proof::cited_env(&proof::cited_tests(&crit)),
            ),
        ];
        if let Some(r) = crate::gate::run(
            repo,
            cfg,
            "evidence_check",
            dir,
            &run,
            &env,
            &mut |_| Ok(()),
        )? && r.code != Some(0)
        {
            return Ok(Err(format!(
                "its evidence check failed: {}",
                crate::proc::tail(&r.log, 3)
            )));
        }
    }
    Ok(Ok(tip))
}
