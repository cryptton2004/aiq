//! The dashboard's controls: settings the owner edits on the page, stopping
//! a running build, the publish queue's X, and pushing main to the remote.
//! Each one is an action of `POST /api/<p>/action` (views_work::act), and
//! each change is an event, so it shows under "Changes to this project".

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use crate::git;
use crate::settings::{self, Edit};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// The lengths of time a dashboard value may be set for, in hours.
pub const FOR_HOURS: [i64; 4] = [4, 24, 72, 168];

/// `{"do": "set", "key", "value", "for_hours"?}`: one setting, checked,
/// stored in aiq.db (it wins over the config file), for good or for a
/// while. An empty value goes back to the file. `lan`: the request came
/// over the LAN dashboard, which may change limits but not commands,
/// paths, names or the network.
pub fn set(repo: &Repo, cfg: &Config, body: &Value, lan: bool) -> Result<Value> {
    let key = body["key"].as_str().unwrap_or("").trim();
    let setting = settings::find(key)
        .filter(|s| s.edit != Edit::Unused)
        .ok_or_else(|| {
            AiqError::usage(format!("'{key}' is not a setting aiq knows"))
                .next("pick a key from Project settings > All settings")
        })?;
    let value = match &body["value"] {
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => (if *b { "on" } else { "off" }).to_string(),
        Value::String(v) => v.trim().to_string(),
        _ => {
            return Err(AiqError::usage(format!(
                "{key}: the value must be text, a number or true/false"
            ))
            .next("send \"value\": \"\" to go back to the config file"));
        }
    };
    let hours = match &body["for_hours"] {
        Value::Null => 0,
        v => v
            .as_i64()
            .filter(|h| *h == 0 || FOR_HOURS.contains(h))
            .ok_or_else(|| AiqError::usage("for_hours is 4, 24, 72 or 168 (or 0: until reset)"))?,
    };
    let max = if key == "baseline" { 2000 } else { 500 };
    if value.len() > max {
        return Err(AiqError::usage(format!(
            "{key}: one line, at most {max} characters"
        )));
    }
    if lan && setting.edit != Edit::Live {
        return Err(AiqError::new(
            "REFUSED",
            format!("{key} names a command, a path, a branch or the network: change it on this PC's own dashboard"),
        )
        .next("open http://127.0.0.1:<port>/ on the host PC"));
    }
    if hours > 0 && !value.is_empty() && matches!(setting.edit, Edit::Identity | Edit::Restart) {
        return Err(AiqError::usage(format!(
            "{key} cannot be set for a while: it applies until you change it again"
        )));
    }
    if setting.edit == Edit::Identity {
        let running = running_jobs(repo)?;
        if running > 0 {
            return Err(AiqError::new(
                "REFUSED",
                format!("{key} names what {running} running job(s) of this project hold"),
            )
            .next("pause the project (New workers start: off), wait for its jobs to end, then save again"));
        }
    }
    if !value.is_empty() {
        settings::check(key, &value).map_err(|m| {
            AiqError::usage(m).next(format!("the default is '{}'", setting.default))
        })?;
        let mut after = cfg.values.clone();
        after.insert(key.to_string(), value.clone());
        settings::fits(&after, key, &value).map_err(|m| {
            AiqError::usage(m)
                .next("name an engine that is set (engine:model), or set its engine.<name> first")
        })?;
    }
    let until = (hours > 0 && !value.is_empty()).then(|| events::now_i64() + hours * 3_600_000);
    let fallback = fallback(cfg, key);
    let text = match (value.is_empty(), until) {
        (true, _) => format!("{key}: back to {fallback}"),
        (false, None) => format!("{key} = {value}"),
        (false, Some(_)) => format!("{key} = {value} for {hours} h, then back to {fallback}"),
    };
    let c = db::open()?;
    db::write(&c, |c| {
        store(c, &repo.project, key, &value, until)?;
        event(
            c,
            &repo.project,
            key,
            json!({"setting": text, "until_ms": until}),
        )
    })?;
    Ok(json!({"key": key, "value": value, "until_ms": until}))
}

/// What a key goes back to when the dashboard's value ends: the file's
/// value, else the default, else "unset".
fn fallback(cfg: &Config, key: &str) -> String {
    match cfg.file_values.get(key) {
        Some(v) => format!("{v} (config file)"),
        None => match settings::find(key)
            .map(|s| s.default)
            .filter(|d| !d.is_empty())
        {
            Some(d) => format!("{d} (default)"),
            None => "unset".to_string(),
        },
    }
}

fn running_jobs(repo: &Repo) -> Result<i64> {
    db::open()?
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND state IN ('starting', 'running')",
            params![repo.project],
            |r| r.get(0),
        )
        .db()
}

/// Writes a dashboard value and its end time (inside a transaction).
pub fn store(
    c: &Connection,
    project: &str,
    key: &str,
    value: &str,
    until: Option<i64>,
) -> Result<()> {
    db::kv_set(c, project, &format!("setting:{key}"), value)?;
    let end = format!("setting_until:{key}");
    match until {
        Some(u) => db::kv_set(c, project, &end, &u.to_string()),
        None => c
            .execute(
                "DELETE FROM kv WHERE project = ?1 AND key = ?2",
                params![project, end],
            )
            .map(|_| ())
            .db(),
    }
}

fn event(c: &Connection, project: &str, key: &str, data: Value) -> Result<()> {
    c.execute(
        "INSERT INTO events(at_ms, project, issue, kind, to_state, data) VALUES (?1, ?2, NULL, 'setting', ?3, ?4)",
        params![events::now_i64(), project, key, data.to_string()],
    )
    .map(|_| ())
    .db()
}

/// Ends the dashboard values whose time is up: each is removed only if its
/// stored end time is still the one that passed (a fresh extension wins),
/// with exactly one event. Called by every tick of `aiq run`.
pub fn expire(repo: &Repo, cfg: &Config) -> Result<Vec<String>> {
    let now = events::now_i64();
    let c = db::open()?;
    db::write(&c, |c| {
        let mut st = c
            .prepare(
                "SELECT key, value FROM kv WHERE project = ?1 AND key LIKE 'setting\\_until:%' ESCAPE '\\'",
            )
            .db()?;
        let due: Vec<(String, String)> = st
            .query_map(params![repo.project], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?
            .into_iter()
            .filter(|(_, v)| v.parse::<i64>().is_ok_and(|u| now >= u))
            .collect();
        let mut ended = Vec::new();
        for (k, until) in due {
            let key = k.trim_start_matches("setting_until:").to_string();
            let value =
                db::kv_get(c, &repo.project, &format!("setting:{key}"))?.unwrap_or_default();
            c.execute(
                "DELETE FROM kv WHERE project = ?1 AND key IN (?2, ?3)",
                params![repo.project, k, format!("setting:{key}")],
            )
            .db()?;
            if !value.is_empty() {
                let text = format!(
                    "{key}: the dashboard's {value} ended, back to {}",
                    fallback(cfg, &key)
                );
                event(
                    c,
                    &repo.project,
                    &key,
                    json!({"setting": text, "ended_ms": until.parse::<i64>().ok()}),
                )?;
                ended.push(key);
            }
        }
        Ok(ended)
    })
}

/// Which keys the dashboard has set now, so the page can offer "Reset".
pub fn overridden(cfg: &Config) -> Vec<String> {
    cfg.dashboard.keys().cloned().collect()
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
    // Under the publish lock: never between another caller's enqueue and drain.
    let _held = crate::landed::lock_wait(repo, std::time::Duration::from_secs(10))?;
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
