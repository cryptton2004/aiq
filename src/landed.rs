//! The one place that moves main from the publish queue and records it.
//!
//! Three callers drain the queue: the start of an integration pass, the
//! publish right after a green gate, and `aiq land`. Each may publish
//! entries other than its own, so the record is made here, for every
//! publish, never by the caller. Before main moves, the range and the
//! caller are written down (`publishing`); after it moved, every issue
//! whose merge is on main's first-parent line in that range gets one
//! `publish published` event (`by` = tick, gate or land). A crash between
//! the move and the record is finished by the next drain. A commit landed
//! by hand that names no issue records nothing.
//!
//! Enqueue and drain happen under one hold of the publish lock, so no other
//! caller can drain an entry between them.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::output::{Output, line};
use crate::publish::{self, Verdict};
use crate::queue::{self, Lock};
use crate::{git, jobs, proof};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PENDING: &str = "publishing";

/// The publish lock, waited for up to `wait` (the publish right after a
/// green gate should not fail on a drain that holds it for a moment).
pub fn lock_wait(repo: &Repo, wait: Duration) -> Result<Lock> {
    let deadline = Instant::now() + wait;
    loop {
        match queue::lock(repo) {
            Ok(l) => return Ok(l),
            Err(e) if e.code == "BUSY" && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
}

/// One pass over the queue, oldest first, under the held lock. Main is
/// linear, so a held entry holds every entry behind it.
pub fn drain(repo: &Repo, cfg: &Config, _held: &Lock, by: &str) -> Result<Value> {
    finish_pending(repo, cfg)?;
    let mut results = Vec::new();
    let mut blocked_by: Option<String> = None;
    for e in queue::list(repo)? {
        let subject = git::subject(&repo.root, &e.sha).unwrap_or_default();
        let mut row = json!({"sha": e.sha, "subject": subject, "ref": e.refname});
        if let Some(b) = &blocked_by {
            row["state"] = json!("behind");
            row["behind"] = json!(b);
            results.push(row);
            continue;
        }
        let from = publish::main_sha(repo, cfg)?;
        pending(repo, Some(&json!({"from": from, "to": e.sha, "by": by})))?;
        let r = publish::publish(repo, cfg, &e.sha);
        match r? {
            Ok(p) => {
                jobs::fault("before_record");
                let ids = record(repo, &p.from, &p.to, by)?;
                pending(repo, None)?;
                queue::remove(repo, &e)?;
                row["state"] = json!("published");
                row["from"] = json!(p.from);
                row["to"] = json!(p.to);
                row["how"] = json!(p.how);
                row["issues"] = json!(ids);
                if !p.missing.is_empty() {
                    row["missing"] = json!(p.missing);
                }
            }
            Err(Verdict::Done) => {
                pending(repo, None)?;
                queue::remove(repo, &e)?;
                row["state"] = json!("done");
            }
            Err(v @ Verdict::Stale { .. }) => {
                pending(repo, None)?;
                queue::remove(repo, &e)?;
                queue::merge(&mut row, queue::verdict_json(&v));
                row["state"] = json!("dropped");
            }
            Err(v) => {
                pending(repo, None)?;
                queue::merge(&mut row, queue::verdict_json(&v));
                blocked_by = Some(e.sha.clone());
            }
        }
        results.push(row);
    }
    Ok(json!({ "main": publish::main_sha(repo, cfg)?, "results": results }))
}

fn pending(repo: &Repo, v: Option<&Value>) -> Result<()> {
    let c = db::open()?;
    match v {
        Some(v) => db::kv_set(&c, &repo.project, PENDING, &v.to_string()),
        None => {
            c.execute(
                "DELETE FROM kv WHERE project = ?1 AND key = ?2",
                rusqlite::params![repo.project, PENDING],
            )
            .db()?;
            Ok(())
        }
    }
}

/// A publish whose record was cut off (a crash between the move of main
/// and its events): recorded now if main has it, forgotten if not.
fn finish_pending(repo: &Repo, cfg: &Config) -> Result<()> {
    let c = db::open()?;
    let Some(p) = db::kv_get(&c, &repo.project, PENDING)?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
    else {
        return Ok(());
    };
    let (from, to) = (
        p["from"].as_str().unwrap_or(""),
        p["to"].as_str().unwrap_or(""),
    );
    let main = publish::main_sha(repo, cfg)?;
    if !to.is_empty()
        && !from.is_empty()
        && git::is_ancestor(&repo.root, to, &main)?
        && git::is_ancestor(&repo.root, from, to)?
    {
        record(repo, from, to, p["by"].as_str().unwrap_or("tick"))?;
    }
    pending(repo, None)
}

/// One `publish published` event per issue whose merge is on the
/// first-parent line from `from` to `to`, oldest first; written once per
/// issue and merge. Returns the issue ids.
pub fn record(repo: &Repo, from: &str, to: &str, by: &str) -> Result<Vec<String>> {
    let range = format!("{from}..{to}");
    let r = git::run(
        &repo.root,
        &[
            "log",
            "--first-parent",
            "--merges",
            "--reverse",
            "-z",
            "--format=%H%n%B",
            &range,
        ],
    )?;
    if !r.ok {
        return Err(AiqError::git(format!("git log failed: {}", r.stderr)));
    }
    let mut found: Vec<(String, String)> = Vec::new();
    for rec in git::split_z(&r.stdout) {
        if let Some((sha, msg)) = rec.split_once('\n')
            && let Some(id) = proof::issue_id(msg)
        {
            found.push((id, sha.trim().to_string()));
        }
    }
    let n = found.len();
    for (id, merge) in &found {
        crate::outcome::record(
            repo,
            id,
            "publish",
            "published",
            &format!("published|{merge}"),
            json!({"merge": merge, "batch": n, "by": by}),
        )?;
        crate::outcome::settled(repo, id)?;
    }
    Ok(found.into_iter().map(|(id, _)| id).collect())
}

/// `aiq land <rev>`: queue a commit and publish what the queue can.
pub fn cmd_land(repo: &Repo, cfg: &Config, rev: &str) -> Result<Output> {
    let sha = git::commit(&repo.root, rev)?
        .ok_or_else(|| AiqError::new("NOT_FOUND", format!("'{rev}' is not a commit")))?;
    let short = &sha[..10.min(sha.len())];
    let c = publish::check(repo, cfg, &sha)?;
    match &c.verdict {
        Verdict::Done => {
            return Err(AiqError::new(
                "NOTHING_TO_DO",
                format!("{short} is already on {}", cfg.main_branch),
            ));
        }
        Verdict::Stale { reason } => {
            return Err(
                AiqError::new("NOT_FAST_FORWARD", format!("cannot land {rev}: {reason}")).next(
                    format!("rebase it onto {} and land it again", cfg.main_branch),
                ),
            );
        }
        _ => {}
    }
    let lock = queue::lock(repo)?;
    let (entry, queued) = queue::add(repo, &sha)?;
    let pass = drain(repo, cfg, &lock, "land")?;
    drop(lock);
    let row = pass["results"]
        .as_array()
        .and_then(|rs| rs.iter().find(|r| r["sha"] == entry.sha))
        .cloned()
        .unwrap_or_else(|| json!({"sha": sha, "state": "queued"}));
    let state = row["state"].as_str().unwrap_or("queued").to_string();
    let mut text = match state.as_str() {
        "published" | "done" => format!("published {short} to {}", cfg.main_branch),
        "held" => {
            let mut t = format!("held {short}: {}", row["reason"].as_str().unwrap_or(""));
            for p in row["paths"].as_array().into_iter().flatten() {
                t.push_str(&format!(
                    "\n  path: {}",
                    line(p.as_str().unwrap_or(""), 200)
                ));
            }
            t.push_str(
                "\nIt stays queued and publishes on the next tick once those paths are clean.",
            );
            t.push_str("\nNEXT: aiq tick");
            t
        }
        "behind" => format!(
            "queued {short} behind a held publish ({})\nNEXT: aiq status",
            row["behind"].as_str().unwrap_or("")
        ),
        s => format!("{s} {short}"),
    };
    if !queued {
        text = format!("(already queued)\n{text}");
    }
    let mut j = row;
    j["queued"] = json!(queued);
    j["main"] = pass["main"].clone();
    Ok(Output::new(j, text))
}
