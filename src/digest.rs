//! Log digests (design §11): aiq reduces a worker's stream-json log to a
//! small structured digest itself, in code, so no model ever reads a raw
//! log. `aiq log <job> [--digest | --tail N | --grep p]` is the only way a
//! model gets at a log.

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::output::{Output, line};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// The digest of one worker log: tool calls by name, denied calls, files
/// changed, commits, criteria touched, errors (deduplicated, first and
/// last), the last assistant message and the engine's plan-usage report.
pub fn of_log(log: &Path) -> Value {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let mut tools: BTreeMap<String, u64> = BTreeMap::new();
    let mut files: Vec<String> = Vec::new();
    let mut errors: Vec<(String, u64)> = Vec::new();
    let (mut denied, mut commits, mut criteria) = (0u64, 0u64, 0u64);
    let mut last = String::new();
    let mut result = Value::Null;
    let mut limits = Value::Null;
    let mut agents = Subagents::default();
    for l in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(l.trim()) else {
            continue;
        };
        agents.read(&v);
        if v["type"] == "result" {
            result = json!({"subtype": v["subtype"], "is_error": v["is_error"],
                "turns": v["num_turns"], "cost_usd": v["total_cost_usd"]});
        }
        if v["type"].as_str().is_some_and(|t| t.contains("rate_limit")) {
            limits = v.get("rate_limit_info").cloned().unwrap_or(v.clone());
        }
        for t in v["message"]["content"].as_array().into_iter().flatten() {
            match t["type"].as_str() {
                Some("tool_use") => {
                    let name = t["name"].as_str().unwrap_or("?");
                    *tools.entry(name.to_string()).or_default() += 1;
                    if let Some(f) = t["input"]["file_path"].as_str()
                        && matches!(name, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
                        && !files.iter().any(|x| x == f)
                    {
                        files.push(f.to_string());
                    }
                    let cmd = t["input"]["command"].as_str().unwrap_or("");
                    if cmd.contains("git commit") {
                        commits += 1;
                    }
                    if cmd.contains("criteria") && cmd.contains("--check") {
                        criteria += 1;
                    }
                }
                Some("tool_result") if t["is_error"] == true => {
                    let body = match &t["content"] {
                        Value::String(s) => s.clone(),
                        c => c.to_string(),
                    };
                    let low = body.to_lowercase();
                    if low.contains("permission") || low.contains("denied") {
                        denied += 1;
                    }
                    let key = line(&body, 160);
                    match errors.iter_mut().find(|(e, _)| *e == key) {
                        Some((_, n)) => *n += 1,
                        None => errors.push((key, 1)),
                    }
                }
                Some("text") if v["type"] == "assistant" => {
                    if let Some(s) = t["text"].as_str() {
                        last = line(s, 300);
                    }
                }
                _ => {}
            }
        }
    }
    let errs: Vec<Value> = match errors.len() {
        0 => Vec::new(),
        1 => vec![json!({"text": errors[0].0, "count": errors[0].1})],
        n => vec![
            json!({"text": errors[0].0, "count": errors[0].1, "first": true}),
            json!({"text": errors[n - 1].0, "count": errors[n - 1].1, "last": true, "distinct": n}),
        ],
    };
    json!({"tools": tools, "denied": denied, "files": files, "commits": commits,
        "criteria": criteria, "errors": errs, "last": last, "result": result,
        "plan_usage": limits, "lines": text.lines().count(), "subagents_cut": agents.cut()})
}

/// The engine's own subagents (not those a subagent started), by run:
/// what each was for and how it last stood, and the tasks the main agent
/// stopped itself.
#[derive(Default)]
struct Subagents {
    runs: Vec<(String, String, String, String)>,
    stopped: Vec<String>,
}

impl Subagents {
    fn read(&mut self, v: &Value) {
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        if v["type"] == "system" {
            match v["subtype"].as_str() {
                Some("task_started")
                    if v["task_type"] == "local_agent" && v["owned_by_subagent"] != true =>
                {
                    self.runs.push((
                        s("run_id"),
                        s("task_id"),
                        s("description"),
                        "running".into(),
                    ));
                }
                Some("task_notification") | Some("task_updated") => {
                    let status = v["status"]
                        .as_str()
                        .or(v["patch"]["status"].as_str())
                        .unwrap_or("");
                    let run = s("run_id");
                    if !status.is_empty()
                        && let Some(r) = self.runs.iter_mut().find(|r| r.0 == run)
                    {
                        r.3 = status.to_string();
                    }
                }
                _ => {}
            }
        }
        for t in v["message"]["content"].as_array().into_iter().flatten() {
            if t["type"] == "tool_use"
                && matches!(t["name"].as_str(), Some("TaskStop" | "KillShell"))
            {
                for x in t["input"].as_object().into_iter().flatten() {
                    if let Some(id) = x.1.as_str() {
                        self.stopped.push(id.to_string());
                    }
                }
            }
        }
    }

    /// Subagents still running when the engine exited (or killed by its
    /// exit): what each was for.
    fn cut(&self) -> Vec<String> {
        self.runs
            .iter()
            .filter(|r| matches!(r.3.as_str(), "running" | "killed" | "stopped"))
            .filter(|r| !self.stopped.contains(&r.1))
            .map(|r| r.2.clone())
            .collect()
    }
}

/// A job's log path, its data, its kind and its state.
fn job_log(repo: &Repo, job: i64) -> Result<(String, Value, String, String)> {
    let c = db::open()?;
    let (data, kind, state, col): (String, String, String, Option<String>) = c
        .query_row(
            "SELECT data, kind, state, log FROM jobs WHERE project = ?1 AND id = ?2",
            params![repo.project, job],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .db()
        .map_err(|_| AiqError::new("NOT_FOUND", format!("no job {job} in {}", repo.project)))?;
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    let path = d["log"]
        .as_str()
        .map(str::to_string)
        .or(col)
        .unwrap_or_default();
    Ok((path, d, kind, state))
}

/// How a job ended, in words: what the worker recorded, else its state
/// (a job is "running" only while it runs).
fn ended(d: &Value, state: &str) -> String {
    match d["why"].as_str() {
        Some(w) => w.to_string(),
        None => state.to_string(),
    }
}

/// The run as readable steps, oldest first, the last `max` of them: what
/// the worker said, each tool call with its file, command or pattern, and
/// each failed call. Made here, in code, for the owner's dashboard.
pub fn steps(log: &Path, max: usize) -> Vec<Value> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let mut out: Vec<Value> = Vec::new();
    for l in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(l.trim()) else {
            continue;
        };
        if v["type"] == "result" {
            let t = format!("finished: {}", v["subtype"].as_str().unwrap_or("?"));
            out.push(json!({"kind": "end", "text": t}));
        }
        for t in v["message"]["content"].as_array().into_iter().flatten() {
            let step = match t["type"].as_str() {
                Some("text") => {
                    let s = t["text"].as_str().unwrap_or("").trim();
                    (!s.is_empty()).then(|| json!({"kind": "says", "text": line(s, 600)}))
                }
                Some("tool_use") => {
                    let i = &t["input"];
                    let what = [
                        "file_path",
                        "command",
                        "pattern",
                        "path",
                        "url",
                        "description",
                    ]
                    .iter()
                    .find_map(|k| i[*k].as_str())
                    .unwrap_or("");
                    let name = t["name"].as_str().unwrap_or("?");
                    Some(json!({"kind": "tool", "text": line(&format!("{name} {what}"), 300)}))
                }
                Some("tool_result") if t["is_error"] == true => {
                    let body = match &t["content"] {
                        Value::String(s) => s.clone(),
                        c => c.to_string(),
                    };
                    Some(json!({"kind": "error", "text": line(&body, 300)}))
                }
                _ => None,
            };
            out.extend(step);
        }
    }
    let from = out.len().saturating_sub(max);
    out.split_off(from)
}

/// `aiq log <job> [--digest | --tail N | --grep pattern]`.
pub fn cmd_log(repo: &Repo, job: &str, tail: Option<&str>, grep: Option<&str>) -> Result<Output> {
    let job: i64 = job
        .parse()
        .map_err(|_| AiqError::usage(format!("'{job}' is not a job number")))?;
    let (path, d, kind, state) = job_log(repo, job)?;
    if let Some(n) = tail {
        let n: usize = n
            .parse()
            .map_err(|_| AiqError::usage("--tail takes a number of lines"))?;
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let lines: Vec<String> = text.lines().map(|l| line(l, 400)).collect();
        let from = lines.len().saturating_sub(n.min(200));
        let tail = lines[from..].to_vec();
        return Ok(Output::new(
            json!({"job": job, "tail": tail}),
            tail.join("\n"),
        ));
    }
    if let Some(p) = grep {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let hits: Vec<String> = text
            .lines()
            .enumerate()
            .filter(|(_, l)| l.contains(p))
            .take(50)
            .map(|(i, l)| format!("{}: {}", i + 1, line(l, 400)))
            .collect();
        return Ok(Output::new(
            json!({"job": job, "grep": p, "lines": hits}),
            hits.join("\n"),
        ));
    }
    if kind == "gate" {
        let red = state == "failed";
        let diag = crate::redgate::diagnose(
            Path::new(&path),
            Path::new(&path)
                .parent()
                .map(|p| p.join("results"))
                .as_deref(),
            "",
        );
        let head = if !red {
            String::new()
        } else if diag.step.is_none() {
            "\nfailed step: (the gate named none; see its log)".to_string()
        } else {
            format!("\nfailed step: {}", diag.headline())
        };
        let text = format!(
            "job {job}: gate {}\nlog: {path}{head}\n",
            match state.as_str() {
                "ok" => "green",
                "failed" => "red",
                s => s,
            }
        );
        let v = json!({"job": job, "kind": "gate", "state": state, "log": path,
            "step": diag.step, "errors": diag.errors});
        return Ok(Output::new(v, text));
    }
    let dg = if d["digest"].is_object() {
        d["digest"].clone()
    } else {
        of_log(Path::new(&path))
    };
    let tools: Vec<String> = dg["tools"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| format!("{k} {v}"))
        .collect();
    let text = format!(
        "job {job}: {}\ntools: {}; denied {}\nfiles: {}\ncommits {}, criteria checked {}\n{}last: {}\n",
        ended(&d, &state),
        if tools.is_empty() {
            "none".to_string()
        } else {
            tools.join(", ")
        },
        dg["denied"],
        dg["files"].as_array().map_or(0, Vec::len),
        dg["commits"],
        dg["criteria"],
        dg["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| format!(
                "error x{}: {}\n",
                e["count"],
                e["text"].as_str().unwrap_or("")
            ))
            .collect::<String>(),
        dg["last"].as_str().unwrap_or("")
    );
    Ok(Output::new(
        json!({"job": job, "kind": kind, "state": state, "digest": dg}),
        text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subagent_killed_by_the_engine_exiting_counts_as_cut() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-digest-sub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("engine.log");
        let lines = [
            json!({"type":"system","subtype":"task_started","task_id":"a1","run_id":"r1","task_type":"local_agent","description":"first try"}),
            json!({"type":"system","subtype":"task_notification","task_id":"a1","run_id":"r1","status":"completed"}),
            json!({"type":"system","subtype":"task_started","task_id":"a1","run_id":"r2","task_type":"local_agent","description":"fix merged build"}),
            json!({"type":"system","subtype":"task_started","task_id":"b1","run_id":"r3","task_type":"local_agent","owned_by_subagent":true,"description":"inner"}),
            json!({"type":"system","subtype":"task_started","task_id":"c1","run_id":"r4","task_type":"local_agent","description":"stopped on purpose"}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"TaskStop","input":{"task_id":"c1"}}]}}),
            json!({"type":"system","subtype":"task_updated","task_id":"c1","run_id":"r4","patch":{"status":"killed"}}),
            json!({"type":"system","subtype":"task_updated","task_id":"a1","run_id":"r2","patch":{"status":"killed"}}),
            json!({"type":"result","subtype":"success","result":"The subagent is still working"}),
        ];
        let text: Vec<String> = lines.iter().map(Value::to_string).collect();
        std::fs::write(&log, text.join("\n")).unwrap();
        let d = of_log(&log);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(d["subagents_cut"], json!(["fix merged build"]));
    }

    #[test]
    fn digest_counts_tools_files_and_errors() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-digest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log.jsonl");
        let lines = [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"src/a.rs"}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"git commit -m x"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","is_error":true,"content":"Permission denied for Bash"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done."}]}}"#,
            r#"{"type":"result","subtype":"success","num_turns":3}"#,
        ];
        std::fs::write(&log, lines.join("\n")).unwrap();
        let d = of_log(&log);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(d["tools"]["Edit"], 1);
        assert_eq!(d["files"], json!(["src/a.rs"]));
        assert_eq!(d["commits"], 1);
        assert_eq!(d["denied"], 1);
        assert_eq!(d["last"], "Done.");
        assert_eq!(d["result"]["subtype"], "success");
    }
}
