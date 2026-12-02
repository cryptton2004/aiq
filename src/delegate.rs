//! `aiq delegate <ID>...` (design §15, slice S7): the owner hands issues to
//! aiq in one step, whatever their state. aiq derives the job from the
//! state:
//!
//! - idea or planned: a frame job (the order is the approval);
//! - ready: a build (rework resumes the builder's session, as dispatch does);
//! - in review: its review runs on the next tick (reviews go first anyway);
//! - blocked for the owner, or without criteria: it waits on the owner,
//!   with the one question, instead of starting anything.
//!
//! A delegation is an owner order: it is not limited by lanes or `workers`,
//! only by `burst_max` (default 10) jobs running on the machine. The
//! peak-hours window and `aiq pause` still apply unless `--now`. Every
//! delegation is an event (`kind = delegate`).

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use crate::output::Output;
use crate::{frame, launch};
use serde_json::{Value, json};

fn running() -> Result<usize> {
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE state IN ('starting', 'running')",
            [],
            |r| r.get(0),
        )
        .db()?;
    Ok(usize::try_from(n).unwrap_or(0))
}

pub fn cmd_delegate(repo: &Repo, cfg: &Config, ids: &[String], now: bool) -> Result<Output> {
    if !crate::dispatch::enabled(cfg) {
        return Err(AiqError::config("delegating needs an engine")
            .next("set engine.claude = <command> in tools/aiq/default.cfg"));
    }
    if !now
        && let Some(why) = crate::holds::launch_hold(repo, cfg, cfg.number("timeout.build", 150)?)?
    {
        return Err(AiqError::new("BUSY", format!("not now: {why}"))
            .next("aiq delegate <ID> --now to start anyway"));
    }
    let ait = Ait::new(repo, cfg)?;
    let burst = cfg.number("burst_max", 10)? as usize;
    let mut rows = Vec::new();
    for id in ids {
        let row = if running()? >= burst {
            json!({"issue": id, "state": "waiting",
                "reason": format!("{burst} jobs already run on this machine (burst_max)")})
        } else {
            one(&ait, repo, cfg, id)?
        };
        events::append(
            repo,
            Some(id),
            "delegate",
            row["state"].as_str().unwrap_or(""),
            json!({"by": "owner", "row": row}),
        )?;
        rows.push(row);
    }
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
    Ok(Output::new(json!({"delegated": rows}), text))
}

fn waits(id: &str, why: &str) -> Value {
    json!({"issue": id, "state": "waits on you", "reason": why})
}

fn one(ait: &Ait, repo: &Repo, cfg: &Config, id: &str) -> Result<Value> {
    let show = ait.show(id)?;
    let issue = &show["issue"];
    let state = issue["state"].as_str().unwrap_or("");
    // Blocked for the owner: the question comes first, whoever holds it.
    if matches!(state, "blocked" | "decision") {
        return Ok(waits(
            id,
            issue["reason"].as_str().unwrap_or("it is blocked"),
        ));
    }
    if show["claim"]["status"] == "live" {
        return Ok(json!({"issue": id, "state": "busy",
            "reason": format!("claimed by {}", show["claim"]["session"].as_str().unwrap_or(""))}));
    }
    let criteria = show["criteria"].as_array().is_some_and(|c| !c.is_empty());
    Ok(match state {
        "idea" | "planned" => {
            let mut r = frame::launch_one(ait, repo, cfg, &show, "plan")?;
            r["state"] = json!("framing");
            r
        }
        "ready" if !criteria => waits(id, "it has no criteria: what proves it is done?"),
        "ready" => {
            if let Some(q) = frame::open_question(&show) {
                return Ok(waits(id, &q));
            }
            let back = launch::rework(ait, repo, cfg, id)?;
            let mut r = launch::launch(ait, repo, cfg, id, 0, back.as_ref())?;
            r["state"] = json!(if back.is_some() { "rework" } else { "building" });
            r
        }
        "in_review" => json!({"issue": id, "state": "queued",
            "reason": "its review runs on the next tick"}),
        other => json!({"issue": id, "state": "nothing to do", "reason": format!("it is {other}")}),
    })
}
