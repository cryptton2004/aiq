//! The retrospective job (design §16 additions, slice S6).
//!
//! Every `retro_every` publishes (default 20; `0` turns it off), or a week
//! after the last one, outside `peak_hours`, a standard-tier `retro` job
//! reads a digest aiq computes from aiq.db (publishes, refusals by cause,
//! holds, jobs by kind and outcome, gates) and the issues blocked now. It
//! writes `idea: <title> | <what to change and why>` lines to `AIQ_RETRO`;
//! aiq files each as an idea under the retro session, with the note
//! `origin: agent retro job <n>`. They are agent ideas: capped by
//! `ideas_per_day`, never built or framed until the owner promotes them.
//! The job never edits rules, prompts or config itself.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::failcause::Cause;
use crate::jobs::end::{End, end};
use crate::{git, launch, review};
use rusqlite::params;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::Path;

const WEEK_MS: i64 = 7 * 24 * 3600 * 1000;
pub const LAST: &str = "retro_last";

fn count(c: &rusqlite::Connection, sql: &str, project: &str, since: i64) -> Result<i64> {
    c.query_row(sql, params![project, since], |r| r.get(0)).db()
}

fn groups(
    c: &rusqlite::Connection,
    sql: &str,
    project: &str,
    since: i64,
) -> Result<Vec<(String, i64)>> {
    let mut st = c.prepare(sql).db()?;
    st.query_map(params![project, since], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?.unwrap_or_default(),
            r.get(1)?,
        ))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// Publishes since `since`.
fn published(repo: &Repo, since: i64) -> Result<i64> {
    let c = db::open()?;
    count(
        &c,
        "SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'publish'
         AND to_state = 'published' AND at_ms >= ?2",
        &repo.project,
        since,
    )
}

/// The digest a retro reads: computed here, in code, never a raw log.
fn digest(ait: &Ait, repo: &Repo, cfg: &Config, since: i64) -> Result<String> {
    let c = db::open()?;
    let p = repo.project.as_str();
    let mut t = String::new();
    let _ = writeln!(t, "- published: {}", published(repo, since)?);
    let refusals = groups(
        &c,
        "SELECT json_extract(data, '$.cause'), COUNT(*) FROM events WHERE project = ?1
         AND kind = 'integrate' AND to_state = 'refused' AND at_ms >= ?2 GROUP BY 1 ORDER BY 2 DESC",
        p,
        since,
    )?;
    let list = |g: &[(String, i64)]| {
        if g.is_empty() {
            "none".to_string()
        } else {
            g.iter()
                .map(|(k, n)| format!("{k} {n}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    let _ = writeln!(t, "- refusals by cause: {}", list(&refusals));
    let held = count(
        &c,
        "SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'integrate'
         AND to_state = 'held' AND at_ms >= ?2",
        p,
        since,
    )?;
    let _ = writeln!(t, "- evidence holds: {held}");
    let jobs = groups(
        &c,
        "SELECT kind || ' ' || state, COUNT(*) FROM jobs WHERE project = ?1 AND started >= ?2
         GROUP BY 1 ORDER BY 1",
        p,
        since,
    )?;
    let _ = writeln!(t, "- jobs by kind and outcome: {}", list(&jobs));
    let builds = groups(
        &c,
        "SELECT json_extract(data, '$.fail_cause'), COUNT(*) FROM jobs WHERE project = ?1
         AND kind = 'build' AND started >= ?2 AND json_extract(data, '$.fail_cause') IS NOT NULL
         GROUP BY 1 ORDER BY 2 DESC",
        p,
        since,
    )?;
    let _ = writeln!(t, "- failed builds by cause: {}", list(&builds));
    let others = groups(
        &c,
        "SELECT kind || ' ' || json_extract(data, '$.fail_cause'), COUNT(*) FROM jobs
         WHERE project = ?1 AND kind NOT IN ('build', 'gate') AND started >= ?2
         AND json_extract(data, '$.fail_cause') IS NOT NULL GROUP BY 1 ORDER BY 2 DESC",
        p,
        since,
    )?;
    let _ = writeln!(
        t,
        "- other jobs that ended early, by cause: {}",
        list(&others)
    );
    let by_prefix = groups(
        &c,
        "SELECT json_extract(data, '$.cause') || ' in ' || substr(issue, 1, instr(issue, '-') - 1),
         COUNT(*) FROM events WHERE project = ?1 AND kind = 'integrate' AND to_state = 'refused'
         AND at_ms >= ?2 AND instr(issue, '-') > 0 GROUP BY 1 ORDER BY 2 DESC LIMIT 10",
        p,
        since,
    )?;
    let _ = writeln!(
        t,
        "- refusals by cause and issue prefix: {}",
        list(&by_prefix)
    );
    let (gates, red, secs): (i64, i64, i64) = c
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(result != 'green'), 0), COALESCE(MAX(seconds), 0)
             FROM gate_runs WHERE project = ?1 AND finished >= ?2",
            params![p, since],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .db()?;
    let _ = writeln!(t, "- gates: {gates} run, {red} not green, longest {secs} s");
    for b in crate::health::standing(repo, cfg)? {
        let _ = writeln!(
            t,
            "- broken command: {}",
            b["reason"].as_str().unwrap_or("")
        );
    }
    let blocked = ait.list("blocked")?;
    let _ = writeln!(t, "- blocked now: {}", blocked.len());
    for b in blocked.iter().take(10) {
        let _ = writeln!(
            t,
            "  - {}: {}",
            b["id"].as_str().unwrap_or(""),
            b["reason"].as_str().unwrap_or("")
        );
    }
    Ok(t)
}

/// Starts the retro when it is due and none runs.
pub fn start(ait: &Ait, repo: &Repo, cfg: &Config, slots: usize) -> Result<Vec<Value>> {
    let every = cfg.num("retro_every")?;
    if every == 0 || slots == 0 {
        return Ok(Vec::new());
    }
    let c = db::open()?;
    let now = now_i64();
    let Some(last) = db::kv_get(&c, &repo.project, LAST)?.and_then(|v| v.parse::<i64>().ok())
    else {
        // The clock starts with the first pass that has workers.
        db::kv_set(&c, &repo.project, LAST, &now.to_string())?;
        return Ok(Vec::new());
    };
    let open: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = 'retro'
             AND state IN ('starting', 'running', 'exited', 'refused')",
            params![repo.project],
            |r| r.get(0),
        )
        .db()?;
    if open > 0 || (published(repo, last)? < every as i64 && now - last < WEEK_MS) {
        return Ok(Vec::new());
    }
    db::kv_set(&c, &repo.project, LAST, &now.to_string())?;
    Ok(vec![launch_one(ait, repo, cfg, last)?])
}

/// The prefix new ideas go under: that of the last published issue, else
/// `bug_prefix`.
fn prefix(repo: &Repo, cfg: &Config) -> Result<String> {
    let c = db::open()?;
    let last: Option<String> = c
        .query_row(
            "SELECT issue FROM events WHERE project = ?1 AND kind = 'publish' AND issue IS NOT NULL
             ORDER BY seq DESC LIMIT 1",
            params![repo.project],
            |r| r.get(0),
        )
        .ok();
    Ok(last
        .and_then(|i| i.split('-').next().map(str::to_string))
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| cfg.get("bug_prefix", "BUG")))
}

fn launch_one(ait: &Ait, repo: &Repo, cfg: &Config, since: i64) -> Result<Value> {
    let (engine, model) = review::pick(cfg, "standard");
    let template = launch::template(cfg, &engine, "standard", launch::clean_room(repo)?, false)?.0;
    let session = format!("{}retro", cfg.get("session_prefix", "aiq-"));
    let main = git::ok(&repo.root, &["rev-parse", &repo.main_ref(cfg)])?
        .trim()
        .to_string();
    // The worker checks it out (crate::prepare): no checkout in the tick.
    let dir = repo.worktrees_dir(cfg).join("retro");
    let token = format!("{:x}-{:x}-t", now_i64(), std::process::id());
    let exe = std::env::current_exe()?;
    let c = db::open()?;
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, session, attempt, data)
             VALUES (?1, 'retro', NULL, 'starting', ?2, ?3, ?4, ?5, 1, '{}')",
            params![repo.project, token, exe.to_string_lossy(), now_i64(), session],
        )
        .db()?;
        Ok(c.last_insert_rowid())
    })?;
    let logs = crate::home::dir()?
        .join("logs")
        .join(&repo.project)
        .join(job.to_string());
    std::fs::create_dir_all(&logs)?;
    let pack = launch::pack(repo, cfg, "retro", "", &logs)?;
    let mut words: Vec<String> = crate::proc::split(&launch::with_tools(cfg, "retro", &template))?
        .into_iter()
        .map(|w| {
            w.replace("{model}", &model)
                .replace("{session}", &launch::uuid())
                .replace("{pack}", &pack.to_string_lossy())
        })
        .collect();
    let effort = crate::effort::apply(cfg, "standard", &mut words)?;
    let out = logs.join("retro.txt");
    let brief_path = logs.join("brief.md");
    std::fs::write(
        &brief_path,
        brief(repo, cfg, &digest(ait, repo, cfg, since)?, &out)
            + &crate::skills::section("retro", &pack, &words),
    )?;
    let mut data = json!({
        "words": words,
        "dir": dir.to_string_lossy(),
        "env": [
            ["AIT_SESSION", session],
            ["AIQ_ISSUE", "retro"],
            ["AIQ_ATTEMPT", "1"],
            ["AIQ_RETRO", out.to_string_lossy()],
            ["AIQ_JOB_TOKEN", token],
            ["AIQ_KIND", "retro"],
        ],
        "brief": brief_path.to_string_lossy(),
        "log": logs.join("engine.log").to_string_lossy(),
        "out": out.to_string_lossy(),
        "timeout_min": cfg.num("timeout.retro")?,
        "stall_min": cfg.num("stall_minutes")?,
        "budget": cfg.num("budget.retro")?,
        "engine": engine,
        "model": model,
        "since": since,
    });
    effort.stamp(&mut data);
    data["prepare"] =
        json!({"worktree": crate::prepare::detached(repo, &dir, &main), "scratch": true});
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    launch::spawn(repo, cfg, job, &token)?;
    events::append(
        repo,
        None,
        "retro",
        "started",
        json!({"job": job, "effort": effort.level}),
    )?;
    Ok(json!({"kind": "retro", "job": job, "state": "started", "engine": engine, "model": model}))
}

fn brief(repo: &Repo, cfg: &Config, digest: &str, out: &Path) -> String {
    let mut t = format!(
        "# Retrospective\n\n\
         What happened in this project since the last retrospective, from aiq's records:\n\n{digest}\n\
         Find what made work slow, refused or blocked, and propose at most five concrete \
         changes (to the process, the issues, the tests or the prompts) that would prevent \
         it. This folder is a checkout of main, to read only.\n\n\
         ## How to finish\n\nWrite one line per proposal to `{}`:\n\n\
         ```\nidea: <short title> | <what to change, and the evidence above that shows why>\n```\n\n\
         They become ideas the owner decides on. Change nothing yourself. Then stop.\n",
        out.display()
    );
    t.push_str(&crate::tooling::brief(cfg, &repo.root));
    if let Some(file) = cfg.values.get("prompt.retro")
        && let Ok(text) = std::fs::read_to_string(repo.root.join(file))
    {
        t.push('\n');
        t.push_str(text.trim_end());
        t.push('\n');
    }
    t
}

/// `(title, body)` lines.
fn parse(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k.trim().eq_ignore_ascii_case("idea")).then_some(())?;
            let (title, body) = v.split_once('|').unwrap_or((v, ""));
            let title = title.trim();
            (!title.is_empty()).then(|| (title.to_string(), body.trim().to_string()))
        })
        .take(5)
        .collect()
}

/// Collects retro jobs; returns their rows and how many still run.
pub fn collect(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, state, pid, token, program, started, session, data FROM jobs
             WHERE project = ?1 AND kind = 'retro' AND state IN ('starting', 'running', 'exited')",
        )
        .db()?;
    type Row = (
        i64,
        String,
        Option<u32>,
        String,
        Option<String>,
        i64,
        Option<String>,
        String,
    );
    let open: Vec<Row> = st
        .query_map(params![repo.project], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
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
    for (job, state, pid, token, program, started, session, data) in open {
        // One job's error is that job's (crate::isolate): the others are read.
        let r = (|| -> Result<()> {
            let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            // A process not found is looked at again before it counts as gone.
            let seen = if state == "exited" {
                crate::faults::Seen::Gone
            } else {
                crate::alive::look(
                    job,
                    pid,
                    &token,
                    program.as_deref().unwrap_or(""),
                    started,
                    &d,
                )?
            };
            let alive = seen != crate::faults::Seen::Gone;
            let lost = state != "exited" && !alive;
            if lost {
                crate::faults::mark(
                    job,
                    "running",
                    "the worker process is gone (a crash, a reboot or an aiq update)",
                )?;
            }
            if alive {
                running += 1;
                rows.push(json!({"kind": "retro", "job": job, "state": "reflecting"}));
                return Ok(());
            }
            review::remove_worktree(repo, Path::new(d["dir"].as_str().unwrap_or("")));
            let text = std::fs::read_to_string(d["out"].as_str().unwrap_or("")).unwrap_or_default();
            let ideas = parse(&text);
            let me = ait.as_session(&session.unwrap_or_default());
            let prefix = prefix(repo, cfg)?;
            let mut filed = Vec::new();
            // An error once ideas are filed parks it: a second read would
            // file them twice.
            crate::isolate::writing(job)?;
            // At most five proposals in all, `aiq:` lines first.
            let aiq = crate::tooling::aiq_lines(&text);
            crate::points::record_aiq(repo, "", job, &aiq)?;
            for (title, body) in ideas.iter().take(5usize.saturating_sub(aiq.len())) {
                let tag = crate::tooling::labels_for(cfg, &repo.root, &[title, body]);
                let mut a = vec!["add", &prefix, title, "--state", "idea", "--body", body];
                a.extend(tag.iter().map(String::as_str));
                let v = me.call(&a)?;
                if let Some(id) = v["issue"]["id"].as_str() {
                    me.note(id, &format!("origin: agent retro job {job}"))?;
                    filed.push(id.to_string());
                }
            }
            let why = d["why"].as_str().unwrap_or("it proposed nothing");
            let how = match filed.is_empty() && aiq.is_empty() {
                false => End::Ok,
                true if lost => End::Failed(Cause::Machine, "the worker process is gone"),
                true => End::Failed(crate::failcause::or(why, &d, Cause::Refused), why),
            };
            end(job, how)?;
            events::append(
                repo,
                None,
                "retro",
                "filed",
                json!({"job": job, "ideas": filed, "aiq": aiq.len()}),
            )?;
            rows.push(
                json!({"kind": "retro", "job": job, "state": "filed", "ideas": filed,
                "aiq": aiq.len()}),
            );
            Ok(())
        })();
        if let Err(e) = r {
            rows.push(crate::isolate::failed(ait, repo, "retro", job, "", &e)?);
        }
    }
    Ok((rows, running))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ideas() {
        let p = super::parse("idea: Faster gate | it took 900 s\nnoise\nIDEA: Bare\nidea:  | x\n");
        assert_eq!(
            p,
            vec![
                ("Faster gate".to_string(), "it took 900 s".to_string()),
                ("Bare".to_string(), String::new())
            ]
        );
    }
}
