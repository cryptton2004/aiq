//! Collecting review jobs: reading a finished reviewer's verdict and
//! acting on it, and what happens when a reviewer leaves none.

use super::read;
use super::verdict::{Verdict, concrete, parse, refuted};
use super::{launch_one, remove_worktree};
use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::{git, integrate, jobs};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

fn risk_high(show: &Value) -> bool {
    show["issue"]["labels"]
        .as_array()
        .is_some_and(|l| l.iter().any(|x| x == "risk-high"))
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
        && crate::faults::look(
            j.id,
            j.pid
                .is_some_and(|p| jobs::is_ours(p, &j.token, &j.program))
                || (j.pid.is_none() && now_i64() - j.started < 60_000),
            &j.data,
        )? != crate::faults::Seen::Gone;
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
    let stops = j.data["stops"].as_i64().unwrap_or(0);
    if j.state != "exited" && held {
        return lost(ait, &me, repo, cfg, j, &g);
    }
    let why = if j.state != "exited" {
        GONE.to_string()
    } else if !held {
        "it no longer holds the review".to_string()
    } else {
        let text = std::fs::read_to_string(j.data["verdict"].as_str().unwrap_or(""));
        let mut unread: Vec<String> = Vec::new();
        let read = if j.data["mode"] == "refute" {
            let v = refuted(&text.unwrap_or_default(), &j.data["findings"]);
            let partial = strs(&j.data["partial"]);
            if v.pass && !partial.is_empty() {
                // Every finding was refuted, but the review that made them
                // never read all of the change: it cannot pass on that.
                Err(format!(
                    "every finding was refuted, but the review never read {} of the files \
                     the brief did not show",
                    partial.len()
                ))
            } else {
                Ok((v, Vec::new()))
            }
        } else {
            let log =
                std::fs::read_to_string(j.data["log"].as_str().unwrap_or("")).unwrap_or_default();
            let tip = j.data["tip"].as_str().unwrap_or("");
            let exists = |f: &str| {
                git::run(&repo.root, &["cat-file", "-e", &format!("{tip}:{f}")]).is_ok_and(|r| r.ok)
            };
            text.map_err(|_| "it wrote no verdict".to_string())
                .and_then(|t| parse(&t))
                .and_then(|v| {
                    let m = read::missing(&v.read, &j.data["unshown"], &log);
                    if m.files.is_empty() {
                        Ok((v, Vec::new()))
                    } else if !v.pass && concrete(&v.findings, &m.files, exists) {
                        // A concrete fail goes back to the builder at once;
                        // the files it left unread are remembered.
                        Ok((v, m.files))
                    } else {
                        unread = m.files.clone();
                        Err(m.why())
                    }
                })
        };
        // A verdict that left files unread, the first time: the review runs
        // again with those files' diff in its brief, uncharged. The spend
        // of the first run stays on its job.
        if let Err(w) = &read
            && !unread.is_empty()
            && j.data["supplied"].as_array().is_none_or(|a| a.is_empty())
        {
            set_state(j.id, "failed")?;
            me.call(&["release", rid, "--gen", &g])?;
            let rev = ait.show(rid)?;
            let mut r = launch_one(
                ait,
                repo,
                cfg,
                &rev["issue"],
                j.attempt + 1,
                stops,
                None,
                &unread,
            )?;
            r["state"] = json!("resumed");
            r["reason"] = json!(format!("{w}; reviewed again with their diff in the brief"));
            return Ok(r);
        }
        match read {
            Ok((v, partial)) => return verdict_done(ait, &me, repo, cfg, j, &g, &v, &partial),
            Err(w) => match j.data["why"].as_str().filter(|w| !w.is_empty()) {
                Some(e) => format!("{w} ({e})"),
                None => w,
            },
        }
    };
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
        &[],
    )?;
    r["state"] = json!("resumed");
    r["reason"] = json!(why);
    Ok(r)
}

#[allow(clippy::too_many_arguments)]
fn verdict_done(
    ait: &Ait,
    me: &Ait,
    repo: &Repo,
    cfg: &Config,
    j: &Open,
    g: &str,
    v: &Verdict,
    partial: &[String],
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
    // The job is marked collected only once the tracker took the verdict:
    // a tracker call that fails or times out leaves it to be collected
    // again, and the review's live state says what already happened.
    let was = me.fresh(&["show", rid])?["issue"]["state"]
        .as_str()
        .unwrap_or("")
        .to_string();
    // Points for later go to the owner once, whatever the verdict: the
    // first collect of this verdict (the review is still open) records
    // them.
    let later: Vec<String> = if v.pass {
        v.findings
            .iter()
            .filter(|f| !f.starts_with("scope |"))
            .chain(&v.followups)
            .cloned()
            .collect()
    } else {
        v.followups.clone()
    };
    let points = if was == "done" || was == "dropped" {
        0
    } else {
        crate::points::record(repo, parent, rid, j.id, &later)?
    };
    if v.pass {
        if was != "done" {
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
        }
        set_state(j.id, "ok")?;
        events::append(
            repo,
            Some(rid),
            "verify",
            "passed",
            json!({"job": j.id, "parent": parent, "findings": v.findings,
                "followups": v.followups, "points": points}),
        )?;
        return Ok(
            json!({"issue": rid, "kind": "verify", "parent": parent, "job": j.id,
            "state": "passed", "summary": summary, "findings": v.findings,
            "followups": v.followups, "points": points}),
        );
    }
    // High risk (§16, item 5): a second blind pass tries to disprove each
    // finding before a fail can stand.
    if j.data["mode"] != "refute" && was != "dropped" && risk_high(&ait.show(parent)?) {
        set_state(j.id, "ok")?;
        let rev = ait.show(rid)?;
        let mut r = launch_one(
            ait,
            repo,
            cfg,
            &rev["issue"],
            1,
            0,
            Some((&v.findings, partial)),
            &[],
        )?;
        r["state"] = json!("refuting");
        return Ok(r);
    }
    if was != "dropped" {
        me.note(rid, &format!("changes requested: {summary}{findings}"))?;
        me.state(rid, "dropped", &format!("changes requested: {summary}"))?;
    }
    crate::claims::release_dropped(ait, repo, cfg, rid)?;
    // A repeat is a fail that upholds an earlier round's finding; new
    // findings go back to the builder.
    let held =
        crate::review_history::held(&crate::review_history::rounds(repo, parent)?, &v.earlier);
    let mut msg: String = format!("{summary}; findings:{findings}")
        .chars()
        .take(1400)
        .collect();
    if !held.is_empty() {
        msg.push_str(&format!(
            "; {}{}",
            crate::review_history::STILL_HOLD,
            held.join(", ")
        ));
    }
    // Sent back once only: a collect that is repeated after the parent
    // already left review does not refuse it again.
    let row = if ait.fresh(&["show", parent])?["issue"]["state"] == "in_review" {
        integrate::rework(ait, repo, cfg, parent, "review", &msg, false)?
    } else {
        json!({"issue": parent, "to": ait.show(parent)?["issue"]["state"]})
    };
    set_state(j.id, "ok")?;
    events::append(
        repo,
        Some(rid),
        "verify",
        "failed",
        json!({"job": j.id, "parent": parent, "summary": summary, "findings": v.findings,
            "held": held, "unread": partial, "followups": v.followups, "points": points}),
    )?;
    Ok(
        json!({"issue": rid, "kind": "verify", "parent": parent, "job": j.id,
        "state": "changes requested", "summary": summary, "findings": v.findings,
        "to": row["to"]}),
    )
}

/// Why a review whose worker vanished stopped.
const GONE: &str = "the worker process is gone (a crash, a reboot or an aiq update)";

/// A review whose worker vanished: aiq's fault, not the work's. Started
/// again uncharged, until `fault_retries` such faults park the review.
fn lost(ait: &Ait, me: &Ait, repo: &Repo, cfg: &Config, j: &Open, g: &str) -> Result<Value> {
    let rid = j.issue.as_str();
    crate::faults::mark(j.id, "interrupted", GONE)?;
    events::append(
        repo,
        Some(rid),
        "verify",
        "aiq-error",
        json!({"job": j.id, "reason": GONE}),
    )?;
    let n = crate::faults::count(repo, "verify", rid)?;
    if n > cfg.num("fault_retries")? as i64 {
        let reason = crate::faults::parked_reason("review", n, GONE);
        me.state(rid, "blocked", &reason)?;
        return Ok(
            json!({"issue": rid, "kind": "verify", "job": j.id, "state": "parked", "reason": reason}),
        );
    }
    me.call(&["release", rid, "--gen", g])?;
    let rev = ait.show(rid)?;
    let stops = j.data["stops"].as_i64().unwrap_or(0);
    let mut r = launch_one(
        ait,
        repo,
        cfg,
        &rev["issue"],
        j.attempt + 1,
        stops,
        None,
        &[],
    )?;
    r["state"] = json!("resumed");
    r["reason"] = json!(format!("{GONE}; not charged to the work"));
    Ok(r)
}
