//! Blind review (design §6, §14.1, §14.7, §16 S6; slice S6): an open review
//! child of an issue in review, held by nobody, is reviewed by a headless
//! worker of a different model than the builder's.
//!
//! - **Blind by construction.** aiq writes the brief from the outcome, the
//!   criteria and their evidence keys, the intent chain, the base commit and
//!   the diff only. The builder's notes and handoff never reach it. The
//!   worker runs in its own detached checkout of the submitted commit,
//!   `<worktrees>/verify-<REVIEW>`, removed when the job is collected.
//! - **Four lenses and the scope question** (§16 items 5, 6; §14.7).
//! - **The verdict is a file, and aiq acts on it.** The worker writes
//!   `verdict:`, `summary:`, `finding:` and `scope:` lines to `AIQ_VERDICT`.
//!   Pass: aiq closes the review (`ait done --ran <model>`) as the
//!   reviewer's session. Fail: the review is dropped and the issue goes
//!   back to ready as a refusal of cause `review`, counted like a red gate
//!   (§14.1), with the findings in the refusal, so the builder's resumed
//!   session reads them.
//! - **Engine and model**: the review child's tier (set at submit: the
//!   issue's `reviewer`, else deep, or standard for a deep build), then
//!   `tier.<t>`; if that is the builder's own engine and model, the other
//!   of deep and standard. The command is `verify.<engine>`, else
//!   `engine.<engine>` (`clean.<engine>` in the clean room); never a resume.
//! - A worker that leaves no usable verdict is started once more, fresh; a
//!   second time the review is `blocked ... wake: owner`.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::{git, integrate, jobs, launch};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Open review children nobody holds, whose parent is in review.
fn open_reviews(ait: &Ait) -> Result<Vec<Value>> {
    let v = ait.call(&["list", "--type", "review", "--limit", "1000"])?;
    Ok(v["issues"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| {
            r["claim"].is_null()
                && r["parent"].is_string()
                && matches!(r["state"].as_str(), Some("ready" | "planned"))
        })
        .collect())
}

/// Starts up to `slots` reviews.
pub fn start(ait: &Ait, repo: &Repo, cfg: &Config, slots: usize) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for rev in open_reviews(ait)? {
        if rows.len() >= slots {
            break;
        }
        let parent = rev["parent"].as_str().unwrap_or("");
        if ait.show(parent)?["issue"]["state"] != "in_review" {
            continue;
        }
        rows.push(launch_one(ait, repo, cfg, &rev, 1, 0, None)?);
    }
    Ok(rows)
}

/// The builder's engine and model: those of the last build job of `id`.
fn builder(repo: &Repo, id: &str) -> Result<(String, String)> {
    let c = db::open()?;
    let data: Option<String> = c
        .query_row(
            "SELECT data FROM jobs WHERE project = ?1 AND kind = 'build' AND issue = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo.project, id],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    let d: Value = serde_json::from_str(&data.unwrap_or_default()).unwrap_or(Value::Null);
    let s = |k: &str| d[k].as_str().unwrap_or("").to_string();
    Ok((s("engine"), s("model")))
}

/// The tier of `issue`'s review: its `reviewer`, else deep (standard when the build was deep).
pub fn review_tier(issue: &Value) -> String {
    match issue["reviewer"].as_str() {
        Some(r) if !r.is_empty() => r.to_string(),
        _ if issue["agent"] == "deep" => "standard".to_string(),
        _ => "deep".to_string(),
    }
}

pub fn pick(cfg: &Config, tier: &str) -> (String, String) {
    let default = match tier {
        "light" => "claude:haiku",
        "deep" => "claude:opus",
        _ => "claude:sonnet",
    };
    let p = cfg.get(&format!("tier.{tier}"), default);
    let (e, m) = p.split_once(':').unwrap_or((p.as_str(), ""));
    (e.to_string(), m.to_string())
}

fn launch_one(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    rev: &Value,
    attempt: i64,
    stops: i64,
    refute: Option<&[String]>,
) -> Result<Value> {
    let rid = rev["id"].as_str().unwrap_or("");
    let parent = rev["parent"].as_str().unwrap_or("");
    let show = ait.show(parent)?;
    let Some(sub) = crate::integrate::submitted(repo, &show)? else {
        return Ok(json!({"issue": rid, "kind": "verify", "state": "idle",
            "reason": format!("{parent} has no `submitted <sha>` note to review")}));
    };
    let tip = sub.sha;
    let main = repo.main_ref(cfg);
    let base = git::ok(&repo.root, &["merge-base", &main, &tip])?
        .trim()
        .to_string();
    let mut tier = rev["agent"]
        .as_str()
        .map_or_else(|| review_tier(&show["issue"]), str::to_string);
    let (mut engine, mut model) = pick(cfg, &tier);
    if (engine.clone(), model.clone()) == builder(repo, parent)? {
        tier = if tier == "deep" { "standard" } else { "deep" }.to_string();
        (engine, model) = pick(cfg, &tier);
    }
    let clean = launch::clean_room(repo)?;
    let template = match cfg.values.get(&format!("verify.{engine}")) {
        Some(t) if !clean => t.clone(),
        _ => launch::template(cfg, &engine, &tier, clean, false)?.0,
    };
    let prefix = cfg.get("session_prefix", "aiq-");
    let session = format!("{prefix}verify-{rid}");
    let me = ait.as_session(&session);
    let timeout = cfg.number("timeout.verify", 60)?;
    let dir = worktree(repo, cfg, &format!("verify-{rid}"), &tip)?;
    let claim = me.claim(rid, timeout.div_ceil(60) + 1)?;
    let generation = claim["claim"]["generation"].to_string();
    let token = format!("{:x}-{:x}-v{attempt}", now_i64(), std::process::id());
    let exe = std::env::current_exe()?;
    let c = db::open()?;
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, session, attempt, data)
             VALUES (?1, 'verify', ?2, 'starting', ?3, ?4, ?5, ?6, ?7, '{}')",
            params![repo.project, rid, token, exe.to_string_lossy(), now_i64(), session, attempt],
        )
        .db()?;
        Ok(c.last_insert_rowid())
    })?;
    let logs = crate::home::dir()?
        .join("logs")
        .join(&repo.project)
        .join(job.to_string());
    std::fs::create_dir_all(&logs)?;
    let pack = launch::pack(repo, cfg, "verify", parent, &logs)?;
    let words: Vec<String> = crate::proc::split(&launch::with_tools(cfg, "verify", &template))?
        .into_iter()
        .map(|w| {
            w.replace("{model}", &model)
                .replace("{session}", &launch::uuid())
                .replace("{pack}", &pack.to_string_lossy())
        })
        .collect();
    let verdict = logs.join("verdict.txt");
    let text = match refute {
        None => crate::trials::with_impact(
            cfg,
            &dir,
            &logs,
            parent,
            &base,
            &tip,
            crate::brief::review(repo, cfg, ait, &show, &base, &tip, &verdict, &dir)?,
        )?,
        Some(f) => crate::brief::refute(&show, &base, &tip, f, &verdict),
    };
    let text = text + &crate::skills::section("verify", &pack, &words);
    let brief_path = logs.join("brief.md");
    std::fs::write(&brief_path, &text)?;
    let data = json!({
        "words": words,
        "dir": dir.to_string_lossy(),
        "env": [
            ["AIT_SESSION", session],
            ["AIQ_ISSUE", rid],
            ["AIQ_PARENT", parent],
            ["AIQ_GEN", generation],
            ["AIQ_ATTEMPT", attempt.to_string()],
            ["AIQ_VERDICT", verdict.to_string_lossy()],
            ["AIQ_JOB_TOKEN", token],
            ["AIQ_KIND", if refute.is_some() { "refute" } else { "verify" }],
        ],
        "brief": brief_path.to_string_lossy(),
        "log": logs.join("engine.log").to_string_lossy(),
        "verdict": verdict.to_string_lossy(),
        "timeout_min": timeout,
        "stall_min": cfg.number("stall_minutes", 20)?,
        "budget": cfg.number("budget.verify", 0)?,
        "engine": engine,
        "model": model,
        "tier": tier,
        "clean_room": clean,
        "parent": parent,
        "tip": tip,
        "base": base,
        "generation": generation,
        "stops": stops,
        "mode": if refute.is_some() { "refute" } else { "review" },
        "impact": if refute.is_some() { Value::Null } else { crate::trials::arm_value(cfg, parent) },
        "findings": refute.unwrap_or_default(),
    });
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    launch::spawn(repo, cfg, job, &token)?;
    events::append(
        repo,
        Some(rid),
        "verify",
        "started",
        json!({"job": job, "parent": parent, "attempt": attempt, "engine": engine, "model": model}),
    )?;
    Ok(
        json!({"issue": rid, "kind": "verify", "parent": parent, "job": job,
        "state": "started", "attempt": attempt, "engine": engine, "model": model}),
    )
}

/// `<worktrees>/<name>`, a detached checkout of `tip` (made anew).
pub fn worktree(repo: &Repo, cfg: &Config, name: &str, tip: &str) -> Result<PathBuf> {
    let dir = repo.worktrees_dir(cfg).join(name);
    remove_worktree(repo, &dir);
    let d = dir.to_string_lossy().to_string();
    git::ok(
        &repo.root,
        &["worktree", "add", "-q", "-f", "--detach", &d, tip],
    )?;
    Ok(dir)
}

pub fn remove_worktree(repo: &Repo, dir: &Path) {
    let d = dir.to_string_lossy().to_string();
    let _ = git::run(&repo.root, &["worktree", "remove", "--force", &d]);
    let _ = git::run(&repo.root, &["worktree", "prune"]);
}

/// A reviewer's verdict.
#[derive(Debug, PartialEq)]
struct Verdict {
    pass: bool,
    summary: String,
    findings: Vec<String>,
}

fn parse(text: &str) -> std::result::Result<Verdict, String> {
    let mut pass = None;
    let mut summary = String::new();
    let mut findings = Vec::new();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim().to_lowercase().as_str() {
            "verdict" => pass = Some(v.eq_ignore_ascii_case("pass")),
            "summary" => summary = v.to_string(),
            "finding" if !v.is_empty() => findings.push(v.to_string()),
            "scope" if !v.is_empty() && !v.eq_ignore_ascii_case("none") => {
                findings.push(format!("scope | | {v}"))
            }
            _ => {}
        }
    }
    let Some(pass) = pass else {
        return Err("it wrote no `verdict:` line".to_string());
    };
    if !pass && findings.is_empty() {
        return Err("it failed the change without naming a finding".to_string());
    }
    Ok(Verdict {
        pass,
        summary,
        findings,
    })
}

fn risk_high(show: &Value) -> bool {
    show["issue"]["labels"]
        .as_array()
        .is_some_and(|l| l.iter().any(|x| x == "risk-high"))
}

/// The verdict after a refutation pass: the findings it upheld (all of
/// them when it wrote nothing usable) fail the change; none, it passes.
fn refuted(text: &str, findings: &Value) -> Verdict {
    let all: Vec<String> = findings
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f.as_str().map(str::to_string))
        .collect();
    let mut upheld = Vec::new();
    let mut refuted = Vec::new();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let n: Option<usize> = v.split('|').next().and_then(|n| n.trim().parse().ok());
        match (k.trim().to_lowercase().as_str(), n) {
            ("upheld", Some(n)) => upheld.push(n),
            ("refuted", Some(n)) => refuted.push(n),
            _ => {}
        }
    }
    let kept: Vec<String> = all
        .iter()
        .enumerate()
        .filter(|(i, _)| upheld.contains(&(i + 1)) || !refuted.contains(&(i + 1)))
        .map(|(_, f)| f.clone())
        .collect();
    Verdict {
        pass: kept.is_empty(),
        summary: if kept.is_empty() {
            "every finding was refuted".to_string()
        } else {
            format!("{} of {} findings upheld", kept.len(), all.len())
        },
        findings: kept,
    }
}

/// A verify job not yet collected.
struct Open {
    id: i64,
    issue: String,
    state: String,
    pid: Option<u32>,
    token: String,
    program: String,
    session: String,
    attempt: i64,
    started: i64,
    data: Value,
}

/// Collects verify jobs; returns their rows and how many still run.
pub fn collect(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, session, attempt, started, data
             FROM jobs WHERE project = ?1 AND kind = 'verify'
             AND state IN ('starting', 'running', 'exited') ORDER BY id",
        )
        .db()?;
    let open = st
        .query_map(params![repo.project], |r| {
            let data: String = r.get(9)?;
            Ok(Open {
                id: r.get(0)?,
                issue: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                state: r.get(2)?,
                pid: r.get(3)?,
                token: r.get(4)?,
                program: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                session: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                attempt: r.get(7)?,
                started: r.get(8)?,
                data: serde_json::from_str(&data).unwrap_or(Value::Null),
            })
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut rows = Vec::new();
    let mut running = 0;
    for j in open {
        let r = match collect_one(ait, repo, cfg, &j) {
            Ok(r) => r,
            Err(e) => json!({"issue": j.issue, "kind": "verify", "job": j.id, "state": "error",
                "reason": e.message}),
        };
        if matches!(
            r["state"].as_str(),
            Some("reviewing" | "started" | "refuting")
        ) {
            running += 1;
        }
        rows.push(r);
    }
    Ok((rows, running))
}

fn set_state(job: i64, state: &str) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET state = ?1, ended = COALESCE(ended, ?2) WHERE id = ?3",
        params![state, now_i64(), job],
    )
    .db()?;
    Ok(())
}

fn collect_one(ait: &Ait, repo: &Repo, cfg: &Config, j: &Open) -> Result<Value> {
    let rid = j.issue.as_str();
    let parent = j.data["parent"].as_str().unwrap_or("");
    let alive = j.state != "exited"
        && (j
            .pid
            .is_some_and(|p| jobs::is_ours(p, &j.token, &j.program))
            || (j.pid.is_none() && now_i64() - j.started < 60_000));
    if alive {
        return Ok(
            json!({"issue": rid, "kind": "verify", "parent": parent, "job": j.id,
            "state": "reviewing", "minutes": (now_i64() - j.started) / 60_000,
            "engine": j.data["engine"], "model": j.data["model"]}),
        );
    }
    remove_worktree(repo, Path::new(j.data["dir"].as_str().unwrap_or("")));
    let me = ait.as_session(&j.session);
    let g = j.data["generation"].as_str().unwrap_or("0").to_string();
    let rev = ait.show(rid)?;
    let held = rev["claim"]["session"] == j.session.as_str() && rev["claim"]["status"] == "live";
    let why = if j.state != "exited" {
        "the worker process is gone (a crash or a reboot)".to_string()
    } else if !held {
        "it no longer holds the review".to_string()
    } else {
        let text = std::fs::read_to_string(j.data["verdict"].as_str().unwrap_or(""));
        let read = if j.data["mode"] == "refute" {
            Ok(refuted(&text.unwrap_or_default(), &j.data["findings"]))
        } else {
            text.map_err(|_| "it wrote no verdict".to_string())
                .and_then(|t| parse(&t))
        };
        match read {
            Ok(v) => return verdict_done(ait, &me, repo, cfg, j, &g, &v),
            Err(w) => match j.data["why"].as_str().filter(|w| !w.is_empty()) {
                Some(e) => format!("{w} ({e})"),
                None => w,
            },
        }
    };
    let stops = j.data["stops"].as_i64().unwrap_or(0);
    if !held {
        set_state(j.id, "interrupted")?;
        return Ok(
            json!({"issue": rid, "kind": "verify", "job": j.id, "state": "released", "reason": why}),
        );
    }
    if stops >= 1 {
        set_state(j.id, "failed")?;
        me.state(
            rid,
            "blocked",
            &format!("review stopped twice: {why} wake: owner"),
        )?;
        events::append(
            repo,
            Some(rid),
            "verify",
            "blocked",
            json!({"job": j.id, "reason": why}),
        )?;
        return Ok(
            json!({"issue": rid, "kind": "verify", "job": j.id, "state": "blocked", "reason": why}),
        );
    }
    set_state(j.id, "failed")?;
    me.call(&["release", rid, "--gen", &g])?;
    let rev = ait.show(rid)?;
    let mut r = launch_one(
        ait,
        repo,
        cfg,
        &rev["issue"],
        j.attempt + 1,
        stops + 1,
        None,
    )?;
    r["state"] = json!("resumed");
    r["reason"] = json!(why);
    Ok(r)
}

fn verdict_done(
    ait: &Ait,
    me: &Ait,
    repo: &Repo,
    cfg: &Config,
    j: &Open,
    g: &str,
    v: &Verdict,
) -> Result<Value> {
    let rid = j.issue.as_str();
    let parent = j.data["parent"].as_str().unwrap_or("");
    let model = j.data["model"].as_str().unwrap_or("");
    let summary = if v.summary.is_empty() {
        if v.pass {
            "no findings"
        } else {
            "changes needed"
        }
        .to_string()
    } else {
        v.summary.clone()
    };
    let findings: String = v
        .findings
        .iter()
        .map(|f| format!("\n- {f}"))
        .collect::<String>();
    set_state(j.id, "ok")?;
    if v.pass {
        if !findings.is_empty() {
            me.note(rid, &format!("findings (not blocking):{findings}"))?;
        }
        me.call(&[
            "done",
            rid,
            "--summary",
            &summary,
            "--gen",
            g,
            "--ran",
            model,
        ])?;
        events::append(
            repo,
            Some(rid),
            "verify",
            "passed",
            json!({"job": j.id, "parent": parent, "findings": v.findings}),
        )?;
        return Ok(
            json!({"issue": rid, "kind": "verify", "parent": parent, "job": j.id,
            "state": "passed", "summary": summary, "findings": v.findings}),
        );
    }
    // High risk (§16, item 5): a second blind pass tries to disprove each
    // finding before a fail can stand.
    if j.data["mode"] != "refute" && risk_high(&ait.show(parent)?) {
        let rev = ait.show(rid)?;
        let mut r = launch_one(ait, repo, cfg, &rev["issue"], 1, 0, Some(&v.findings))?;
        r["state"] = json!("refuting");
        return Ok(r);
    }
    me.note(rid, &format!("changes requested: {summary}{findings}"))?;
    me.state(rid, "dropped", &format!("changes requested: {summary}"))?;
    crate::claims::release_dropped(ait, repo, cfg, rid)?;
    let msg: String = format!("{summary}; findings:{findings}")
        .chars()
        .take(1500)
        .collect();
    let row = integrate::rework(ait, repo, cfg, parent, "review", &msg, false)?;
    events::append(
        repo,
        Some(rid),
        "verify",
        "failed",
        json!({"job": j.id, "parent": parent, "summary": summary, "findings": v.findings}),
    )?;
    Ok(
        json!({"issue": rid, "kind": "verify", "parent": parent, "job": j.id,
        "state": "changes requested", "summary": summary, "findings": v.findings,
        "to": row["to"]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts() {
        let v = parse("verdict: pass\nsummary: fine\nscope: none\n").unwrap();
        assert!(v.pass && v.findings.is_empty());
        let v = parse("Verdict: fail\nfinding: tests | a.rs:3 | asserts nothing\n").unwrap();
        assert!(!v.pass);
        assert_eq!(v.findings, ["tests | a.rs:3 | asserts nothing"]);
        assert!(parse("verdict: fail\nscope: none\n").is_err());
        assert!(parse("looks good to me").is_err());
        let f = json!(["a", "b"]);
        assert!(refuted("refuted: 1 | no\nrefuted: 2 | no\n", &f).pass);
        assert_eq!(refuted("refuted: 1 | no\n", &f).findings, ["b"]);
        assert_eq!(refuted("", &f).findings, ["a", "b"]);
        let v = parse("verdict: pass\nscope: also renames the API\n").unwrap();
        assert_eq!(v.findings, ["scope | | also renames the API"]);
    }
}
