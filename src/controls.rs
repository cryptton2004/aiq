//! The dashboard's controls: settings the owner edits on the page, stopping
//! a running build, the publish queue's X, and pushing main to the remote.
//! Each one is an action of `POST /api/<p>/action` (views_work::act), and
//! each change is an event, so it shows under "Changes to this project".

use crate::config::{Config, DASHBOARD, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use crate::git;
use rusqlite::params;
use serde_json::{Value, json};

/// `{"do": "set", "key", "value"}`: one setting, checked, stored in aiq.db
/// (it wins over the config file). An empty value goes back to the file.
pub fn set(repo: &Repo, body: &Value) -> Result<Value> {
    let key = body["key"].as_str().unwrap_or("");
    if !DASHBOARD.contains(&key) {
        return Err(AiqError::usage(format!(
            "'{key}' cannot be set from the dashboard"
        )));
    }
    let value = match &body["value"] {
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => (if *b { "on" } else { "off" }).to_string(),
        v => v.as_str().unwrap_or("").trim().to_string(),
    };
    let max = if key == "baseline" { 2000 } else { 500 };
    if value.contains('\n') || value.contains('\r') || value.len() > max {
        return Err(AiqError::usage(format!(
            "{key}: one line, at most {max} characters"
        )));
    }
    if !value.is_empty() {
        check(key, &value)?;
    }
    let c = db::open()?;
    db::kv_set(&c, &repo.project, &format!("setting:{key}"), &value)?;
    let text = if value.is_empty() {
        format!("{key}: back to the config file")
    } else {
        format!("{key} = {value}")
    };
    events::append(repo, None, "setting", key, json!({"setting": text}))?;
    Ok(json!({"key": key, "value": value}))
}

fn check(key: &str, v: &str) -> Result<()> {
    let number = |lo: u64, hi: u64| -> Result<()> {
        match v.parse::<u64>() {
            Ok(n) if (lo..=hi).contains(&n) => Ok(()),
            _ => Err(AiqError::usage(format!(
                "{key} takes a whole number from {lo} to {hi}"
            ))),
        }
    };
    match key {
        "workers" => number(0, 32),
        "needs_you_max" => number(1, 100),
        "gate_timeout_minutes" => number(1, 600),
        "auto_promote" | "frame_when_idle" if v == "on" || v == "off" => Ok(()),
        "auto_promote" | "frame_when_idle" => Err(AiqError::usage(format!("{key} is on or off"))),
        "peak_hours" => crate::peak::check(v).map_err(AiqError::usage),
        "gate" => crate::proc::split(v)
            .map(|_| ())
            .map_err(|e| AiqError::usage(format!("gate: {}", e.message))),
        "baseline" => crate::weekly::baseline(v)
            .map(|_| ())
            .map_err(AiqError::usage),
        "protected_paths" if v.split(',').all(|p| p.trim().is_empty()) => {
            Err(AiqError::usage("protected_paths needs at least one path"))
        }
        _ => Ok(()),
    }
}

/// Which keys the dashboard has set, so the page can offer "Reset to file".
pub fn overridden(repo: &Repo) -> Result<Vec<String>> {
    let c = db::open()?;
    let mut out = Vec::new();
    for key in DASHBOARD {
        if db::kv_get(&c, &repo.project, &format!("setting:{key}"))?.is_some_and(|v| !v.is_empty())
        {
            out.push((*key).to_string());
        }
    }
    Ok(out)
}

/// The file a running job's worker watches: when it appears, the worker
/// stops the engine (worker::watch) and the next tick blocks the issue.
pub fn stop_file(log: &str) -> String {
    format!("{log}.stop")
}

/// `{"do": "stop", "id": <job>}`: stops a running build.
pub fn stop(repo: &Repo, body: &Value) -> Result<Value> {
    let job: i64 = body["id"]
        .as_str()
        .map(|s| s.trim_start_matches("job ").to_string())
        .and_then(|s| s.parse().ok())
        .or_else(|| body["id"].as_i64())
        .ok_or_else(|| AiqError::usage("stop takes a job number"))?;
    let c = db::open()?;
    let (kind, state, issue, data): (String, String, Option<String>, String) = c
        .query_row(
            "SELECT kind, state, issue, data FROM jobs WHERE project = ?1 AND id = ?2",
            params![repo.project, job],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .db()
        .map_err(|_| AiqError::new("NOT_FOUND", format!("no job {job}")))?;
    if kind != "build" || !(state == "running" || state == "starting") {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "job {job} is a {kind} job that is {state}: only a running build can be stopped"
            ),
        ));
    }
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    let log = d["log"].as_str().unwrap_or("");
    if log.is_empty() {
        return Err(AiqError::new(
            "REFUSED",
            format!("job {job} has no log yet"),
        ));
    }
    std::fs::write(stop_file(log), "stopped by the owner\n")?;
    events::append(
        repo,
        issue.as_deref(),
        "owner",
        "stopped",
        json!({"job": job, "reason": format!("stopped job {job}")}),
    )?;
    Ok(json!({"job": job, "issue": issue, "stopping": true}))
}

/// `{"do": "unqueue", "id": <sha>}`: the X on a publish-queue row. The
/// commit stays in git; it only leaves the queue.
pub fn unqueue(repo: &Repo, body: &Value) -> Result<Value> {
    let sha = body["id"].as_str().unwrap_or("");
    let e = crate::queue::list(repo)?
        .into_iter()
        .find(|e| !sha.is_empty() && e.sha.starts_with(sha))
        .ok_or_else(|| AiqError::new("NOT_FOUND", format!("{sha} is not in the queue")))?;
    crate::queue::remove(repo, &e)?;
    events::append(
        repo,
        None,
        "owner",
        "unqueued",
        json!({"sha": e.sha, "reason": format!("took {} out of the publish queue", &e.sha[..e.sha.len().min(10)])}),
    )?;
    Ok(json!({"sha": e.sha, "queued": false}))
}

/// The commits on main the remote does not have yet (as of the last fetch
/// or push), newest first: `[sha, subject, at_ms]`.
pub fn unpushed(repo: &Repo, cfg: &Config) -> Result<Option<Vec<Value>>> {
    let theirs = format!("refs/remotes/origin/{}", cfg.main_branch);
    if !git::run(&repo.root, &["rev-parse", "--verify", "--quiet", &theirs])?.ok {
        return Ok(None);
    }
    let range = format!("{theirs}..{}", repo.main_ref(cfg));
    let out = git::ok(
        &repo.root,
        &[
            "log",
            "--first-parent",
            "--format=%H%x09%ct%x09%s",
            "-n",
            "100",
            &range,
        ],
    )?;
    Ok(Some(
        out.lines()
            .filter_map(|l| {
                let mut p = l.splitn(3, '\t');
                let sha = p.next()?;
                let at = p.next()?.parse::<i64>().ok()? * 1000;
                Some(json!([sha, p.next().unwrap_or(""), at]))
            })
            .collect(),
    ))
}

/// `{"do": "push", "id": <sha or empty>}`: main, or main up to a commit, on
/// origin, with `aiq push`'s checks.
pub fn push(repo: &Repo, cfg: &Config, body: &Value) -> Result<Value> {
    let upto = body["id"].as_str().filter(|s| !s.is_empty());
    Ok(crate::interactive::push_upto(repo, cfg, None, upto)?.json)
}

/// A button in a page table's cell: the page renders it as one.
pub fn button(label: &str, action: &str, id: impl ToString) -> Value {
    json!({"button": label, "do": action, "id": id.to_string()})
}

/// Builds running now, each with its Stop button:
/// `[job, issue, model, minutes, Stop]`.
pub fn running_builds(repo: &Repo) -> Result<Vec<Vec<Value>>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, started, data FROM jobs WHERE project = ?1 AND kind = 'build'
             AND state IN ('starting', 'running') ORDER BY id",
        )
        .db()?;
    let now = events::now_i64();
    let rows = st
        .query_map(params![repo.project], |r| {
            let data: String = r.get(3)?;
            let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            let id: i64 = r.get(0)?;
            Ok(vec![
                json!({"job": id}),
                json!(r.get::<_, Option<String>>(1)?),
                d["model"].clone(),
                json!(crate::measures::mins(now - r.get::<_, i64>(2)?)),
                button("Stop", "stop", id),
            ])
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows)
}
