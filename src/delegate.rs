//! `aiq delegate <ID>...` (design §15): the owner hands issues to aiq in
//! one step, whatever their state. The ids go into aiq's queue for the
//! project (kept in aiq.db, shown on the dashboard) and the command returns
//! at once: nothing is claimed until a worker slot starts the job. Each
//! tick, after reviews, the queue takes the free slots first, in the order
//! given. The job comes from the state:
//!
//! - idea or planned: a frame job (the order is the approval);
//! - ready: a build (rework resumes the builder's session, as dispatch does);
//! - in review: not queued: its review runs on the next tick anyway;
//! - blocked for the owner, or without criteria, or with an open question:
//!   not queued, it waits on the owner with the one question.
//!
//! Delegations use the project's `workers` like every other job. A claim
//! ait refuses at its WIP limit leaves the id queued for the next free
//! slot. Peak hours and `aiq pause` hold the queue unless it was delegated
//! with `--now`. An issue that leaves the queue's states (done, dropped,
//! blocked) leaves the queue. Every delegation is an event
//! (`kind = delegate`).

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db;
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::output::Output;
use crate::{frame, launch};
use serde_json::{Value, json};

const KEY: &str = "delegated";

/// The project's queue, oldest first: `{issue, now, at}`.
pub fn queue(repo: &Repo) -> Result<Vec<Value>> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, KEY)?
        .and_then(|v| serde_json::from_str::<Vec<Value>>(&v).ok())
        .unwrap_or_default())
}

fn save(repo: &Repo, q: &[Value]) -> Result<()> {
    let c = db::open()?;
    db::kv_set(&c, &repo.project, KEY, &Value::from(q.to_vec()).to_string())
}

fn take_out(repo: &Repo, id: &str) -> Result<()> {
    let mut q = queue(repo)?;
    q.retain(|e| e["issue"] != id);
    save(repo, &q)
}

pub fn cmd_delegate(repo: &Repo, cfg: &Config, ids: &[String], now: bool) -> Result<Output> {
    if !crate::dispatch::enabled(cfg) {
        return Err(AiqError::config("delegating needs an engine")
            .next("set engine.claude = <command> in tools/aiq/default.cfg"));
    }
    let ait = Ait::new(repo, cfg)?;
    let hold = if now {
        None
    } else {
        crate::holds::launch_hold(repo, cfg, cfg.num("timeout.build")?)?
    };
    let mut q = queue(repo)?;
    let mut rows = Vec::new();
    for id in ids {
        let row = match check(&ait, id)? {
            Some(row) => row,
            None => {
                match q.iter_mut().find(|e| e["issue"] == id.as_str()) {
                    Some(e) => e["now"] = json!(e["now"] == true || now),
                    None => q.push(json!({"issue": id, "now": now, "at": now_i64()})),
                }
                let reason = match &hold {
                    Some(h) => format!(
                        "queued; starts after this: {h} (aiq delegate {id} --now to start anyway)"
                    ),
                    None => "queued; it starts when a worker is free".to_string(),
                };
                json!({"issue": id, "state": "queued", "reason": reason})
            }
        };
        events::append(
            repo,
            Some(id),
            "delegate",
            row["state"].as_str().unwrap_or(""),
            json!({"by": "owner", "now": now, "row": row}),
        )?;
        rows.push(row);
    }
    save(repo, &q)?;
    let text: String = rows
        .iter()
        .map(|r| {
            format!(
                "{}: {}{}\n",
                r["issue"].as_str().unwrap_or(""),
                r["state"].as_str().unwrap_or(""),
                r["reason"]
                    .as_str()
                    .map(|w| format!(" ({w})"))
                    .unwrap_or_default()
            )
        })
        .collect();
    Ok(Output::new(
        json!({"delegated": rows, "queue": queue(repo)?}),
        text,
    ))
}

fn waits(id: &str, why: &str) -> Value {
    json!({"issue": id, "state": "waits on you", "reason": why})
}

/// Why `id` is not queued (a row), or `None` when it is a job for a worker.
fn check(ait: &Ait, id: &str) -> Result<Option<Value>> {
    let show = ait.show(id)?;
    let issue = &show["issue"];
    let state = issue["state"].as_str().unwrap_or("");
    // Blocked for the owner: the question comes first, whoever holds it.
    if matches!(state, "blocked" | "decision") {
        return Ok(Some(waits(
            id,
            issue["reason"].as_str().unwrap_or("it is blocked"),
        )));
    }
    let criteria = show["criteria"].as_array().is_some_and(|c| !c.is_empty());
    Ok(match state {
        "idea" | "planned" => None,
        "ready" if !criteria => Some(waits(id, "it has no criteria: what proves it is done?")),
        "ready" => frame::open_question(&show).map(|q| waits(id, &q)),
        "in_review" => Some(json!({"issue": id, "state": "in review",
            "reason": "its review runs on the next tick"})),
        other => {
            Some(json!({"issue": id, "state": "nothing to do", "reason": format!("it is {other}")}))
        }
    })
}

/// The queue's rows while no slot is free.
pub fn waiting(repo: &Repo, why: &str) -> Result<Vec<Value>> {
    Ok(queue(repo)?
        .iter()
        .map(|e| json!({"issue": e["issue"], "state": "queued", "reason": why}))
        .collect())
}

/// Whether ait says the issue does not exist.
pub fn gone(e: &crate::error::AiqError) -> bool {
    e.details.as_ref().is_some_and(|d| d["code"] == "NOT_FOUND")
}

/// Starts queued delegations in up to `slots` free worker slots, oldest
/// first. While `hold` (peak hours, a pause) applies, only `--now` ones
/// start. A row with `"wip": true` means ait refused a claim at its WIP
/// limit: nothing more starts this tick.
pub fn start(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    slots: usize,
    hold: Option<&str>,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut started = 0;
    for e in queue(repo)? {
        let id = e["issue"].as_str().unwrap_or("").to_string();
        // One entry's error is that entry's: the rest of the queue goes on.
        let looked = check(ait, &id).and_then(|c| Ok((c, ait.show(&id)?)));
        let (left, show) = match looked {
            Ok(v) => v,
            Err(err) if gone(&err) => {
                let why = "ait no longer has this issue";
                (
                    Some(json!({"issue": id, "state": "gone", "reason": why})),
                    Value::Null,
                )
            }
            Err(err) => {
                rows.push(json!({"issue": id, "state": "error", "reason": err.message}));
                continue;
            }
        };
        if let Some(row) = left {
            // Done, dropped, in review or waiting on the owner: not a job
            // for a worker any more.
            take_out(repo, &id)?;
            events::append(repo, Some(&id), "delegate", "left", json!({"row": row}))?;
            rows.push(row);
            continue;
        }
        let queued = |why: String| json!({"issue": id, "state": "queued", "reason": why});
        if show["claim"]["status"] == "live" {
            let by = show["claim"]["session"].as_str().unwrap_or("");
            rows.push(queued(format!(
                "claimed by {by}; it starts once given back"
            )));
            continue;
        }
        // `--now` passes the owner's own holds, not an engine that refuses.
        if let Some(h) = crate::holds::engine_hold()? {
            rows.push(queued(h));
            continue;
        }
        if let Some(h) = hold.filter(|_| e["now"] != true) {
            rows.push(queued(format!(
                "{h} (delegate it with --now to start anyway)"
            )));
            continue;
        }
        if started >= slots {
            rows.push(queued(
                "every worker is busy; it starts at the next free slot".into(),
            ));
            continue;
        }
        let ready = show["issue"]["state"] == "ready";
        let r = if ready {
            match crate::waits::waiting(ait, repo, cfg, &id) {
                Ok(Some(why)) => {
                    rows.push(queued(why));
                    continue;
                }
                Ok(None) => launch::rework(ait, repo, cfg, &id).and_then(|back| {
                    launch::launch(ait, repo, cfg, &id, -1, back.as_ref()).map(|mut r| {
                        r["state"] = json!(if back.is_some() { "rework" } else { "building" });
                        r
                    })
                }),
                Err(e) => Err(e),
            }
        } else {
            frame::launch_one(ait, repo, cfg, &show, "plan").map(|mut r| {
                r["state"] = json!("framing");
                r
            })
        };
        match r {
            Ok(mut r) => {
                r["reason"] = json!("delegated by the owner");
                take_out(repo, &id)?;
                events::append(repo, Some(&id), "delegate", "started", json!({"row": r}))?;
                started += 1;
                rows.push(r);
            }
            Err(err) if crate::ait::is_wip_limit(&err) => {
                let mut r = frame::wip_row(&id, &err);
                r["wip"] = json!(true);
                rows.push(r);
                // ait takes no claim now: the rest stays queued.
                rows.extend(
                    queue(repo)?
                        .iter()
                        .skip_while(|q| q["issue"] != id.as_str())
                        .skip(1)
                        .map(|q| json!({"issue": q["issue"], "state": "queued", "reason": "ait's WIP limit is full"})),
                );
                break;
            }
            Err(err) => {
                // Stays queued; the reason shows on the dashboard.
                events::append(
                    repo,
                    Some(&id),
                    "error",
                    "error",
                    json!({"reason": err.message, "code": err.code, "delegated": true}),
                )?;
                rows.push(json!({"issue": id, "state": "error", "reason": err.message}));
            }
        }
    }
    Ok(rows)
}
