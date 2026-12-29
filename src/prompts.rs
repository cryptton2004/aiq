//! Prompt hygiene and start-up cost (design §16, items 1 and 23).
//!
//! - `aiq lint-prompts`: for every `prompt.*` file in the config, its
//!   length and how many lines are prohibitions ("never", "don't", "do
//!   not", "must not"). Rules the referee owns belong in code, so a prompt
//!   with more than `prompt_prohibitions_max` (default 3) fails (exit 7).
//! - `aiq boot-cost`: runs each configured engine command (`engine.*` and,
//!   if set, `clean.*`) once in the repository with a one-line brief and
//!   reports the tokens of its first request: what every worker pays before
//!   it reads its task, as a build runs it and as each other kind of job
//!   does where its tools or skills differ. The owner runs it on the PC
//!   where workers run.

use crate::config::{Config, Repo};
use crate::db::Db;
use crate::error::{AiqError, Result};
use crate::output::Output;
use serde_json::{Value, json};
use std::time::Duration;

fn prohibition(line: &str) -> bool {
    let l = format!(
        " {} ",
        line.to_lowercase()
            .replace('\u{2019}', "'")
            .trim_start_matches(['-', '*', ' ', '>'])
    );
    [" never ", " don't ", " do not ", " must not "]
        .iter()
        .any(|w| l.contains(w))
}

pub fn cmd_lint(repo: &Repo, cfg: &Config) -> Result<Output> {
    let max = cfg.num("prompt_prohibitions_max")? as usize;
    let mut rows = Vec::new();
    let mut bad = 0;
    for (key, file) in cfg.values.iter().filter(|(k, _)| k.starts_with("prompt.")) {
        let text = std::fs::read_to_string(repo.root.join(file))
            .map_err(|e| AiqError::config(format!("{key} = {file}: {e}")))?;
        let lines: Vec<&str> = text.lines().collect();
        let found: Vec<String> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| prohibition(l))
            .map(|(i, l)| format!("{}: {}", i + 1, l.trim()))
            .collect();
        let ok = found.len() <= max;
        if !ok {
            bad += 1;
        }
        rows.push(json!({"key": key, "file": file, "lines": lines.len(),
            "words": text.split_whitespace().count(), "prohibitions": found, "ok": ok}));
    }
    let mut t = String::new();
    for r in &rows {
        let n = r["prohibitions"].as_array().map_or(0, Vec::len);
        t.push_str(&format!(
            "{} {}: {} lines, {} words, {n} prohibition lines\n",
            if r["ok"] == true { "ok" } else { "TOO MANY" },
            r["file"].as_str().unwrap_or(""),
            r["lines"],
            r["words"]
        ));
        for p in r["prohibitions"].as_array().into_iter().flatten() {
            t.push_str(&format!("  {}\n", p.as_str().unwrap_or("")));
        }
    }
    if rows.is_empty() {
        t.push_str("no prompt.* files are configured\n");
    }
    let mut out = Output::new(json!({"prompts": rows, "max": max}), t);
    if bad > 0 {
        out.exit = 7;
    }
    Ok(out)
}

pub fn cmd_boot_cost(repo: &Repo, cfg: &Config) -> Result<Output> {
    let base: Vec<(String, String)> = cfg
        .values
        .iter()
        .filter(|(k, _)| k.starts_with("engine.") || k.starts_with("clean."))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if base.is_empty() {
        return Err(AiqError::config("no engine.<name> is configured")
            .next("set engine.claude = <command> in tools/aiq/default.cfg"));
    }
    // Each command as a build runs it (made lean, crate::lean), then as
    // every other kind of job runs it where that differs: its tools
    // (`+ tools.<kind>`) or its skills (`+ skills.<kind>`).
    let mut keys: Vec<(String, String, &str)> = Vec::new();
    for (key, line) in &base {
        let plain = crate::lean::apply(cfg, "build", line);
        keys.push((key.clone(), plain.clone(), "build"));
        // Skills tell commands apart only where the command loads them.
        let skills = |cmd: &str, kind: &str| {
            if cmd.contains("--plugin-dir") {
                crate::skills::names(cfg, kind)
            } else {
                Vec::new()
            }
        };
        let mut seen = vec![(plain.clone(), skills(&plain, "build"))];
        for kind in crate::skills::ROLES {
            let cmd = crate::launch::with_tools(cfg, kind, line);
            let this = (cmd.clone(), skills(&cmd, kind));
            if seen.contains(&this) {
                continue;
            }
            let by = if cfg.values.contains_key(&format!("tools.{kind}")) {
                "tools"
            } else {
                "skills"
            };
            keys.push((format!("{key} + {by}.{kind}"), cmd, kind));
            seen.push(this);
        }
    }
    let dir = repo.state_dir()?.join("boot-cost");
    std::fs::create_dir_all(&dir)?;
    let brief = dir.join("brief.md");
    std::fs::write(&brief, "Reply with the single word OK and stop.\n")?;
    let mut rows = Vec::new();
    for (key, line, kind) in keys {
        let engine = key
            .split_once('.')
            .map_or("", |(_, e)| e.split(' ').next().unwrap_or(e));
        let tier = cfg.get("tier.standard", "claude:sonnet");
        let model = match tier.split_once(':') {
            Some((e, m)) if e == engine => m.to_string(),
            _ => String::new(),
        };
        // Each kind's own pack, with its skills, as a job of that kind gets.
        let pack = dir.join(format!("pack-{kind}"));
        if pack.exists() {
            std::fs::remove_dir_all(&pack)?;
        }
        std::fs::create_dir_all(&pack)?;
        let skills = crate::skills::prepare(repo, cfg, kind, "", &pack)?;
        let mut words: Vec<String> = crate::proc::split(&line)?
            .into_iter()
            .map(|w| {
                w.replace("{model}", &model)
                    .replace("{session}", &crate::launch::uuid())
                    .replace("{pack}", &pack.to_string_lossy())
            })
            .collect();
        // Measured at the standard tier's effort, as its model is.
        let effort = crate::effort::apply(cfg, "standard", &mut words)?;
        let mut c = crate::proc::command(&words, &repo.root)?;
        if let Some((k, v)) = &effort.env {
            c.env(k, v);
        }
        c.stdin(std::fs::File::open(&brief)?);
        let log = dir.join(format!("{}.log", key.replace(" + ", "+")));
        let ended = crate::proc::run_logged(c, &log, Duration::from_secs(300), &mut |_| Ok(()))?;
        // A failed run (not signed in, a bad command) measures nothing. The
        // one-line brief is taken off as a build's alarm takes off its brief.
        let bytes = std::fs::metadata(&brief).map_or(0, |m| m.len());
        let boot = match first_input(&log).as_u64() {
            Some(t) if ended.code == Some(0) => json!(crate::canary::start_up(t, bytes).0),
            _ => Value::Null,
        };
        let loads = words.iter().any(|w| w == "--plugin-dir");
        let names: Vec<&str> = skills.found.iter().map(|(n, _)| n.as_str()).collect();
        rows.push(json!({"command": key, "kind": kind, "boot_tokens": boot,
            "skills": if loads { json!(names) } else { json!([]) },
            "skills_missing": if loads { json!(skills.missing) } else { json!([]) },
            "code": ended.code, "seconds": ended.seconds, "log": log.to_string_lossy()}));
    }
    let failed: Vec<String> = rows
        .iter()
        .filter(|r| r["boot_tokens"].is_null())
        .map(|r| {
            format!(
                "{} (exit {}, log {})",
                r["command"].as_str().unwrap_or(""),
                r["code"],
                r["log"].as_str().unwrap_or("")
            )
        })
        .collect();
    if !failed.is_empty() {
        return Err(AiqError::new(
            "CHECK_FAILED",
            format!("no start-up cost was measured for: {}", failed.join("; ")),
        )
        .next("check that the command runs and is signed in (see its log), then run aiq boot-cost again"));
    }
    crate::events::append(repo, None, "boot-cost", "measured", json!({"runs": rows}))?;
    // What a build starts with: the largest of the engine commands as built.
    let build_boot = rows
        .iter()
        .filter(|r| {
            r["command"]
                .as_str()
                .is_some_and(|c| c.starts_with("engine.") && !c.contains(" + "))
        })
        .filter_map(|r| r["boot_tokens"].as_u64())
        .max();
    let cleared = match build_boot {
        Some(b) => crate::canary::measured_boot(repo, cfg, b)?,
        None => false,
    };
    let mut t = String::new();
    for r in &rows {
        let list = |k: &str| {
            r[k].as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        };
        t.push_str(&format!(
            "{}: {} start-up tokens ({}s, exit {}){}{}\n",
            r["command"].as_str().unwrap_or(""),
            r["boot_tokens"],
            r["seconds"],
            r["code"],
            match list("skills") {
                s if s.is_empty() => String::new(),
                s => format!(", skills: {s}"),
            },
            match list("skills_missing") {
                s if s.is_empty() => String::new(),
                s => format!(", not on this PC: {s}"),
            }
        ));
    }
    if cleared {
        t.push_str("the start-up cost alarm is cleared: the build command is within boot_budget\n");
    }
    Ok(Output::new(
        json!({"runs": rows, "alarm_cleared": cleared}),
        t,
    ))
}

/// The first request's input tokens in a stream-json log.
fn first_input(log: &std::path::Path) -> Value {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    for l in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(l.trim()) else {
            continue;
        };
        // An engine's own placeholder (an error, not a model request).
        if v["message"]["model"] == "<synthetic>" {
            continue;
        }
        let u = if v["message"]["usage"].is_object() {
            &v["message"]["usage"]
        } else {
            &v["usage"]
        };
        if u.is_object() {
            let n = |k: &str| u[k].as_i64().unwrap_or(0);
            return json!(
                n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens")
            );
        }
    }
    Value::Null
}

/// The arm of the prohibition-list comparison (design §16, item 24) an
/// issue's builds are in, with `prohibition_trial = on`: the issue id's
/// bytes decide, so every build of one issue sees the same brief.
pub fn arm(cfg: &Config, id: &str) -> Option<&'static str> {
    cfg.on("prohibition_trial").then(|| {
        if id.bytes().map(u32::from).sum::<u32>() % 2 == 0 {
            "with"
        } else {
            "without"
        }
    })
}

const OPEN: &str = "<!-- prohibitions -->";
const CLOSE: &str = "<!-- /prohibitions -->";

/// A prompt file for a brief: the marker lines dropped, and the block
/// between them too in the `without` arm.
pub fn apply_arm(text: &str, arm: Option<&str>) -> String {
    let mut out = String::new();
    let mut inside = false;
    for l in text.lines() {
        match l.trim() {
            OPEN => inside = true,
            CLOSE => inside = false,
            _ if inside && arm == Some("without") => {}
            _ => {
                out.push_str(l);
                out.push('\n');
            }
        }
    }
    out
}

/// `aiq prohibitions`: the comparison so far, per arm: issues built,
/// published, build tokens per publish and the redo rate (issues refused
/// at least once).
pub fn cmd_trial(repo: &Repo) -> Result<Output> {
    let c = crate::db::open()?;
    let mut rows = Vec::new();
    let mut t = String::new();
    for arm in ["with", "without"] {
        let (issues, published, tokens, redone): (i64, i64, i64, i64) = c
            .query_row(
                "WITH b AS (SELECT DISTINCT issue FROM jobs WHERE project = ?1 AND kind = 'build'
                   AND json_extract(data, '$.arm') = ?2)
                 SELECT (SELECT COUNT(*) FROM b),
                   (SELECT COUNT(DISTINCT issue) FROM events WHERE project = ?1 AND kind = 'publish'
                      AND to_state = 'published' AND issue IN (SELECT issue FROM b)),
                   (SELECT COALESCE(SUM(COALESCE(tokens_in, 0) + COALESCE(tokens_out, 0)), 0) FROM jobs
                      WHERE project = ?1 AND kind = 'build' AND issue IN (SELECT issue FROM b)),
                   (SELECT COUNT(DISTINCT issue) FROM events WHERE project = ?1 AND kind = 'integrate'
                      AND to_state = 'refused' AND issue IN (SELECT issue FROM b))",
                rusqlite::params![repo.project, arm],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .db()?;
        let per = (published > 0).then(|| tokens / published);
        let redo = (issues > 0).then_some(redone as f64 / issues as f64);
        t.push_str(&format!(
            "{arm} the prohibition list: {issues} issues, {published} published, {} tokens per publish, redo {}\n",
            per.map_or("-".to_string(), |n| n.to_string()),
            redo.map_or("-".to_string(), |r| format!("{:.0}%", r * 100.0))
        ));
        rows.push(json!({"arm": arm, "issues": issues, "published": published,
            "tokens_per_publish": per, "redo_rate": redo}));
    }
    Ok(Output::new(json!({"arms": rows}), t))
}

#[cfg(test)]
mod tests {
    use super::prohibition;

    #[test]
    fn finds_prohibitions() {
        assert!(prohibition("Never push to main."));
        assert!(prohibition("You must not edit the gate."));
        assert!(prohibition("- Don't stash."));
        assert!(!prohibition("Commit on the task branch."));
        assert!(!prohibition("Nevertheless, keep it short."));
    }
}
