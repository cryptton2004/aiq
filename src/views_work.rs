//! The Waits on me, Work and Project settings views of `aiq serve`, and its
//! actions (design §13, §15). Each action takes the same code path as its
//! command, and each one is an event.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::git;
use crate::views::log;
use rusqlite::params;
use serde_json::{Value, json};

/// The session the owner's dashboard answers write as.
const OWNER: &str = "owner";

/// Open jobs by issue: (job, kind).
fn open_jobs(repo: &Repo) -> Result<Vec<(String, i64, String)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT issue, id, kind FROM jobs WHERE project = ?1
             AND state IN ('starting', 'running', 'paused') AND issue IS NOT NULL",
        )
        .db()?;
    st.query_map(params![repo.project], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// The column of ait's board an issue sits in, left to right.
fn board_column(state: &str) -> i64 {
    match state {
        "idea" | "planned" => 0,
        "ready" => 1,
        "blocked" | "decision" => 2,
        "running" => 3,
        "in_review" => 4,
        _ => 5,
    }
}

/// Every open issue, what a delegation would make aiq do with it, and the
/// recent jobs.
pub fn work(repo: &Repo, cfg: &Config) -> Result<Value> {
    let ait = Ait::new(repo, cfg)?;
    let open = open_jobs(repo)?;
    let list = ait.call(&[
        "list",
        "--state",
        "idea,planned,ready,blocked,decision,in_review",
        "--limit",
        "500",
    ])?;
    let cap = crate::project::capacity::of_cfg(repo, cfg)?;
    let said = crate::project::capacity::decided::current(repo, &cap);
    let in_review = |id: &Value| {
        list["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p["id"] == *id && p["state"] == "in_review")
    };
    let holding = crate::points::gaps::holding(repo)?;
    let mut issues = Vec::new();
    for i in list["issues"].as_array().into_iter().flatten() {
        let id = i["id"].as_str().unwrap_or("");
        let state = i["state"].as_str().unwrap_or("");
        let job = open.iter().find(|(o, _, _)| o == id);
        let will = match (job, state) {
            (Some((_, n, k)), _) => format!("already running: job {n}, {k}"),
            (None, "ready" | "planned") if i["type"] == "review" && i["claim"].is_null() => {
                if in_review(&i["parent"]) {
                    let why = crate::project::capacity::decided::review_reason(&said, id);
                    format!("review it; not started yet: {why}")
                } else {
                    "nothing until its issue is in review again".to_string()
                }
            }
            (None, "idea" | "planned") => "frame it into child issues".to_string(),
            (None, "ready") if i["claim"]["status"] == "live" => format!(
                "nothing: {} holds it",
                i["claim"]["session"].as_str().unwrap_or("someone")
            ),
            (None, "ready") => "build it (or ask you for criteria first)".to_string(),
            (None, "blocked" | "decision") => "show you its question first".to_string(),
            (None, "in_review")
                if crate::protected::has_allow(repo, id)?
                    && crate::protected::standing(&ait, repo, cfg, id)
                        == crate::protected::Standing::Allowed =>
            {
                "allowed past its protected path: the next gate takes it".to_string()
            }
            (None, "in_review") => "review and land it on the next tick".to_string(),
            _ => String::new(),
        };
        let mut chips: Vec<String> = Vec::new();
        if let Some(p) = i["priority"].as_i64() {
            chips.push(format!("P{p}"));
        }
        if let Some((_, n, k)) = job {
            chips.push(format!("{k}: job {n}"));
        }
        if i["claim"]["status"] == "live" {
            chips.push(format!(
                "held by {}",
                i["claim"]["session"].as_str().unwrap_or("someone")
            ));
        }
        if let Some(n) = holding.get(id) {
            chips.push(format!("kept open: {n} promise(s) to check"));
        }
        let shown = if job.is_some() { "running" } else { state };
        issues.push(json!({"id": id, "title": i["title"], "state": shown, "chips": chips,
            "priority": i["priority"], "type": i["type"], "will": will, "group": board_column(shown),
            "job": job.map(|(_, n, _)| *n), "can_delegate": job.is_none() && state != "in_review"}));
    }
    // ait's board order: backlog, ready, waiting, in progress, in review;
    // within a column ait's own order (priority, rank, id), as listed.
    issues.sort_by_key(|i| i["group"].as_i64().unwrap_or(9));
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, kind, issue, state, started, ended FROM jobs WHERE project = ?1
             ORDER BY id DESC LIMIT 40",
        )
        .db()?;
    let jobs: Vec<Value> = st
        .query_map(params![repo.project], |r| {
            Ok(
                json!({"job": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?,
                "issue": r.get::<_, Option<String>>(2)?, "state": r.get::<_, String>(3)?,
                "started": r.get::<_, i64>(4)?, "ended": r.get::<_, Option<i64>>(5)?}),
            )
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(
        json!({"project": repo.project, "issues": issues, "jobs": jobs,
        "queue": queue_with_reasons(repo, &cap)?, "workers": cap.slots, "limit": cap.limit_text(), "capacity": cap.json(), "running": open.len(),
        "peak": cfg.values.get("peak_hours"), "paused": crate::peak::paused(repo)?}),
    )
}

/// What the owner may change here, the referee they may only read, and
/// the changes so far.
pub fn settings(repo: &Repo, cfg: &Config) -> Result<Value> {
    let c = db::open()?;
    let weight = crate::home::projects()?
        .into_iter()
        .find(|p| p.name == repo.project)
        .map(|p| p.weight);
    let lanes: Vec<Value> = cfg
        .values
        .iter()
        .filter(|(k, _)| k.starts_with("lane."))
        .map(|(k, v)| json!({"name": k.trim_start_matches("lane."), "value": v}))
        .collect();
    Ok(
        json!({"project": repo.project, "path": repo.root.to_string_lossy(), "weight": weight,
        "clean_room": crate::launch::clean_room(repo)?,
        "auto_promote": cfg.on("auto_promote"),
        "frame_when_idle": crate::frame::idle_enabled(cfg),
        "workers": cfg.num("workers")?,
        "machine_cap": crate::project::machine_cap()?,
        "workers_warning": cap_warning(cfg)?,
        "lanes": cfg.values.get("lanes"), "lane_list": lanes,
        "peak_hours": cfg.values.get("peak_hours"),
        "paused": crate::peak::paused(repo)?,
        "needs_you_max": cfg.num("needs_you_max")?,
        "gate": cfg.values.get("gate"), "gate_timeout_minutes": cfg.num("gate_timeout_minutes")?,
        "protected": crate::protected::protected_globs(cfg, &repo.root),
        "protected_paths": cfg.values.get("protected_paths"), "baseline": cfg.values.get("baseline"),
        "canary": {"last": db::kv_get(&c, &repo.project, "canary_last")?,
            "alarm": db::kv_get(&c, &repo.project, "canary_alarm")?.filter(|a| !a.is_empty())},
        "goal": cfg.values.get("goal"),
        "overridden": crate::controls::overridden(cfg),
        "all": crate::settings_view::rows(cfg),
        "for_hours": crate::controls::FOR_HOURS,
        "config_file": cfg.file.as_ref().map(|f| f.to_string_lossy().to_string()),
        "changes": log(&repo.project, 0, "AND kind IN ('setting', 'owner', 'allow', 'link')", 30)?}),
    )
}

fn s<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body[key]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| AiqError::usage(format!("missing \"{key}\"")))
}

/// The delegation queue, each entry with the reason the last scheduling
/// tick gave for it, or why that decision no longer applies.
fn queue_with_reasons(repo: &Repo, cap: &crate::project::capacity::Capacity) -> Result<Vec<Value>> {
    let said = crate::project::capacity::decided::current(repo, cap);
    Ok(crate::delegate::queue(repo)?
        .into_iter()
        .map(|mut e| {
            let r = match (&said, e["issue"].as_str()) {
                (Ok(d), Some(i)) => d["queued"][i].clone(),
                (Err(stale), _) => json!(stale),
                _ => Value::Null,
            };
            if !r.is_null() {
                e["reason"] = r;
            }
            e
        })
        .collect())
}

/// A warning while this project's `workers` is above the machine-wide cap:
/// raising `workers` alone then starts nothing more.
pub fn cap_warning(cfg: &Config) -> Result<Option<String>> {
    let own = cfg.num("workers")?;
    Ok(crate::project::machine_cap()?
        .filter(|cap| own > *cap as u64)
        .map(|cap| {
            format!(
                "workers is {own} but the machine-wide cap is {cap}: at most {cap} job(s) run on this PC \
                 over every project. Raise the cap here (or aiq workers {own}), or set it off."
            )
        }))
}

/// A switch on the page: the same as saving the key in All settings.
fn setting(repo: &Repo, cfg: &Config, key: &str, value: &str) -> Result<()> {
    crate::controls::set(repo, cfg, &json!({"key": key, "value": value}), false).map(|_| ())
}

fn owner(repo: &Repo, id: &str, to: &str, what: &str) -> Result<()> {
    events::append(repo, Some(id), "owner", to, json!({"reason": what}))
}

/// One dashboard action. The body is `{"do": <action>, ...}`.
pub fn act(repo: &Repo, cfg: &Config, body: &Value, lan: bool) -> Result<Value> {
    let ait = Ait::new(repo, cfg)?;
    let me = ait.as_session(OWNER);
    let on = body["on"] == true;
    match body["do"].as_str().unwrap_or("") {
        "delegate" => {
            let ids: Vec<String> = body["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            if ids.is_empty() {
                return Err(AiqError::usage("missing \"ids\""));
            }
            Ok(crate::delegate::cmd_delegate(repo, cfg, &ids, body["now"] == true)?.json)
        }
        k @ ("auto_promote" | "frame_when_idle") => {
            setting(repo, cfg, k, if on { "on" } else { "off" })?;
            Ok(json!({k: on}))
        }
        "machine_workers" => {
            crate::project::set_machine_cap(s(body, "value")?, Some(repo))?;
            Ok(json!({"machine_cap": crate::project::machine_cap()?}))
        }
        "clean_room" => {
            Ok(crate::launch::cmd_clean_room(repo, Some(if on { "on" } else { "off" }))?.json)
        }
        "pause" => Ok(crate::peak::cmd_pause(repo, true, body["reason"].as_str())?.json),
        "resume" => Ok(crate::peak::cmd_pause(repo, false, None)?.json),
        "regate" => crate::regate::regate(repo, cfg, s(body, "id")?),
        "overrule" => {
            let job = s(body, "id")?
                .parse::<i64>()
                .map_err(|_| AiqError::usage("\"id\" must be the triage job's number"))?;
            crate::triage_apply::overrule(repo, cfg, job)
        }
        "point_file_group" => crate::points::file_group(&ait, repo, s(body, "id")?),
        k @ ("point_file" | "point_later" | "point_drop" | "point_noted") => {
            crate::points::answer(&ait, repo, s(body, "id")?, &k["point_".len()..])
        }
        "approve" => crate::tooling::approve(&ait, repo, cfg, s(body, "id")?),
        "allow" => {
            let id = s(body, "id")?;
            let r = crate::project::cmd_allow(repo, cfg, id)?.json;
            owner(repo, id, "allowed", "landed past a protected path")?;
            Ok(r)
        }
        "answer" | "refuse" => {
            let id = s(body, "id")?;
            let text = s(body, "text")?;
            let refuse = body["do"] == "refuse";
            let note = if refuse {
                format!("owner: send back: {text}")
            } else {
                format!("answer: {text}")
            };
            // A worker that is gone may still hold it (a restart).
            crate::claims::free_for_owner(&ait, repo, cfg, id)?;
            me.note(id, &note)?;
            let state = ait.show(id)?["issue"]["state"].clone();
            if refuse || state == "blocked" || state == "decision" {
                me.call(&["state", id, "ready", "--reason", &note, "--force"])?;
            }
            owner(repo, id, if refuse { "refused" } else { "answered" }, text)?;
            Ok(json!({"issue": id, "state": "ready"}))
        }
        "retry" => {
            // After an aiq fault: ready again, with a fresh count of faults.
            let id = s(body, "id")?;
            crate::claims::free_for_owner(&ait, repo, cfg, id)?;
            me.call(&[
                "state",
                id,
                "ready",
                "--reason",
                "owner: try again after an aiq fault",
                "--force",
            ])?;
            owner(repo, id, "retried", "try again after an aiq fault")?;
            Ok(json!({"issue": id, "state": "ready"}))
        }
        "promote" => {
            let id = s(body, "id")?;
            let show = ait.show(id)?;
            let to = if show["criteria"].as_array().is_some_and(|c| !c.is_empty())
                && show["issue"]["state"] == "planned"
            {
                "ready"
            } else {
                "planned"
            };
            me.call(&["state", id, to, "--reason", "promoted by the owner"])?;
            owner(repo, id, "promoted", &format!("promoted to {to}"))?;
            // Promoting tooling work is the go for it too: one touch.
            if crate::tooling::matched(cfg, &repo.root, &show).is_some() {
                crate::tooling::approve(&ait, repo, cfg, id)?;
            }
            Ok(json!({"issue": id, "state": to}))
        }
        "drop" => {
            let id = s(body, "id")?;
            let why = body["text"].as_str().unwrap_or("dropped by the owner");
            crate::points::gaps::before_close(&ait, repo, id).map_err(|mut e| {
                e.message = format!(
                    "{id} is not dropped: aiq could not first file what its parent still misses \
                     ({}). Drop it again",
                    e.message
                );
                e
            })?;
            me.call(&["state", id, "dropped", "--reason", why, "--force"])?;
            crate::claims::release_dropped(&ait, repo, cfg, id)?;
            owner(repo, id, "dropped", why)?;
            Ok(json!({"issue": id, "state": "dropped"}))
        }
        "fix_link" => fix_link(repo, cfg, &ait),
        "set" => crate::controls::set(repo, cfg, body, lan),
        "stop" => crate::controls::stop(repo, body),
        "unqueue" => crate::controls::unqueue(repo, body),
        "land_now" => crate::landnow::begin(repo, cfg, s(body, "id")?, lan),
        "gate_next" => crate::batch::next::set(repo, cfg, s(body, "id")?, true),
        "gate_next_off" => crate::batch::next::set(repo, cfg, s(body, "id")?, false),
        "unpark" => crate::outcome::unpark(repo, s(body, "id")?),
        "push" => crate::controls::push(repo, cfg, body),
        "read" => {
            let job = s(body, "id")?.trim_start_matches("job ").to_string();
            let c = db::open()?;
            db::kv_set(&c, &repo.project, &format!("sample_read:{job}"), "1")?;
            events::append(
                repo,
                None,
                "owner",
                "read",
                json!({"reason": format!("read job {job}")}),
            )?;
            Ok(json!({"job": job, "read": true}))
        }
        "marker" => {
            let name = s(body, "text")?;
            let until = body["minutes"].as_i64().map(|m| now_i64() + m * 60_000);
            crate::telemetry::add_marker(repo, name, until)?;
            Ok(json!({"marker": name}))
        }
        other => Err(AiqError::usage(format!("unknown action '{other}'"))),
    }
}

/// The link card's "Delegate fix attempt": the mismatches aiq can repair
/// from what both sides say, repaired; the rest left for the owner.
fn fix_link(repo: &Repo, cfg: &Config, ait: &Ait) -> Result<Value> {
    let mut fixed = Vec::new();
    let mut left = Vec::new();
    for m in crate::views::mismatches(repo, cfg, ait)? {
        let id = m["id"].as_str().unwrap_or("");
        match m["kind"].as_str().unwrap_or("") {
            // An aiq claim nothing works under: give the issue back.
            "claim" => {
                ait.call(&["release", id, "--force"])?;
                fixed.push(json!({"id": id, "text": "released the claim no job held"}));
            }
            // Waiting for the owner, held by a worker that is gone.
            "orphan" => {
                crate::claims::free_for_owner(ait, repo, cfg, id)?;
                fixed.push(json!({"id": id, "text": "released the claim its gone worker left"}));
            }
            // In review with its branch gone: there is nothing to review.
            // Asked again first: the listing may be older than the branch.
            "branch"
                if git::commit(
                    &repo.root,
                    &format!("refs/heads/{}", crate::reconcile::task_branch(cfg, id)),
                )?
                .is_none() =>
            {
                ait.call(&[
                    "state",
                    id,
                    "ready",
                    "--reason",
                    "its task branch is gone: build it again",
                    "--force",
                ])?;
                fixed.push(json!({"id": id, "text": "sent back to ready: its branch is gone"}));
            }
            // Its branch is back: nothing to repair.
            "branch" => {}
            _ => left.push(m.clone()),
        }
    }
    events::append(
        repo,
        None,
        "link",
        "fixed",
        json!({"reason": format!("{} fixed, {} left for the owner", fixed.len(), left.len())}),
    )?;
    Ok(json!({"fixed": fixed, "left": left}))
}
