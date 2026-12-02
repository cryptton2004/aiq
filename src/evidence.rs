//! Evidence jobs (design §3, slice S6): an issue held in review because its
//! evidence keys do not hold (`finish held: ...`, not a protected path) gets
//! one light-tier job that re-points the keys. No new review: the code is
//! unchanged.
//!
//! The worker reads the outcome, the criteria with their current evidence,
//! the hold reason and the tests the last gate passed, in a detached
//! checkout of the submitted commit, and writes `<n>: <evidence>` lines to
//! `AIQ_EVIDENCE`. aiq applies them (`ait criteria --check --force`) and
//! notes it; the next integration uses the cached gate. A job that leaves
//! nothing usable blocks the issue for the owner. A second hold after the
//! re-point blocks it too (§14.1, `finish held twice`).

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::{integrate, jobs, launch, review};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

/// The last `finish ` note of an issue, if it is an evidence hold.
fn evidence_hold(show: &Value) -> Option<String> {
    let last = show["notes"]
        .as_array()?
        .iter()
        .filter_map(|n| n["body"].as_str())
        .rfind(|b| b.starts_with("finish "))?;
    (last.starts_with("finish held: ") && !last.contains("protected path"))
        .then(|| last.to_string())
}

fn tried(repo: &Repo, id: &str, hold: &str) -> Result<bool> {
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = 'evidence' AND issue = ?2
             AND json_extract(data, '$.hold') = ?3",
            params![repo.project, id, hold],
            |r| r.get(0),
        )
        .db()?;
    Ok(n > 0)
}

/// The tests the last gate of `id` passed.
fn passed(repo: &Repo, id: &str) -> Result<Vec<String>> {
    let c = db::open()?;
    let keys: Option<String> = c
        .query_row(
            "SELECT passed_keys FROM gates WHERE project = ?1 AND result = 'green'
             AND EXISTS (SELECT 1 FROM json_each(gates.members) WHERE value = ?2)
             ORDER BY finished DESC LIMIT 1",
            params![repo.project, id],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })
        .db()?;
    Ok(keys
        .and_then(|k| serde_json::from_str::<Vec<String>>(&k).ok())
        .unwrap_or_default())
}

/// Starts up to `slots` evidence jobs.
pub fn start(ait: &Ait, repo: &Repo, cfg: &Config, slots: usize) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for issue in ait.in_review()? {
        if rows.len() >= slots {
            break;
        }
        let Some(id) = issue["id"].as_str() else {
            continue;
        };
        let show = ait.show(id)?;
        let Some(hold) = evidence_hold(&show) else {
            continue;
        };
        let Some(sub) = integrate::submitted(repo, &show)? else {
            continue;
        };
        if tried(repo, id, &hold)? {
            continue;
        }
        rows.push(launch_one(repo, cfg, &show, &hold, &sub.sha)?);
    }
    Ok(rows)
}

fn launch_one(repo: &Repo, cfg: &Config, show: &Value, hold: &str, tip: &str) -> Result<Value> {
    let id = show["issue"]["id"].as_str().unwrap_or("");
    let (engine, model) = review::pick(cfg, "light");
    let clean = launch::clean_room(repo)?;
    let template = launch::template(cfg, &engine, "light", clean, false)?.0;
    let prefix = cfg.get("session_prefix", "aiq-");
    let session = format!("{prefix}evidence-{id}");
    let dir = review::worktree(repo, cfg, &format!("evidence-{id}"), tip)?;
    let token = format!("{:x}-{:x}-e", now_i64(), std::process::id());
    let exe = std::env::current_exe()?;
    let c = db::open()?;
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, session, attempt, data)
             VALUES (?1, 'evidence', ?2, 'starting', ?3, ?4, ?5, ?6, 1, '{}')",
            params![repo.project, id, token, exe.to_string_lossy(), now_i64(), session],
        )
        .db()?;
        Ok(c.last_insert_rowid())
    })?;
    let logs = crate::home::dir()?
        .join("logs")
        .join(&repo.project)
        .join(job.to_string());
    std::fs::create_dir_all(&logs)?;
    let pack = launch::pack(repo, cfg, "evidence", id, &logs)?;
    let words: Vec<String> = crate::proc::split(&launch::with_tools(cfg, "evidence", &template))?
        .into_iter()
        .map(|w| {
            w.replace("{model}", &model)
                .replace("{session}", &launch::uuid())
                .replace("{pack}", &pack.to_string_lossy())
        })
        .collect();
    let out = logs.join("evidence.txt");
    let brief_path = logs.join("brief.md");
    std::fs::write(&brief_path, brief(repo, cfg, show, hold, &out)?)?;
    let data = json!({
        "words": words,
        "dir": dir.to_string_lossy(),
        "env": [
            ["AIT_SESSION", session],
            ["AIQ_ISSUE", id],
            ["AIQ_ATTEMPT", "1"],
            ["AIQ_EVIDENCE", out.to_string_lossy()],
            ["AIQ_JOB_TOKEN", token],
            ["AIQ_KIND", "evidence"],
        ],
        "brief": brief_path.to_string_lossy(),
        "log": logs.join("engine.log").to_string_lossy(),
        "out": out.to_string_lossy(),
        "timeout_min": cfg.number("timeout.evidence", 20)?,
        "stall_min": cfg.number("stall_minutes", 20)?,
        "budget": cfg.number("budget.evidence", 0)?,
        "engine": engine,
        "model": model,
        "hold": hold,
    });
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    launch::spawn(repo, cfg, job, &token)?;
    events::append(repo, Some(id), "evidence", "started", json!({"job": job}))?;
    Ok(
        json!({"issue": id, "kind": "evidence", "job": job, "state": "started",
        "engine": engine, "model": model}),
    )
}

fn brief(repo: &Repo, cfg: &Config, show: &Value, hold: &str, out: &Path) -> Result<String> {
    let issue = &show["issue"];
    let id = issue["id"].as_str().unwrap_or("");
    let mut t = format!(
        "# Evidence for {id}: {}\n\n\
         The change is reviewed and its gate is green, but its proof does not hold:\n\n> {}\n\n\
         Point each criterion at the test (or commit) that proves it. The code is not changed.\n\n## Criteria\n\n",
        issue["title"].as_str().unwrap_or(""),
        hold.trim_start_matches("finish held: ")
    );
    for c in integrate::criteria(show) {
        t.push_str(&format!(
            "{}. {} (now: {})\n",
            c["n"],
            c["text"].as_str().unwrap_or(""),
            c["evidence"].as_str().unwrap_or("none")
        ));
    }
    let p = passed(repo, id)?;
    if !p.is_empty() {
        t.push_str(&format!(
            "\nTests the gate passed on this change: {}\n",
            p.join(", ")
        ));
    }
    t.push_str(&format!(
        "\n## How to finish\n\nThis folder is a checkout of the change. Write one line per criterion to `{}`:\n\n\
         ```\n<n>: test:<TestName>\n```\n\n(`commit:<sha>` names a commit of the change.) Then stop.\n",
        out.display()
    ));
    if let Some(file) = cfg.values.get("prompt.evidence")
        && let Ok(text) = std::fs::read_to_string(repo.root.join(file))
    {
        t.push('\n');
        t.push_str(text.trim_end());
        t.push('\n');
    }
    Ok(t)
}

/// `(criterion, evidence)` lines.
fn parse(text: &str) -> Vec<(u64, String)> {
    text.lines()
        .filter_map(|l| {
            let (n, ev) = l.split_once(':')?;
            let n: u64 = n.trim().trim_start_matches(['#', '-', ' ']).parse().ok()?;
            let ev = ev.trim();
            (!ev.is_empty()).then(|| (n, ev.to_string()))
        })
        .collect()
}

/// Collects evidence jobs; returns their rows and how many still run.
pub fn collect(ait: &Ait, repo: &Repo) -> Result<(Vec<Value>, usize)> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, started, data FROM jobs
             WHERE project = ?1 AND kind = 'evidence' AND state IN ('starting', 'running', 'exited')",
        )
        .db()?;
    type Row = (
        i64,
        String,
        String,
        Option<u32>,
        String,
        Option<String>,
        i64,
        String,
    );
    let open: Vec<Row> = st
        .query_map(params![repo.project], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut rows = Vec::new();
    let mut running = 0;
    for (job, id, state, pid, token, program, started, data) in open {
        let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let alive = state != "exited"
            && (pid
                .is_some_and(|p| jobs::is_ours(p, &token, &program.clone().unwrap_or_default()))
                || (pid.is_none() && now_i64() - started < 60_000));
        if alive {
            running += 1;
            rows.push(json!({"issue": id, "kind": "evidence", "job": job, "state": "working"}));
            continue;
        }
        review::remove_worktree(repo, Path::new(d["dir"].as_str().unwrap_or("")));
        let lines =
            parse(&std::fs::read_to_string(d["out"].as_str().unwrap_or("")).unwrap_or_default());
        let end = |s: &str| -> Result<()> {
            c.execute(
                "UPDATE jobs SET state = ?1, ended = COALESCE(ended, ?2) WHERE id = ?3",
                params![s, now_i64(), job],
            )
            .db()?;
            Ok(())
        };
        if lines.is_empty() {
            end("failed")?;
            let why = "an evidence job could not re-point its proof";
            ait.state(&id, "blocked", &format!("{why} wake: owner"))?;
            events::append(repo, Some(&id), "evidence", "failed", json!({"job": job}))?;
            rows.push(json!({"issue": id, "kind": "evidence", "job": job, "state": "blocked", "reason": why}));
            continue;
        }
        for (n, ev) in &lines {
            ait.call(&[
                "criteria",
                &id,
                "--check",
                &n.to_string(),
                "--evidence",
                ev,
                "--force",
            ])?;
        }
        let list: Vec<String> = lines.iter().map(|(n, e)| format!("{n}: {e}")).collect();
        ait.note(
            &id,
            &format!(
                "evidence re-pointed by aiq (job {job}): {}",
                list.join("; ")
            ),
        )?;
        end("ok")?;
        events::append(
            repo,
            Some(&id),
            "evidence",
            "repointed",
            json!({"job": job, "keys": list}),
        )?;
        rows.push(json!({"issue": id, "kind": "evidence", "job": job, "state": "re-pointed", "keys": list}));
    }
    Ok((rows, running))
}

#[cfg(test)]
mod tests {
    #[test]
    fn lines() {
        assert_eq!(
            super::parse("1: test:A.Works\nnoise\n2:  commit:abc\n3:\n"),
            vec![
                (1, "test:A.Works".to_string()),
                (2, "commit:abc".to_string())
            ]
        );
    }
}
