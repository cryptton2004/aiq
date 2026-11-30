//! Prompt hygiene and start-up cost (design §16, items 1 and 23).
//!
//! - `aiq lint-prompts`: for every `prompt.*` file in the config, its
//!   length and how many lines are prohibitions ("never", "don't", "do
//!   not", "must not"). Rules the referee owns belong in code, so a prompt
//!   with more than `prompt_prohibitions_max` (default 3) fails (exit 7).
//! - `aiq boot-cost`: runs each configured engine command (`engine.*` and,
//!   if set, `clean.*`) once in the repository with a one-line brief and
//!   reports the tokens of its first request: what every worker pays before
//!   it reads its task. The owner runs it on the PC where workers run.

use crate::config::{Config, Repo};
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
    let max = cfg.number("prompt_prohibitions_max", 3)? as usize;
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
    let keys: Vec<(String, String)> = cfg
        .values
        .iter()
        .filter(|(k, _)| k.starts_with("engine.") || k.starts_with("clean."))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if keys.is_empty() {
        return Err(AiqError::config("no engine.<name> is configured")
            .next("set engine.claude = <command> in tools/aiq/default.cfg"));
    }
    let dir = repo.state_dir()?.join("boot-cost");
    std::fs::create_dir_all(dir.join("pack"))?;
    let brief = dir.join("brief.md");
    std::fs::write(&brief, "Reply with the single word OK and stop.\n")?;
    let mut rows = Vec::new();
    for (key, line) in keys {
        let engine = key.split_once('.').map_or("", |(_, e)| e);
        let tier = cfg.get("tier.standard", "claude:sonnet");
        let model = match tier.split_once(':') {
            Some((e, m)) if e == engine => m.to_string(),
            _ => String::new(),
        };
        let words: Vec<String> = crate::proc::split(&line)?
            .into_iter()
            .map(|w| {
                w.replace("{model}", &model)
                    .replace("{session}", &crate::launch::uuid())
                    .replace("{pack}", &dir.join("pack").to_string_lossy())
            })
            .collect();
        let mut c = crate::proc::command(&words, &repo.root)?;
        c.stdin(std::fs::File::open(&brief)?);
        let log = dir.join(format!("{key}.log"));
        let ended = crate::proc::run_logged(c, &log, Duration::from_secs(300), &mut |_| Ok(()))?;
        // A failed run (not signed in, a bad command) measures nothing.
        let boot = if ended.code == Some(0) {
            first_input(&log)
        } else {
            Value::Null
        };
        rows.push(
            json!({"command": key, "boot_tokens": boot, "code": ended.code,
            "seconds": ended.seconds, "log": log.to_string_lossy()}),
        );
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
    let mut t = String::new();
    for r in &rows {
        t.push_str(&format!(
            "{}: {} start-up tokens ({}s, exit {})\n",
            r["command"].as_str().unwrap_or(""),
            r["boot_tokens"],
            r["seconds"],
            r["code"]
        ));
    }
    Ok(Output::new(json!({"runs": rows}), t))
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
