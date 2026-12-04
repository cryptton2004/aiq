//! `aiq worker <job>`: the process that runs one headless model job (design
//! §3, §11, slice S5). `aiq tick` starts it detached and returns; it outlives
//! the tick, runs the engine with the brief on its standard input, and
//! records how the engine ended. The next tick reads that record.
//!
//! The watchdog lives here, since this process owns the engine: past
//! `timeout.<kind>` minutes, or with no new log output for `stall_minutes`,
//! the engine is stopped. Token usage is read from the engine's
//! stream-json log (the last `result` message).

use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::now_i64;
use crate::output::Output;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::fs::File;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// One minute, in milliseconds. Tests shorten it with `AIQ_TEST_MINUTE_MS`
/// so a timeout or a stall takes seconds; nothing else reads it.
/// How a job the owner stopped says why it ended.
pub const OWNER_STOP: &str = "owner: ";

pub fn minute_ms() -> u64 {
    std::env::var("AIQ_TEST_MINUTE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60_000)
}

pub fn cmd_worker(job: i64) -> Result<Output> {
    let c = db::open()?;
    let (state, data): (String, String) = c
        .query_row(
            "SELECT state, data FROM jobs WHERE id = ?1",
            params![job],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .db()?;
    if state != "starting" {
        return Err(AiqError::new(
            "REFUSED",
            format!("job {job} is {state}, not starting"),
        ));
    }
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    c.execute(
        "UPDATE jobs SET state = 'running', pid = ?1 WHERE id = ?2",
        params![std::process::id(), job],
    )
    .db()?;
    // A job placed on an agent: this process hands it over and waits.
    let ended = match d["machine"].as_str() {
        Some(m) => crate::relay::job(job, &d, m),
        None => run(&d),
    };
    // Start-up is measured on fresh sessions only: a resumed one replays
    // its earlier conversation in its first request.
    let fresh = d["resumed_session"] != true;
    let (code, why, boot) = match &ended {
        Ok((code, why, boot)) => (*code, why.clone(), boot.filter(|_| fresh)),
        Err(e) => (
            None,
            format!("could not run the engine: {}", e.message),
            None,
        ),
    };
    let log = PathBuf::from(d["log"].as_str().unwrap_or(""));
    let usage = usage(&log);
    let digest = crate::digest::of_log(&log);
    let why = match cut_short(&digest) {
        Some(cut) if code == Some(0) => cut,
        _ => why,
    };
    let seen = json!({"engine_result": usage.2, "digest": digest});
    let aiq_error = crate::aiq_errors::classify(code, &log, &seen);
    // A rework of a red gate: its failing tests again, before the review.
    let recheck = match code {
        Some(0) => crate::recheck::run(&d),
        _ => Value::Null,
    };
    if !digest["plan_usage"].is_null() {
        let at = json!({"at_ms": now_i64(), "info": digest["plan_usage"]});
        let _ = db::kv_set(&c, "*", "plan_usage", &at.to_string());
    }
    db::write(&c, |c| {
        c.execute(
            "UPDATE jobs SET state = 'exited', code = ?1, ended = ?2, tokens_in = ?3,
                    tokens_out = ?4, data = json_set(data, '$.why', ?5, '$.engine_result', json(?6),
                    '$.boot_tokens', ?8, '$.digest', json(?9), '$.context_tokens', ?10,
                    '$.aiq_error', ?11, '$.recheck_result', json(?12))
             WHERE id = ?7",
            params![
                code,
                now_i64(),
                usage.0,
                usage.1,
                why,
                usage.2.to_string(),
                job,
                boot,
                digest.to_string(),
                last_context(&log),
                aiq_error,
                recheck.to_string()
            ],
        )
        .db()?;
        Ok(())
    })?;
    Ok(Output::new(
        json!({"job": job, "code": code, "why": why}),
        format!("job {job}: {why}"),
    ))
}

/// Why a run that exited 0 is not finished: its engine ended while a
/// subagent it started was still working, so that work was cut off.
pub fn cut_short(digest: &Value) -> Option<String> {
    let cut: Vec<&str> = digest["subagents_cut"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    (!cut.is_empty()).then(|| {
        format!(
            "{SUBAGENT_CUT}the engine exited while its subagent was still working ({}); \
             that work was cut off, so finish it yourself in this session and do not start subagents",
            cut.join("; ")
        )
    })
}

/// How the reason of a run cut short by its subagent starts.
pub const SUBAGENT_CUT: &str = "subagent cut off: ";

/// Runs the engine; returns its exit code (`None` when it was stopped), why
/// it ended, and its start-up tokens (the first request's input).
pub fn run(d: &Value) -> Result<(Option<i32>, String, Option<i64>)> {
    let words: Vec<String> = d["words"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().map(str::to_string))
        .collect();
    let dir = PathBuf::from(d["dir"].as_str().unwrap_or("."));
    let mut c = crate::proc::command(&words, &dir)?;
    for pair in d["env"].as_array().into_iter().flatten() {
        if let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str()) {
            c.env(k, v);
        }
    }
    let log = PathBuf::from(d["log"].as_str().unwrap_or(""));
    let f = File::create(&log)?;
    let g = f.try_clone()?;
    let brief = File::open(d["brief"].as_str().unwrap_or(""))?;
    c.stdin(Stdio::from(brief))
        .stdout(Stdio::from(f))
        .stderr(Stdio::from(g));
    let prog = words.first().cloned().unwrap_or_default();
    let child = c
        .spawn()
        .map_err(|e| AiqError::config(format!("could not start {prog}: {e}")))?;
    let minute = minute_ms();
    let timeout = Duration::from_millis(d["timeout_min"].as_u64().unwrap_or(150) * minute);
    let stall = Duration::from_millis(d["stall_min"].as_u64().unwrap_or(20) * minute);
    let budget = d["budget"].as_i64().unwrap_or(0);
    let ceiling = d["ceiling"].as_i64().unwrap_or(0);
    // A tool call still running (a long pre-gate or test run) writes no
    // output: it gets `stall_tool_minutes`, not `stall_minutes`.
    let tool_stall = Duration::from_millis(d["tool_stall_min"].as_u64().unwrap_or(90) * minute);
    let limits = Limits {
        timeout,
        stall,
        tool_stall: tool_stall.max(stall),
        budget,
        ceiling,
    };
    watch(child, &log, &dir, &limits)
}

/// When the watchdog stops the engine.
#[derive(Clone, Copy)]
struct Limits {
    timeout: Duration,
    stall: Duration,
    tool_stall: Duration,
    budget: i64,
    ceiling: i64,
}

/// Token use as the log grows: the first request's input (start-up cost)
/// and the running total that counts against the budget (fresh input,
/// cache writes and output; cache reads are left out).
#[derive(Default)]
struct Meter {
    read: usize,
    boot: Option<i64>,
    used: i64,
    /// Every input token so far (cache reads too, subagents too), each
    /// request counted once: what the rework ceiling measures.
    total_in: i64,
    seen: std::collections::HashSet<String>,
    /// The worker's folder, whose HEAD marks progress.
    dir: PathBuf,
    head: String,
    /// Tool calls (name and input) since HEAD last moved, and their counts.
    calls: std::collections::HashMap<String, u32>,
    /// A tool call repeated 3 times with no commit in between (§11).
    looped: Option<String>,
    /// Tool calls started and not yet answered (their `tool_use` ids).
    open: std::collections::HashSet<String>,
}

impl Meter {
    fn feed(&mut self, log: &std::path::Path) {
        let text = std::fs::read(log).unwrap_or_default();
        if text.len() <= self.read {
            return;
        }
        let new = &text[self.read..];
        let Some(end) = new.iter().rposition(|b| *b == b'\n') else {
            return;
        };
        for line in String::from_utf8_lossy(&new[..end]).lines() {
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if v["type"] == "user" {
                for t in v["message"]["content"].as_array().into_iter().flatten() {
                    if let Some(id) = t["tool_use_id"].as_str() {
                        self.open.remove(id);
                    }
                }
            }
            if v["type"] != "assistant" {
                continue;
            }
            self.tools(&v);
            if v["message"]["model"] == "<synthetic>" {
                continue;
            }
            let u = if v["message"]["usage"].is_object() {
                &v["message"]["usage"]
            } else {
                &v["usage"]
            };
            if !u.is_object() {
                continue;
            }
            let n = |k: &str| u[k].as_i64().unwrap_or(0);
            if self.boot.is_none() {
                self.boot = Some(
                    n("input_tokens")
                        + n("cache_creation_input_tokens")
                        + n("cache_read_input_tokens"),
                );
            }
            self.used += n("input_tokens") + n("cache_creation_input_tokens") + n("output_tokens");
            let id = v["message"]["id"].as_str().unwrap_or("").to_string();
            if id.is_empty() || self.seen.insert(id) {
                self.total_in += n("input_tokens")
                    + n("cache_creation_input_tokens")
                    + n("cache_read_input_tokens");
            }
        }
        self.read += end + 1;
    }

    /// Counts the message's tool calls; resets when the folder's HEAD moved.
    fn tools(&mut self, v: &Value) {
        for t in v["message"]["content"].as_array().into_iter().flatten() {
            if t["type"] != "tool_use" {
                continue;
            }
            if let Some(id) = t["id"].as_str() {
                self.open.insert(id.to_string());
            }
            let head = crate::git::run(&self.dir, &["rev-parse", "HEAD"])
                .map(|r| r.out().trim().to_string())
                .unwrap_or_default();
            if head != self.head {
                self.head = head;
                self.calls.clear();
            }
            let name = t["name"].as_str().unwrap_or("");
            let n = self
                .calls
                .entry(format!("{name} {}", t["input"]))
                .or_insert(0);
            *n += 1;
            if *n >= 3 && self.looped.is_none() {
                self.looped = Some(name.to_string());
            }
        }
    }
}

fn watch(
    mut child: Child,
    log: &std::path::Path,
    dir: &std::path::Path,
    l: &Limits,
) -> Result<(Option<i32>, String, Option<i64>)> {
    let Limits {
        timeout,
        stall,
        tool_stall,
        budget,
        ceiling,
    } = *l;
    let start = Instant::now();
    let mut size = 0u64;
    let mut moved = Instant::now();
    let mut meter = Meter {
        dir: dir.to_path_buf(),
        ..Meter::default()
    };
    // The dashboard's Stop writes this file (controls::stop_file).
    let stop = PathBuf::from(crate::controls::stop_file(&log.to_string_lossy()));
    loop {
        meter.feed(log);
        if let Some(st) = child.try_wait()? {
            meter.feed(log);
            let code = st.code().unwrap_or(-1);
            return Ok((
                Some(code),
                format!("the engine exited with code {code}"),
                meter.boot,
            ));
        }
        let now = std::fs::metadata(log).map(|m| m.len()).unwrap_or(0);
        if now != size {
            size = now;
            moved = Instant::now();
        }
        let why = if stop.exists() {
            Some(format!("{OWNER_STOP}stopped from the dashboard"))
        } else if budget > 0 && meter.used * 100 >= budget * 85 {
            Some(format!(
                "budget: stopped at 85% of its token budget ({} of {budget} tokens)",
                meter.used
            ))
        } else if ceiling > 0 && meter.total_in >= ceiling {
            Some(format!(
                "{CEILING}{} tokens read, over its ceiling of {ceiling} (three times this project's \
                 median first build); the rest goes to a new session with a tight brief",
                meter.total_in
            ))
        } else if start.elapsed() > timeout {
            Some(format!(
                "stopped at the time limit ({} min)",
                timeout.as_secs() / 60
            ))
        } else if let Some(tool) = &meter.looped {
            Some(format!(
                "stopped: the same {tool} call 3 times with no commit (no progress)"
            ))
        } else if moved.elapsed() > quiet(&meter, stall, tool_stall) {
            Some(format!(
                "stopped: no new output for {} min (no progress{})",
                quiet(&meter, stall, tool_stall).as_secs() / 60,
                if meter.open.is_empty() {
                    ""
                } else {
                    ", with a tool call still running"
                }
            ))
        } else {
            None
        };
        if let Some(why) = why {
            kill_tree(&mut child);
            return Ok((None, why, meter.boot));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// How long the log may stay quiet: longer while a tool call runs.
fn quiet(meter: &Meter, stall: Duration, tool_stall: Duration) -> Duration {
    if meter.open.is_empty() {
        stall
    } else {
        tool_stall
    }
}

fn kill_tree(child: &mut Child) {
    if cfg!(windows) {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Tokens in (fresh, cache writes and cache reads) and out, and the engine's
/// own result line, from the last `result` message of a stream-json log.
/// Above this many tokens of context, a rework starts a fresh session
/// instead of resuming the old one.
pub const RESUME_MAX_CONTEXT: i64 = 150_000;

/// How a rework job stopped at its ceiling says why (see [`watch`]).
pub const CEILING: &str = "stopped at the rework ceiling: ";

/// The context a job's session had at its last request: as recorded, else
/// read from its log, else (a job that died before its first request,
/// such as a usage-limit death) the job it resumed. Jobs from before
/// aiq recorded it (CORE-7-05's job 6, FW-100-66's job 59) were resumed
/// at 370k to 455k tokens because this was unknown.
pub fn context_of(job: i64) -> Result<Option<i64>> {
    let c = db::open()?;
    let mut at = Some(job);
    for _ in 0..20 {
        let Some(j) = at else { break };
        let row: Option<String> = c
            .query_row("SELECT data FROM jobs WHERE id = ?1", params![j], |r| {
                r.get(0)
            })
            .optional()
            .db()?;
        let Some(d) = row.and_then(|d| serde_json::from_str::<Value>(&d).ok()) else {
            break;
        };
        let known = d["context_tokens"]
            .as_i64()
            .or_else(|| {
                d["log"]
                    .as_str()
                    .and_then(|l| last_context(std::path::Path::new(l)))
            })
            .filter(|n| *n > 0);
        if known.is_some() {
            return Ok(known);
        }
        at = d["resumes"].as_i64();
    }
    Ok(None)
}

/// The size of the session's context at its last request (fresh input,
/// cache writes and cache reads; the main conversation's, not a
/// subagent's): what a resume of it replays first.
pub fn last_context(log: &std::path::Path) -> Option<i64> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| {
            v["type"] == "assistant"
                && v["message"]["usage"].is_object()
                && !v["parent_tool_use_id"].is_string()
        })
        .map(|v| {
            let u = &v["message"]["usage"];
            let n = |k: &str| u[k].as_i64().unwrap_or(0);
            n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens")
        })
        // A run that died on a limit ends with an empty request.
        .rfind(|n| *n > 0)
}

fn usage(log: &std::path::Path) -> (Option<i64>, Option<i64>, Value) {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let Some(r) = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .rfind(|v| v["type"] == "result")
    else {
        return (None, None, Value::Null);
    };
    let u = &r["usage"];
    let n = |k: &str| u[k].as_i64().unwrap_or(0);
    let tin = n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens");
    // The engine's result counts its own requests only, not those of the
    // subagents it started (CORE-6-10's job 63: 0.44M recorded, 20.8M
    // read). Each subagent request is counted once, by its message id.
    let (sub_in, sub_out) = subagents(&text);
    let keep = json!({
        "session_id": r["session_id"],
        "subtype": r["subtype"],
        "usage": r["usage"],
        "subagent_tokens": {"in": sub_in, "out": sub_out},
        "result": r["result"].as_str().map(|s| s.chars().take(2000).collect::<String>()),
    });
    if u.is_null() {
        return (None, None, keep);
    }
    (Some(tin + sub_in), Some(n("output_tokens") + sub_out), keep)
}

/// Input and output tokens of the subagents' requests in a log.
fn subagents(text: &str) -> (i64, i64) {
    let mut seen = std::collections::HashSet::new();
    let (mut tin, mut tout) = (0, 0);
    for v in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
    {
        if v["type"] != "assistant" || !v["parent_tool_use_id"].is_string() {
            continue;
        }
        let u = &v["message"]["usage"];
        let id = v["message"]["id"].as_str().unwrap_or("").to_string();
        if !u.is_object() || (!id.is_empty() && !seen.insert(id)) {
            continue;
        }
        let n = |k: &str| u[k].as_i64().unwrap_or(0);
        tin += n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens");
        tout += n("output_tokens");
    }
    (tin, tout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_requests_count_and_do_not_set_the_context() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-usage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("engine.log");
        let lines = [
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","usage":{"input_tokens":5,"cache_read_input_tokens":80000,"output_tokens":10}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"toolu_1","message":{"id":"s1","usage":{"input_tokens":5,"cache_read_input_tokens":300000,"output_tokens":20}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"toolu_1","message":{"id":"s1","usage":{"input_tokens":5,"cache_read_input_tokens":300000,"output_tokens":20}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m2","usage":{"input_tokens":0,"output_tokens":0}}}"#,
            r#"{"type":"result","subtype":"success","result":"ok","usage":{"input_tokens":10,"cache_read_input_tokens":90000,"output_tokens":40}}"#,
        ];
        std::fs::write(&log, lines.join("\n")).unwrap();
        let (tin, tout, keep) = usage(&log);
        let ctx = last_context(&log);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(tin, Some(90_010 + 300_005));
        assert_eq!(tout, Some(60));
        assert_eq!(keep["subagent_tokens"]["in"], 300_005);
        assert_eq!(ctx, Some(80_005));
    }

    #[test]
    fn a_running_tool_call_gets_the_longer_quiet_time() {
        // FRM-105-11 (2026-12-04) was stopped as "no progress" while its
        // pre-gate check ran: the engine writes nothing until it ends.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-quiet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("engine.log");
        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"pregate"}}]}}"#;
        std::fs::write(&log, format!("{call}\n")).unwrap();
        let (stall, tool) = (Duration::from_secs(20), Duration::from_secs(90));
        let mut m = Meter {
            dir: dir.clone(),
            ..Meter::default()
        };
        m.feed(&log);
        assert_eq!(quiet(&m, stall, tool), tool);
        let answer = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#;
        std::fs::write(&log, format!("{call}\n{answer}\n")).unwrap();
        m.feed(&log);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(quiet(&m, stall, tool), stall);
    }

    #[test]
    fn the_rework_ceiling_counts_every_request_once() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-meter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("engine.log");
        // A main request, then a subagent's request logged twice (one
        // line per content block): 100k + 300k read, not 700k.
        let lines = [
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","usage":{"input_tokens":0,"cache_read_input_tokens":100000,"output_tokens":10}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"t","message":{"id":"s1","usage":{"input_tokens":0,"cache_read_input_tokens":300000,"output_tokens":20}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"t","message":{"id":"s1","usage":{"input_tokens":0,"cache_read_input_tokens":300000,"output_tokens":20}}}"#,
        ];
        std::fs::write(&log, format!("{}\n", lines.join("\n"))).unwrap();
        let mut m = Meter::default();
        m.feed(&log);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(m.total_in, 400_000);
    }
}
