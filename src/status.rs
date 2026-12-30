//! `aiq status`: one screen, ordered by attention (held publishes first).
//! It only reads: nothing is written as status into ait or git.

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::git;
use crate::output::{Output, line};
use crate::publish::{self, Verdict};
use crate::queue;
use serde_json::{Value, json};

pub fn cmd_status(repo: &Repo, cfg: &Config) -> Result<Output> {
    crate::memo::scope(|| status(repo, cfg, true))
}

/// The publish queue, each entry with its verdict (`held`, `behind`, ...);
/// a boot alarm the config has since outgrown is cleared on the way, as
/// every page that shows the queue does. Waits on me needs only this.
pub fn queue_rows(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let mut rows: Vec<Value> = Vec::new();
    let mut blocked_by: Option<String> = None;
    for e in queue::list(repo)? {
        let subject = git::subject(&repo.root, &e.sha).unwrap_or_default();
        let mut row = json!({"sha": e.sha, "subject": subject});
        if let Some(b) = &blocked_by {
            row["state"] = json!("behind");
            row["behind"] = json!(b);
        } else {
            let c = publish::check(repo, cfg, &e.sha)?;
            queue::merge(&mut row, queue::verdict_json(&c.verdict));
            if matches!(c.verdict, Verdict::Held { .. }) {
                blocked_by = Some(e.sha.clone());
            }
        }
        rows.push(row);
    }
    let _ = crate::canary::recheck_boot(repo, cfg);
    Ok(rows)
}

/// `stalls`: run the stall checks, which ask ait (the Bridge has its own).
pub fn status(repo: &Repo, cfg: &Config, stalls: bool) -> Result<Output> {
    let main = publish::main_sha(repo, cfg)?;
    let main_subject = git::subject(&repo.root, &main).unwrap_or_default();
    let checkout = publish::main_checkout(repo, cfg)?;
    let gate = repo.gate_worktree(cfg);
    let gate_present = git::worktrees(&repo.root)?.iter().any(|w| {
        std::fs::canonicalize(&w.path).ok() == std::fs::canonicalize(&gate).ok() && gate.exists()
    });

    let run = heartbeat(cfg)?;
    let rows = queue_rows(repo, cfg)?;
    let alarms = crate::canary::standing(repo)?;
    let paused = crate::peak::paused(repo)?;
    let main_red = crate::mainred::current(repo)?;
    let mut t_red = String::new();
    if let Some(r) = &main_red {
        let tests: Vec<&str> = r["tests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        t_red = format!(
            "MAIN RED: the gate fails on main ({}); integration waits for {}\n",
            tests.join(", "),
            r["bug"].as_str().unwrap_or("a fix")
        );
    }
    let full_run = crate::fullrun::view(repo, cfg)?;
    let warnings = warnings(repo, cfg, checkout.as_deref());
    let mut t = t_red;
    if !full_run.is_null() {
        t.push_str(&format!("{}\n", crate::fullrun::words(&full_run)));
    }
    for w in &warnings {
        t.push_str(&format!("WARNING: {w}\n"));
    }
    if let Some(p) = &paused {
        t.push_str(&if p.starts_with("the whole project") {
            format!("PAUSED: {p}\n")
        } else {
            format!("PAUSED: no new worker starts ({p}); aiq resume restarts them\n")
        });
    }
    for (_, m) in &alarms {
        t.push_str(&format!("NEEDS YOU: {m}\n"));
    }
    let broken_commands = crate::health::standing(repo, cfg)?;
    for b in &broken_commands {
        t.push_str(&format!(
            "NEEDS YOU: {}\n",
            b["reason"].as_str().unwrap_or("")
        ));
    }
    let missing_skills = crate::skills::missing::standing(repo, cfg)?;
    for m in &missing_skills {
        t.push_str(&format!(
            "NEEDS YOU: {}\n",
            m["reason"].as_str().unwrap_or("")
        ));
    }
    let stacked: Vec<Value> = crate::stack::standing(repo)?
        .into_iter()
        .map(|(id, w)| json!({"issue": id, "waits_for": w["on"], "reason": w["why"]}))
        .collect();
    for s in &stacked {
        t.push_str(&format!(
            "WAITS: {} {}\n",
            s["issue"].as_str().unwrap_or(""),
            s["reason"].as_str().unwrap_or("")
        ));
    }
    let stalled = if stalls {
        crate::stalls::lines(repo, cfg)
    } else {
        Vec::new()
    };
    for l in &stalled {
        t.push_str(&format!("{l}\n"));
    }
    let idle_state = crate::stalls::idle_state(repo, cfg).ok().flatten();
    let idle = idle_state.as_ref().map(|i| i.line.clone());
    let idle_alarm = idle_state.and_then(|i| i.alarm);
    if let Some(a) = &idle_alarm {
        t.push_str(&format!("NEEDS YOU: {a}\n"));
    }
    if let Some(i) = &idle {
        t.push_str(&format!("workers: {i}\n"));
    }
    match run["minutes_ago"].as_u64() {
        None => t.push_str("aiq run: has never ticked on this machine\n"),
        Some(m) if run["stale"] == true => {
            t.push_str(&format!("AIQ RUN STOPPED: its last tick was {m} min ago\n"))
        }
        Some(m) => t.push_str(&format!("aiq run: last tick {m} min ago\n")),
    }
    if let Some(a) = run["aiq"]["alarm"].as_str() {
        t.push_str(&format!("AIQ VERSION: {a}\n"));
    }
    for r in rows.iter().filter(|r| r["state"] == "held") {
        t.push_str(&format!(
            "HELD {} {}: {}\n",
            short(&r["sha"]),
            line(r["subject"].as_str().unwrap_or(""), 60),
            r["reason"].as_str().unwrap_or("")
        ));
        if let Some(ps) = r["paths"].as_array() {
            for p in ps {
                t.push_str(&format!(
                    "  path: {}\n",
                    line(p.as_str().unwrap_or(""), 200)
                ));
            }
        }
        t.push_str("  It publishes by itself on the next tick once those paths are clean.\n");
    }
    t.push_str(&format!(
        "main: {} {}\n",
        short(&json!(main)),
        line(&main_subject, 60)
    ));
    t.push_str(&format!(
        "owner's checkout: {}\n",
        checkout
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("none has {} checked out", cfg.main_branch))
    ));
    t.push_str(&format!(
        "gate worktree: {} ({})\n",
        gate.display(),
        if gate_present {
            "ok"
        } else {
            "missing: run aiq install"
        }
    ));
    let cleanup = crate::leftovers::recent(&repo.project)?;
    for k in &cleanup {
        t.push_str(&format!(
            "{} {}: {}\n",
            k["what"].as_str().unwrap_or(""),
            k["issue"].as_str().unwrap_or(""),
            line(k["why"].as_str().unwrap_or(""), 200)
        ));
    }
    if rows.is_empty() {
        t.push_str("queue: empty\n");
    } else {
        t.push_str(&format!("queue ({}):\n", rows.len()));
        for r in &rows {
            t.push_str(&format!(
                "  {} {} {}\n",
                r["state"].as_str().unwrap_or(""),
                short(&r["sha"]),
                line(r["subject"].as_str().unwrap_or(""), 60)
            ));
        }
    }
    Ok(Output::new(
        json!({
            "main": {"sha": main, "subject": main_subject},
            "checkout": checkout.map(|p| p.to_string_lossy().to_string()),
            "gate_worktree": {"path": gate.to_string_lossy(), "present": gate_present},
            "queue": rows,
            "project": repo.project,
            "run": run,
            "needs_you": alarms.iter().map(|(k, m)| json!({"kind": k, "reason": m}))
                .chain(idle_alarm.iter().map(|m| json!({"kind": "idle", "reason": m})))
                .chain(broken_commands.iter().map(|b| json!({"kind": "command", "reason": b["reason"]})))
                .chain(missing_skills.iter().map(|m| json!({"kind": "skills", "reason": m["reason"]})))
                .collect::<Vec<_>>(),
            "clean_room": crate::launch::clean_room(repo)?,
            "paused": paused,
            "main_red": main_red,
            "full_run": full_run,
            "broken_commands": broken_commands,
            "missing_skills": missing_skills,
            "stacked": stacked,
            "stalled": stalled,
            "idle": idle,
            "warnings": warnings,
            "cleanup": cleanup,
        }),
        t,
    ))
}

/// What makes aiq run with less than the owner set up: a gate script it
/// cannot protect, and files main has that are missing from the owner's
/// checkout (aiq reads its config and runs the gate from there).
fn warnings(repo: &Repo, cfg: &Config, checkout: Option<&std::path::Path>) -> Vec<String> {
    let mut out = Vec::new();
    let gate = crate::protected::named(cfg, "gate", &repo.root);
    // Its program may come from elsewhere (`C:\...\pwsh.exe -File gate.ps1`).
    let program = cfg
        .values
        .get("gate")
        .and_then(|g| crate::proc::split(g).ok());
    let program = program.and_then(|w| w.into_iter().next());
    let script = |p: &&String| gate.inside.is_empty() || Some(*p) != program.as_ref();
    if let Some(p) = gate.outside.iter().rfind(script) {
        out.push(format!(
            "the gate runs {p}, outside this repository, so aiq cannot protect it from workers; \
             keep it in the repository and name it by a relative path"
        ));
    }
    out.extend(crate::effort::unset(cfg));
    out.extend(cfg.file_values.keys().filter_map(|k| {
        let now = crate::settings::retired(k)?;
        Some(format!("aiq no longer reads {k}: {now}; remove the line"))
    }));
    if let Ok((words, from)) = crate::ait::resolve(repo, cfg) {
        out.extend(crate::ait_pin::older_warning(repo, &words, from));
    }
    let Some(dir) = checkout else { return out };
    let missing: Vec<String> = git::run(dir, &["ls-files", "--deleted", "-z"])
        .map(|r| git::split_z(&r.stdout))
        .unwrap_or_default();
    if !missing.is_empty() {
        let shown: Vec<&str> = missing.iter().take(10).map(String::as_str).collect();
        out.push(format!(
            "{} file(s) main has are missing from your checkout ({}{}); git restore brings them back",
            missing.len(),
            shown.join(", "),
            if missing.len() > 10 { ", ..." } else { "" }
        ));
    }
    out
}

fn short(v: &Value) -> String {
    v.as_str().unwrap_or("").chars().take(10).collect()
}

/// When `aiq run` last ticked on this machine (`<AIQ_HOME>/heartbeat`);
/// stale after `stale_tick_minutes` (design §14.6: silence is never success).
/// `aiq status --line`: one line for a SessionStart hook, the most urgent
/// thing first, else a summary.
pub fn cmd_line(repo: &Repo, cfg: &Config) -> Result<Output> {
    let o = status(repo, cfg, true)?;
    let first = o
        .text
        .lines()
        .find(|l| {
            [
                "MAIN RED",
                "PAUSED",
                "NEEDS YOU",
                "AIQ RUN",
                "AIQ VERSION",
                "STALLED",
                "HELD",
                "WARNING",
            ]
            .iter()
            .any(|p| l.starts_with(p))
        })
        .map(str::to_string);
    let j = &o.json;
    let text = first.unwrap_or_else(|| {
        format!(
            "aiq {}: main {} green, {} queued, {}",
            repo.project,
            short(&j["main"]["sha"]),
            j["queue"].as_array().map_or(0, Vec::len),
            match j["run"]["minutes_ago"].as_u64() {
                Some(m) => format!("last tick {m} min ago"),
                None => "aiq run has never ticked".to_string(),
            }
        )
    });
    let text = format!(
        "{}{}",
        if text.starts_with("aiq ") {
            ""
        } else {
            "aiq: "
        },
        text
    );
    Ok(Output::new(json!({"line": text}), text))
}

pub fn heartbeat(cfg: &Config) -> Result<Value> {
    let path = crate::home::dir()?.join("heartbeat");
    let last = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok());
    let limit = cfg.num("stale_tick_minutes")?;
    let mut v = match last {
        None => json!({"last_tick_ms": null, "minutes_ago": null, "stale": true}),
        Some(ms) => {
            let ago = u64::try_from((crate::events::now_i64() - ms).max(0) / 60_000).unwrap_or(0);
            json!({"last_tick_ms": ms, "minutes_ago": ago, "stale": ago >= limit})
        }
    };
    v["aiq"] = crate::installed::versions();
    Ok(v)
}
