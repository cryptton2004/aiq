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
use crate::{git, launch};
pub use collect::collect;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

mod collect;
mod read;
mod repeat;
mod rounds;
mod verdict;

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

/// Reviews that may fail to start in one tick: past it the cause is shared
/// (an engine's setting, say), and trying every other one only costs time.
const FAILED_STARTS: usize = 10;

/// `reviews` with those that failed to start in the last tick at the end,
/// so they never keep the others from being tried.
fn last_failed_last(mut reviews: Vec<Value>, failed: &[String]) -> Vec<Value> {
    reviews.sort_by_key(|r| failed.iter().any(|f| r["id"] == f.as_str()));
    reviews
}

/// Starts up to `slots` reviews. One that fails to start takes no slot,
/// unless its worker did start; a row says so when reviews wait only for a
/// slot.
pub fn start(ait: &Ait, repo: &Repo, cfg: &Config, slots: usize) -> Result<Vec<Value>> {
    let mut rows: Vec<Value> = Vec::new();
    let from = crate::events::now_i64();
    let (mut started, mut failed) = (0, 0);
    let failed_before = crate::project::capacity::decided::failed_starts(repo)?;
    for rev in last_failed_last(open_reviews(ait)?, &failed_before) {
        if started >= slots {
            rows.push(json!({"state": "idle", "stage": "review",
                "reason": "no worker slot is free for a review; reviews start first when one is"}));
            break;
        }
        if failed >= FAILED_STARTS {
            rows.push(
                json!({"state": "idle", "stage": "review", "reason": format!(
                "{failed} reviews failed to start in this tick, so the rest were not tried")}),
            );
            break;
        }
        let parent = rev["parent"].as_str().unwrap_or("");
        let rid = rev["id"].as_str().unwrap_or("");
        // One review's error is that review's: the next one still starts.
        let row = crate::isolate::one(repo, "review-start", rid, || {
            let show = ait.show(parent)?;
            if show["issue"]["state"] != "in_review" {
                return Ok(None);
            }
            let sub = crate::integrate::submitted(repo, &show)?;
            if let Some(s) = &sub
                && crate::submission::older(repo, parent, rid, s)?
            {
                return Ok(None);
            }
            // One put back over the account goes on where it stood.
            let tip = sub.map(|s| s.sha);
            let back = crate::account::back::review(repo, rid)?
                .filter(|(_, d)| d["tip"].as_str() == tip.as_deref());
            let r = match &back {
                None => launch_one(ait, repo, cfg, &rev, 1, 0, None, &Carry::default()),
                Some((n, d)) => {
                    let list = |k: &str| -> Vec<String> {
                        serde_json::from_value(d[k].clone()).unwrap_or_default()
                    };
                    let (findings, partial) = (list("findings"), list("partial"));
                    let refute = (d["mode"] == "refute").then_some((&findings[..], &partial[..]));
                    let stops = d["stops"].as_i64().unwrap_or(0);
                    launch_one(ait, repo, cfg, &rev, *n, stops, refute, &Carry::again(d))
                }
            };
            match r {
                Err(e) if crate::ait::is_wip_limit(&e) => Ok(Some(crate::frame::wip_row(rid, &e))),
                r => r.map(Some),
            }
        })?;
        match row.as_ref().map(|r| r["state"] == "error") {
            Some(true) => {
                // It may have failed after its worker started.
                failed += 1;
                started = crate::isolate::started_since(repo, "verify", from)?;
            }
            _ if row.as_ref().is_some_and(|r| r["state"] == "started") => started += 1,
            // No claim is free: the other reviews would be refused too.
            _ if row.as_ref().is_some_and(|r| r["state"] == "queued") => {
                rows.extend(row);
                break;
            }
            _ => {}
        }
        rows.extend(row);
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

/// The tier of `issue`'s review (`crate::tiers::review`).
pub fn review_tier(cfg: &Config, issue: &Value) -> String {
    crate::tiers::review(cfg, issue)
}

pub fn pick(cfg: &Config, tier: &str) -> (String, String) {
    let default = match tier {
        "light" => "claude:haiku",
        "deep" | "triage" => "claude:opus",
        _ => "claude:sonnet",
    };
    let p = cfg.get(&format!("tier.{tier}"), default);
    let (e, m) = p.split_once(':').unwrap_or((p.as_str(), ""));
    (e.to_string(), m.to_string())
}

/// What a review round takes from the rounds before it.
#[derive(Default, Debug, PartialEq)]
pub struct Carry {
    /// Files an earlier round left unread, shown in this one's brief whole.
    pub supply: Vec<String>,
    /// Files earlier rounds supplied: a round that would supply none
    /// beyond these is not run, so the rounds always end.
    pub supplied_before: Vec<String>,
    /// Files earlier passing rounds proved read: listed, not required.
    pub done: Vec<String>,
    /// The change (base, tip) the earlier rounds read: credit and the
    /// supply history hold for that change only.
    pub change: (String, String),
}

impl Carry {
    /// What holds for a round of the change `(base, tip)`: after a new
    /// submission, nothing read or supplied before counts.
    fn for_change(&self, base: &str, tip: &str) -> Carry {
        if self.change == (base.to_string(), tip.to_string()) {
            return Carry {
                supply: self.supply.clone(),
                supplied_before: self.supplied_before.clone(),
                done: self.done.clone(),
                change: self.change.clone(),
            };
        }
        Carry {
            supply: self.supply.clone(),
            change: (base.to_string(), tip.to_string()),
            ..Carry::default()
        }
    }
}

/// Starts one review job. `refute` makes it a refutation pass (the
/// findings, and the files the review left unread); `carry` is what the
/// rounds before this one leave it.
#[allow(clippy::too_many_arguments)]
fn launch_one(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    rev: &Value,
    attempt: i64,
    stops: i64,
    refute: Option<(&[String], &[String])>,
    carry: &Carry,
) -> Result<Value> {
    let rid = rev["id"].as_str().unwrap_or("");
    let parent = rev["parent"].as_str().unwrap_or("");
    let show = ait.show(parent)?;
    let Some(sub) = crate::integrate::submitted(repo, &show)? else {
        return Ok(json!({"issue": rid, "kind": "verify", "state": "idle",
            "reason": format!("{parent} has no `submitted <sha>` note to review")}));
    };
    let submission = crate::submission::key(&sub);
    let tip = sub.sha;
    let main = repo.main_ref(cfg);
    let below = crate::stack::below(repo, parent, &main, &tip)?;
    let on = crate::stack::shas(&below);
    let (base, own_only) = crate::own::base(&repo.root, parent, &main, &on, &tip)?;
    let mut tier = rev["agent"]
        .as_str()
        .map_or_else(|| review_tier(cfg, &show["issue"]), str::to_string);
    let (engine, model);
    (tier, engine, model) = crate::tiers::independent(cfg, &tier, &builder(repo, parent)?)
        .ok_or_else(|| {
            crate::error::AiqError::config(format!(
                "no tier reviews {parent} on a model other than the one that built it"
            ))
            .next("give tier.deep or tier.standard a model the builds do not use")
        })?;
    let clean = launch::clean_room(repo)?;
    let template = match cfg.values.get(&format!("verify.{engine}")) {
        Some(t) if !clean => t.clone(),
        _ => launch::template(cfg, &engine, &tier, clean, false)?.0,
    };
    let prefix = cfg.get("session_prefix", "aiq-");
    let session = format!("{prefix}verify-{rid}");
    let me = ait.as_session(&session);
    let timeout = cfg.num("timeout.verify")?;
    // The worker checks it out (crate::prepare): no checkout in the tick.
    let dir = repo.worktrees_dir(cfg).join(format!("verify-{rid}"));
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
    let mut words: Vec<String> = crate::lean::fill(
        &launch::with_tools(cfg, "verify", &template),
        &model,
        &launch::uuid(),
        &pack,
    )?;
    let effort = crate::effort::apply(cfg, &tier, &mut words)?;
    let verdict = logs.join("verdict.txt");
    let carry = &carry.for_change(&base, &tip);
    // A review's brief reads its checkout: the worker writes it
    // ([`write_brief`]); a refutation's needs none.
    let text = match refute {
        None => String::new(),
        Some((f, _)) => {
            refute_brief(&show, &base, &tip, f, &verdict)
                + &crate::skills::section("verify", &pack, &words)
        }
    };
    let brief_path = logs.join("brief.md");
    std::fs::write(&brief_path, &text)?;
    let mut data = json!({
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
        "stall_min": cfg.num("stall_minutes")?,
        "budget": cfg.num("budget.verify")?,
        "engine": engine,
        "model": model,
        "tier": tier,
        "clean_room": clean,
        "parent": parent,
        "tip": tip,
        "submission": submission,
        "base": base,
        "base_unsure": !own_only,
        "below": if own_only { crate::stack::section(&below) } else { String::new() },
        "generation": generation,
        "stops": stops,
        "mode": if refute.is_some() { "refute" } else { "review" },
        "impact": if refute.is_some() { Value::Null } else { crate::trials::arm_value(cfg, parent) },
        "findings": refute.map(|r| r.0).unwrap_or_default(),
        "partial": refute.map(|r| r.1).unwrap_or_default(),
        "unshown": [],
        "supplied": [],
        "pack": pack.to_string_lossy(),
        "supply_asked": carry.supply,
        "supplied_before": carry.supplied_before,
        "read_before": carry.done,
    });
    effort.stamp(&mut data);
    data["prepare"] = json!({"worktree": crate::prepare::detached(repo, &dir, &tip),
        "scratch": true, "project": crate::prepare::project(repo, cfg),
        "brief": if refute.is_some() { "" } else { "verify" }});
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
        json!({"job": job, "effort": effort.level, "parent": parent, "attempt": attempt, "engine": engine, "model": model}),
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

/// Removes a scratch worktree if it is still there (its worker removes it
/// once its engine ends; this is for a worker that died first).
pub fn remove_worktree(repo: &Repo, dir: &Path) {
    crate::prepare::remove(&repo.root, dir);
}

/// Writes a review job's brief (`d`, its data) in its worker, once its
/// checkout is there; returns the files it could not show and those it
/// supplied whole.
pub fn write_brief(repo: &Repo, cfg: &Config, d: &Value) -> Result<(Vec<String>, Vec<String>)> {
    let s = |k: &str| d[k].as_str().unwrap_or("").to_string();
    let list =
        |k: &str| -> Vec<String> { serde_json::from_value(d[k].clone()).unwrap_or_default() };
    let (parent, base, tip) = (s("parent"), s("base"), s("tip"));
    let ait = Ait::new(repo, cfg)?;
    let show = ait.show(&parent)?;
    let carry = Carry {
        supply: list("supply_asked"),
        supplied_before: list("supplied_before"),
        done: list("read_before"),
        change: (base.clone(), tip.clone()),
    };
    let dir = PathBuf::from(s("dir"));
    let brief_path = PathBuf::from(s("brief"));
    let logs = brief_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let verdict = PathBuf::from(s("verdict"));
    let (brief, unshown, supplied) = crate::brief::review(
        repo,
        cfg,
        &ait,
        &show,
        (&base, &tip),
        &verdict,
        &dir,
        &carry,
    )?;
    let brief = if d["base_unsure"] == true {
        brief.replacen(
            "\n## The change\n\n",
            "\n## The change\n\nThis branch and main have several common ancestors that \
             conflict, so the diff may show work main already has, or that of an issue \
             it is built on: check with \
             `git log` before you blame it on this change.\n\n",
            1,
        )
    } else {
        let head = "\n## The change\n\n";
        brief.replacen(head, &format!("{head}{}", s("below")), 1)
    };
    let brief = crate::trials::with_impact(cfg, &dir, &logs, &parent, &base, &tip, brief)?;
    let words = list("words");
    let text = brief + &crate::skills::section("verify", Path::new(&s("pack")), &words);
    std::fs::write(&brief_path, text)?;
    Ok((unshown, supplied))
}

/// The refutation brief: the change and the findings, one by one.
pub fn refute_brief(
    show: &Value,
    base: &str,
    tip: &str,
    findings: &[String],
    verdict: &Path,
) -> String {
    let issue = &show["issue"];
    let mut t = format!(
        "# Test the findings on {}: {}\n\nA reviewer asked for changes. Try to disprove each finding \
         against the change; uphold it only if it holds.\n\n## Outcome\n\n{}\n\n\
         This folder is a checkout of the change at `{tip}`; `git diff {base} {tip}` shows it.\n\n## Findings\n\n",
        issue["id"].as_str().unwrap_or(""),
        issue["title"].as_str().unwrap_or(""),
        issue["body"].as_str().unwrap_or("").trim()
    );
    for (i, f) in findings.iter().enumerate() {
        t.push_str(&format!("{}. {f}\n", i + 1));
    }
    t.push_str(&format!(
        "\n## How to finish\n\nWrite one line per finding to `{}`: `upheld: <n>` or \
         `refuted: <n> | <why it does not hold>`. Then stop.\n",
        verdict.display()
    ));
    t
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn reviews_that_failed_last_time_are_tried_last() {
        let all = ["R1", "R2", "R3"].map(|i| json!({"id": i})).to_vec();
        let order: Vec<String> =
            super::last_failed_last(all, &["R1".to_string(), "R2".to_string()])
                .iter()
                .map(|r| r["id"].as_str().unwrap_or("").to_string())
                .collect();
        assert_eq!(order, ["R3", "R1", "R2"]);
    }
}
