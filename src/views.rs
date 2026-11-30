//! The Bridge and job views of `aiq serve` (design §13): every number is a
//! query over aiq.db, git or the project's own ait, computed here.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::git;
use rusqlite::params;
use serde_json::{Value, json};
use std::time::Instant;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

fn one(sql: &str, project: &str, since: i64) -> Result<i64> {
    let c = db::open()?;
    c.query_row(sql, params![project, since], |r| r.get::<_, Option<i64>>(0))
        .db()
        .map(|v| v.unwrap_or(0))
}

fn median(mut v: Vec<i64>) -> Option<i64> {
    v.sort_unstable();
    (!v.is_empty()).then(|| v[v.len() / 2])
}

/// Claim-to-publish times (ms) of the issues published since `since`.
fn lead_times(project: &str, since: i64) -> Result<Vec<i64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT p.at_ms - (SELECT MIN(started) FROM jobs j WHERE j.project = p.project
                 AND j.kind = 'build' AND j.issue = p.issue)
             FROM events p WHERE p.project = ?1 AND p.kind = 'publish' AND p.to_state = 'published'
               AND p.at_ms >= ?2",
        )
        .db()?;
    let v = st
        .query_map(params![project, since], |r| r.get::<_, Option<i64>>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(v.into_iter().flatten().filter(|d| *d >= 0).collect())
}

fn mins(ms: i64) -> String {
    let m = ms / 60_000;
    if m >= 60 {
        format!("{}h {:02}m", m / 60, m % 60)
    } else {
        format!("{m}m")
    }
}

/// Whether aiq and the project's ait agree (the Bridge's link card).
pub fn link(repo: &Repo, cfg: &Config) -> Result<Value> {
    let t = Instant::now();
    let ait = Ait::new(repo, cfg)?;
    let version = ait.call(&["version"]);
    let ms = t.elapsed().as_millis();
    let c = db::open()?;
    let Ok(version) = version else {
        let last = db::kv_get(&c, &repo.project, "ait_last_ok")?;
        return Ok(json!({"project": repo.project, "state": "unreachable",
            "version": null, "latency_ms": ms, "last_ok": last, "mismatches": []}));
    };
    db::kv_set(&c, &repo.project, "ait_last_ok", &now_i64().to_string())?;
    Ok(
        json!({"project": repo.project, "state": "", "version": version["version"],
        "latency_ms": ms, "last_ok": now_i64(), "mismatches": mismatches(repo, cfg, &ait)?}),
    )
    .map(|mut v: Value| {
        let n = v["mismatches"].as_array().map_or(0, Vec::len);
        v["state"] = json!(if n == 0 { "in sync" } else { "mismatch" });
        v
    })
}

/// Where aiq's records and ait's disagree: a job running for an issue whose
/// claim is not that job's, an aiq claim with no job, an issue in review
/// with no task branch.
pub fn mismatches(repo: &Repo, cfg: &Config, ait: &Ait) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, session FROM jobs WHERE project = ?1 AND kind = 'build'
             AND state IN ('starting', 'running')",
        )
        .db()?;
    let open: Vec<(i64, String, String)> = st
        .query_map(params![repo.project], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut out = Vec::new();
    for (job, id, session) in &open {
        let show = ait.show(id)?;
        if !(show["claim"]["session"] == session.as_str() && show["claim"]["status"] == "live") {
            out.push(json!({"id": id, "kind": "job", "job": job,
                "text": format!("job {job} runs as {session}, but ait's claim is {} {}",
                    show["claim"]["session"].as_str().unwrap_or("none"),
                    show["claim"]["status"].as_str().unwrap_or(""))}));
        }
    }
    let prefix = format!("{}build-", cfg.get("session_prefix", "aiq-"));
    let claimed = ait.call(&["list", "--claimed", "--limit", "500"])?;
    for i in claimed["issues"].as_array().into_iter().flatten() {
        let id = i["id"].as_str().unwrap_or("");
        let by = i["claim"]["session"].as_str().unwrap_or("");
        if by.starts_with(&prefix) && i["state"] == "ready" && !open.iter().any(|(_, o, _)| o == id)
        {
            out.push(json!({"id": id, "kind": "claim",
                "text": format!("claimed by {by}, but no aiq job runs for it")}));
        }
    }
    for i in ait.in_review()? {
        let id = i["id"].as_str().unwrap_or("");
        let branch = crate::reconcile::task_branch(cfg, id);
        if i["type"] != "review"
            && git::commit(&repo.root, &format!("refs/heads/{branch}"))?.is_none()
        {
            out.push(json!({"id": id, "kind": "branch",
                "text": format!("in review, but {branch} is gone")}));
        }
    }
    Ok(out)
}

pub fn bridge(repo: &Repo, cfg: &Config) -> Result<Value> {
    let p = repo.project.as_str();
    let now = now_i64();
    let status = crate::status::status(repo, cfg, false)?.json;
    let ait = Ait::new(repo, cfg)?;
    let waits = crate::views_work::waits(repo, cfg)?["items"]
        .as_array()
        .map_or(0, Vec::len);
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, kind, issue, started, data, state FROM jobs WHERE project = ?1
             AND state IN ('starting', 'running', 'paused') ORDER BY started",
        )
        .db()?;
    let lanes: Vec<Value> = st
        .query_map(params![p], |r| {
            let data: String = r.get(4)?;
            let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            let started: i64 = r.get(3)?;
            Ok(
                json!({"job": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?,
                "issue": r.get::<_, Option<String>>(2)?, "state": r.get::<_, String>(5)?,
                "engine": d["engine"], "model": d["model"], "lane": d["lane"],
                "elapsed": mins(now - started), "elapsed_ms": now - started,
                "limit_ms": d["timeout_min"].as_i64().unwrap_or(150) * 60_000}),
            )
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let workers = cfg.number("workers", 2)?;
    let in_review = ait.in_review()?.len();
    let red = &status["main_red"];
    let tiles = vec![
        json!({"label": "Main", "value": status["main"]["sha"].as_str().unwrap_or("").chars().take(8).collect::<String>(),
            "note": status["main"]["subject"], "tone": if red.is_null() { "ok" } else { "bad" }}),
        json!({"label": "aiq run", "value": status["run"]["minutes_ago"].as_u64().map_or("never".to_string(), |m| format!("{m} min ago")),
            "note": "last tick", "tone": if status["run"]["stale"] == true { "bad" } else { "ok" }}),
        json!({"label": "Builders", "value": format!("{} / {workers}", lanes.iter().filter(|l| l["kind"] == "build" && l["state"] != "paused").count()),
            "note": format!("{} jobs of every kind", lanes.len()), "tone": "plain"}),
        json!({"label": "Waits on me", "value": waits, "note": format!("builds pause at {}", cfg.number("needs_you_max", 5)?),
            "tone": if waits > 0 { "warn" } else { "ok" }}),
        json!({"label": "In review", "value": in_review, "note": "submitted, waiting to land", "tone": "plain"}),
        json!({"label": "Main gate", "value": if red.is_null() { "green" } else { "red" },
            "note": if red.is_null() { "no shared red".to_string() } else { format!("fix: {}", red["bug"].as_str().unwrap_or("")) },
            "tone": if red.is_null() { "ok" } else { "bad" }}),
        json!({"label": "Dispatch", "value": if status["paused"].is_null() { "running" } else { "paused" },
            "note": cfg.values.get("peak_hours").map_or("peak hours off".to_string(), |w| format!("peak {w}")),
            "tone": if status["paused"].is_null() { "ok" } else { "warn" }}),
        json!({"label": "Canary", "value": if status["needs_you"].as_array().is_some_and(|a| a.iter().any(|n| n["kind"] == "canary")) { "ALARM" } else { "ok" },
            "note": "the gate fails a known-bad tree", "tone": "plain"}),
    ];
    let pubs = |since: i64| {
        one(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'publish' AND to_state = 'published' AND at_ms >= ?2",
            p,
            since,
        )
    };
    let refused = |since: i64| {
        one(
            "SELECT COUNT(DISTINCT issue) FROM events WHERE project = ?1 AND kind = 'integrate' AND to_state = 'refused' AND at_ms >= ?2",
            p,
            since,
        )
    };
    let tokens = |since: i64| {
        one(
            "SELECT SUM(COALESCE(tokens_in,0) + COALESCE(tokens_out,0)) FROM jobs WHERE project = ?1 AND started >= ?2",
            p,
            since,
        )
    };
    let week = now - 7 * DAY;
    let (p7, r7, t7) = (pubs(week)?, refused(week)?, tokens(week)?);
    let lead = median(lead_times(p, week)?);
    let measures = vec![
        json!({"name": "Publishes", "now": p7, "target": "steady", "note": "7 days"}),
        json!({"name": "Tokens per publish", "now": if p7 > 0 { (t7 / p7).to_string() } else { "-".into() }, "target": "30% below baseline"}),
        json!({"name": "Redo rate", "now": if p7 + r7 > 0 { format!("{}%", r7 * 100 / (p7 + r7)) } else { "-".into() }, "target": "falling"}),
        json!({"name": "Lead time", "now": lead.map_or("-".to_string(), mins), "target": "claim to publish"}),
        json!({"name": "Main red recovery", "now": recovery(p, week)?.map_or("-".to_string(), mins), "target": "under 1 h"}),
    ];
    let day = now - DAY;
    let mut hours = Vec::new();
    for h in 0..24 {
        let a = day + h * HOUR;
        let q = |sql: &str| -> Result<i64> {
            let c = db::open()?;
            c.query_row(sql, params![p, a, a + HOUR], |r| r.get(0)).db()
        };
        hours.push(json!({
            "published": q("SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'publish' AND to_state = 'published' AND at_ms >= ?2 AND at_ms < ?3")?,
            "refused": q("SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'integrate' AND to_state = 'refused' AND at_ms >= ?2 AND at_ms < ?3")?,
            "jobs": q("SELECT COUNT(*) FROM jobs WHERE project = ?1 AND started < ?3 AND COALESCE(ended, ?3) >= ?2")?,
        }));
    }
    let markers = log(p, day, "AND kind IN ('setting', 'delegate')", 50)?;
    let (p1, r1) = (pubs(day)?, refused(day)?);
    let last24 = json!({"shipped": p1, "median": median(lead_times(p, day)?).map(mins),
        "redone": r1, "jobs": one("SELECT COUNT(*) FROM jobs WHERE project = ?1 AND started >= ?2", p, day)?});
    let dora = vec![
        json!({"name": "Deploy frequency", "value": format!("{:.1}/day", p7 as f64 / 7.0), "note": "publishes to main"}),
        json!({"name": "Lead time", "value": lead.map_or("-".to_string(), mins), "note": "first build to publish, median"}),
        json!({"name": "Change failure", "value": if p7 + r7 > 0 { format!("{}%", r7 * 100 / (p7 + r7)) } else { "-".into() }, "note": "refused at integration"}),
        json!({"name": "Time to restore", "value": recovery(p, week)?.map_or("-".to_string(), mins), "note": "main red to green"}),
    ];
    Ok(
        json!({"project": p, "tiles": tiles, "links": [link(repo, cfg)?], "measures": measures,
        "lanes": lanes, "hours": hours, "markers": markers, "last24": last24, "dora": dora,
        "log": log(p, 0, "", 60)?, "peak": cfg.values.get("peak_hours"), "paused": status["paused"]}),
    )
}

/// The median time from main going red to green again, since `since`.
fn recovery(project: &str, since: i64) -> Result<Option<i64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT r.at_ms, (SELECT MIN(g.at_ms) FROM events g WHERE g.project = r.project
                AND g.kind = 'main' AND g.to_state = 'green' AND g.at_ms > r.at_ms)
             FROM events r WHERE r.project = ?1 AND r.kind = 'main' AND r.to_state = 'red' AND r.at_ms >= ?2",
        )
        .db()?;
    let v: Vec<(i64, Option<i64>)> = st
        .query_map(params![project, since], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(median(
        v.into_iter()
            .filter_map(|(r, g)| g.map(|g| g - r))
            .collect(),
    ))
}

/// Events, newest first.
pub fn log(project: &str, since: i64, filter: &str, limit: i64) -> Result<Vec<Value>> {
    let c = db::open()?;
    let sql = format!(
        "SELECT at_ms, issue, kind, to_state, data FROM events WHERE project = ?1 AND at_ms >= ?2 {filter}
         ORDER BY seq DESC LIMIT {limit}"
    );
    let mut st = c.prepare(&sql).db()?;
    st.query_map(params![project, since], |r| {
        let data: String = r.get(4)?;
        let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let issue: Option<String> = r.get(1)?;
        let kind: String = r.get(2)?;
        let to: String = r.get(3)?;
        let why = d["reason"]
            .as_str()
            .or(d["setting"].as_str())
            .map(|w| format!(": {}", crate::output::line(w, 140)))
            .unwrap_or_default();
        Ok(json!({"at_ms": r.get::<_, i64>(0)?, "issue": issue, "kind": kind, "to": to,
            "text": format!("{} {kind} {to}{why}", issue.clone().unwrap_or_default()).trim().to_string()}))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// One job: its record, tokens, and a digest of its log made here, in code
/// (tool calls by name, the last assistant text); never the raw log.
pub fn job(repo: &Repo, id: i64) -> Result<Value> {
    let c = db::open()?;
    let row = c
        .query_row(
            "SELECT kind, issue, state, started, ended, attempt, code, tokens_in, tokens_out, session, data
             FROM jobs WHERE project = ?1 AND id = ?2",
            params![repo.project, id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, String>(10)?,
                ))
            },
        )
        .db()?;
    let (kind, issue, state, started, ended, attempt, code, tin, tout, session, data) = row;
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    let text = std::fs::read_to_string(d["log"].as_str().unwrap_or("")).unwrap_or_default();
    let mut tools: std::collections::BTreeMap<String, u64> = Default::default();
    let mut last = String::new();
    for l in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(l.trim()) else {
            continue;
        };
        for t in v["message"]["content"].as_array().into_iter().flatten() {
            if t["type"] == "tool_use" {
                *tools
                    .entry(t["name"].as_str().unwrap_or("?").to_string())
                    .or_default() += 1;
            } else if t["type"] == "text"
                && let Some(s) = t["text"].as_str()
            {
                last = crate::output::line(s, 300);
            }
        }
    }
    let end = ended.unwrap_or_else(now_i64);
    Ok(
        json!({"job": id, "kind": kind, "issue": issue, "state": state, "attempt": attempt,
        "code": code, "tokens_in": tin, "tokens_out": tout, "session": session,
        "engine": d["engine"], "model": d["model"], "elapsed": mins(end - started),
        "engine_session": d["engine_session"], "reason": d["why"], "log": d["log"],
        "digest": {"tools": tools, "last": last, "lines": text.lines().count()}}),
    )
}
