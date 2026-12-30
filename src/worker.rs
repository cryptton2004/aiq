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
use crate::meter::{Meter, quiet};
use crate::output::Output;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::fs::File;
use std::path::PathBuf;
use std::process::{Child, Stdio};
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

/// Only the process aiq started for a job may run it.
pub fn not_its_worker(job: i64) -> AiqError {
    AiqError::new(
        "REFUSED",
        format!("job {job} is run by the worker aiq starts for it, not by hand"),
    )
}

pub fn cmd_worker(job: i64) -> Result<Output> {
    let c = db::open()?;
    let (state, data, project, kind, token): (String, String, String, String, String) = c
        .query_row(
            "SELECT state, data, project, kind, token FROM jobs WHERE id = ?1",
            params![job],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .db()?;
    let mine = crate::owner_only::token().unwrap_or_default();
    if state == "exited" {
        return crate::recheck::prequeue::worker(&project, job, &data, &mine);
    }
    if mine != token {
        return Err(not_its_worker(job));
    }
    if state != "starting" {
        return Err(AiqError::new(
            "REFUSED",
            format!("job {job} is {state}, not starting"),
        ));
    }
    // One worker per job: of two started at once, one gets the row.
    let got = c
        .execute(
            "UPDATE jobs SET state = 'running', pid = ?1 WHERE id = ?2 AND state = 'starting'",
            params![std::process::id(), job],
        )
        .db()?;
    if got == 0 {
        return Err(AiqError::new(
            "REFUSED",
            format!("job {job} has a worker already"),
        ));
    }
    // Its checkout and the brief that reads it are made here, not in the tick.
    let d = crate::prepare::for_worker(job, &data)?;
    // A brief that cannot fit the engine's context is never sent: the
    // engine would refuse it at once. The job ends as a stopped one, with
    // the cause, and nothing spent.
    let unfit = crate::context::unfit(&d);
    // Under an account hold only its test runs, whoever started this job.
    let kept = match unfit {
        None => crate::account::admit(job).unwrap_or(None),
        Some(_) => None,
    };
    let held = kept.is_some();
    // A job placed on an agent: this process hands it over and waits.
    let ended = match (unfit.or(kept), d["machine"].as_str()) {
        (Some(why), _) => Ok((None, why, None)),
        (None, Some(m)) => crate::relay::job(job, &d, m),
        (None, None) => run(&d),
    };
    // Start-up is measured on fresh sessions only: a resumed one replays
    // its earlier conversation in its first request.
    let fresh = d["resumed_session"] != true;
    // A newer aiq moved aiq.db on while this job waited on an agent: end
    // without a verdict, so the job counts as lost to aiq, never charged.
    let ended = match ended {
        Err(e) if crate::db::newer_seen() => return Err(e),
        other => other,
    };
    let (code, why, boot) = match &ended {
        Ok((code, why, boot)) => (*code, why.clone(), boot.filter(|_| fresh)),
        Err(e) => (
            None,
            format!("could not run the engine: {}", e.message),
            None,
        ),
    };
    crate::prepare::after(&d);
    let log = PathBuf::from(d["log"].as_str().unwrap_or(""));
    let mut usage = usage(&log);
    if usage.0.is_none() {
        // Stopped before the engine wrote its final result (the ceiling,
        // the time limit, a stall): what the watchdog measured, so the
        // stopped job still counts in cost and at the ceiling.
        let mut m = Meter::default();
        m.feed(&log);
        if m.total_in > 0 {
            usage.0 = Some(m.total_in);
            usage.1 = Some(m.total_out);
        }
    }
    let digest = crate::digest::of_log(&log);
    let why = match cut_short(&digest) {
        Some(cut) if code == Some(0) => cut,
        _ => crate::aiq_errors::said(code, why, &usage.2),
    };
    // A brief the engine could not take: parked, not collected (crate::context).
    let refused = crate::context::refused(code, &why, &usage.2);
    let seen = json!({"engine_result": usage.2, "digest": digest});
    let refused_by = crate::account::judge(held, code, &why, &log, &seen);
    let aiq_error = match refused_by {
        Some(_) => None,
        None => crate::aiq_errors::classify(code, &log, &seen),
    };
    // A rework of a red gate: its failing tests again, before the review.
    let recheck = match code {
        Some(0) => crate::recheck::run(&d),
        _ => Value::Null,
    };
    if !digest["plan_usage"].is_null() {
        let at = json!({"at_ms": now_i64(), "info": digest["plan_usage"], "engine": d["engine"]});
        let _ = db::kv_set(&c, "*", "plan_usage", &at.to_string());
    }
    // A refused build stays its builder's; any other kind is put back.
    let ended = match refused_by {
        _ if refused => "unfit",
        Some(_) if kind != "build" => "refused",
        _ => "exited",
    };
    db::write(&c, |c| {
        let kept = c
            .execute(
                "UPDATE jobs SET state = ?13, code = ?1, ended = ?2, tokens_in = ?3,
                    tokens_out = ?4, data = json_set(data, '$.why', ?5, '$.engine_result', json(?6),
                    '$.boot_tokens', ?8, '$.digest', json(?9), '$.context_tokens', ?10,
                    '$.aiq_error', ?11, '$.recheck_result', json(?12), '$.refused_by', ?14)
             WHERE id = ?7 AND state = 'running'",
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
                    recheck.to_string(),
                    ended,
                    refused_by
                ],
            )
            .db()?;
        if kept == 0 {
            // aiq gave this job up meanwhile: that end stands, and only
            // what the job used is added.
            c.execute(
                "UPDATE jobs SET tokens_in = ?1, tokens_out = ?2,
                 data = json_set(data, '$.engine_result', json(?3)) WHERE id = ?4",
                params![usage.0, usage.1, usage.2.to_string(), job],
            )
            .db()?;
            return Ok(());
        }
        crate::account::record(c, job, refused_by, usage.2["result"].as_str().unwrap_or(""))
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
    let mut c = crate::proc::cpu::worker(&words, &dir, &d["cpu"])?;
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
    // The files as they are before the engine can change them.
    let tokens = crate::meter::limits::Limits::of(d, &dir);
    let prog = words.first().cloned().unwrap_or_default();
    let child = c
        .spawn()
        .map_err(|e| AiqError::config(format!("could not start {prog}: {e}")))?;
    let minute = minute_ms();
    let timeout = Duration::from_millis(d["timeout_min"].as_u64().unwrap_or(150) * minute);
    let stall = Duration::from_millis(d["stall_min"].as_u64().unwrap_or(20) * minute);
    let budget = d["budget"].as_i64().unwrap_or(0);
    // A tool call or background command still running (a long pre-gate or
    // test run) writes no output: `stall_tool_minutes`, not `stall_minutes`.
    let tool_stall = Duration::from_millis(d["tool_stall_min"].as_u64().unwrap_or(90) * minute);
    let limits = Limits {
        timeout,
        stall,
        tool_stall: tool_stall.max(stall),
        budget,
    };
    watch(child, &log, &dir, &limits, tokens)
}

/// When the watchdog stops the engine.
#[derive(Clone, Copy)]
struct Limits {
    timeout: Duration,
    stall: Duration,
    tool_stall: Duration,
    budget: i64,
}

fn watch(
    mut child: Child,
    log: &std::path::Path,
    dir: &std::path::Path,
    l: &Limits,
    mut tokens: crate::meter::limits::Limits,
) -> Result<(Option<i32>, String, Option<i64>)> {
    let Limits {
        timeout,
        stall,
        tool_stall,
        budget,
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
        let (silence, running) = quiet(&meter, stall, tool_stall);
        let why = if stop.exists() {
            Some(format!("{OWNER_STOP}stopped from the dashboard"))
        } else if budget > 0 && meter.used * 100 >= budget * 85 {
            Some(format!(
                "budget: stopped at 85% of its token budget ({} of {budget} tokens)",
                meter.used
            ))
        } else if let Some(why) = tokens.over(&meter) {
            Some(why)
        } else if start.elapsed() > timeout {
            Some(format!(
                "stopped at the time limit ({} min)",
                u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX) / minute_ms()
            ))
        } else if let Some(tool) = &meter.looped {
            Some(format!(
                "stopped: the same {tool} call 3 times with the same answer and no commit (no progress)"
            ))
        } else if moved.elapsed() > silence {
            Some(format!(
                "stopped: no new output for {} min (no progress{running})",
                silence.as_millis() / u128::from(minute_ms())
            ))
        } else {
            None
        };
        if let Some(why) = why {
            crate::proc::kill_tree(&mut child);
            return Ok((None, why, meter.boot));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Tokens in (fresh, cache writes and cache reads) and out, and the engine's
/// own result line, from the last `result` message of a stream-json log.
/// Above this many tokens of context, a rework starts a fresh session
/// instead of resuming the old one.
pub const RESUME_MAX_CONTEXT: i64 = 150_000;

/// The context a job's session had at its last request: as recorded, else
/// read from its log, else (a job that died before its first request,
/// such as a usage-limit death) the job it resumed. Jobs from before
/// aiq recorded it (APP-7-05's job 6, OPS-100-66's job 59) were resumed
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
    let mut u = usage_of(&text);
    // Codex names its model only in its session file, so price what really ran.
    if u.2["engine"] == "codex"
        && let Some(m) = u.2["session_id"]
            .as_str()
            .and_then(crate::codex_session::model)
    {
        u.2["model"] = json!(m);
    }
    crate::lead::stamp(&mut u.2, &text);
    u
}

/// A job's whole token use from its stream-json log. A session that
/// pauses and wakes (a background task ending) writes one `result` per
/// stretch, each with that stretch's own usage, so the stretches are
/// summed; requests after the last `result` (a job stopped by the
/// watchdog) are added from their own usage, each message id once. Until
/// 2026-12-14 only the last `result` counted: a first build that read
/// 4.97M was recorded at 0.44M. The engine's result counts its own
/// requests only, not those of the subagents it started (APP-6-10's job
/// 63: 0.44M recorded, 20.8M read): each subagent request is counted
/// once, by its message id.
pub fn usage_of(text: &str) -> (Option<i64>, Option<i64>, Value) {
    if let Some(codex) = crate::codex_log::usage(text) {
        return codex;
    }
    let keys = [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "output_tokens",
    ];
    let mut sum = [0i64; 4];
    let mut tail = [0i64; 4];
    let mut seen = std::collections::HashSet::new();
    let mut last: Option<Value> = None;
    let mut stretches = 0i64;
    let mut after = false;
    // A line cut short (the engine killed mid-write) does not parse and
    // is skipped.
    for v in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
    {
        if v["type"] == "result" {
            stretches += 1;
            for (k, s) in keys.iter().zip(sum.iter_mut()) {
                *s += v["usage"][*k].as_i64().unwrap_or(0);
            }
            tail = [0; 4];
            after = false;
            last = Some(v);
            continue;
        }
        if v["type"] != "assistant" || v["parent_tool_use_id"].is_string() {
            continue;
        }
        if v["message"]["model"] == "<synthetic>" {
            continue;
        }
        let u = &v["message"]["usage"];
        let id = v["message"]["id"].as_str().unwrap_or("").to_string();
        if !u.is_object() || (!id.is_empty() && !seen.insert(id)) {
            continue;
        }
        for (k, t) in keys.iter().zip(tail.iter_mut()) {
            *t += u[*k].as_i64().unwrap_or(0);
        }
        after = true;
    }
    let sub = crate::costs::subagents(text);
    let Some(r) = last else {
        if !after {
            return (None, None, Value::Null);
        }
        // No result at all: the requests' own usage (a stopped job).
        let main = usage_json(&keys, &tail);
        let keep = json!({"usage": main, "subagent_tokens": sub.json(),
            "stretches": 0, "complete": false});
        return (
            Some(tail[0] + tail[1] + tail[2] + sub.tokens_in()),
            Some(tail[3] + sub.out),
            keep,
        );
    };
    let total: Vec<i64> = sum.iter().zip(tail.iter()).map(|(a, b)| a + b).collect();
    let keep = json!({
        "session_id": r["session_id"],
        "subtype": r["subtype"],
        "usage": usage_json(&keys, &total),
        "last_result_usage": r["usage"],
        "stretches": stretches,
        // Requests after the last result: stopped mid-stretch, so the
        // engine's own cost figure misses them.
        "complete": !after,
        "subagent_tokens": sub.json(),
        "result": r["result"].as_str().map(|s| s.chars().take(2000).collect::<String>()),
        "is_error": r["is_error"],
        "terminal_reason": r["terminal_reason"],
    });
    if !r["usage"].is_object() && !after && stretches == 1 {
        return (None, None, keep);
    }
    (
        Some(total[0] + total[1] + total[2] + sub.tokens_in()),
        Some(total[3] + sub.out),
        keep,
    )
}

fn usage_json(keys: &[&str; 4], n: &[i64]) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in keys.iter().zip(n) {
        m.insert((*k).to_string(), json!(v));
    }
    Value::Object(m)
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
    fn every_stretch_counts_and_a_stopped_tail_too() {
        // A session that woke twice (three stretches), then was stopped
        // after one more request: the record of 2026-12-13 kept only the
        // last result (here 300).
        let a = |id: &str, read: i64| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"{id}","usage":{{"input_tokens":1,"cache_read_input_tokens":{read},"output_tokens":2}}}}}}"#
            )
        };
        let r = |read: i64, cost: f64| {
            format!(
                r#"{{"type":"result","subtype":"success","session_id":"s","total_cost_usd":{cost},"usage":{{"input_tokens":1,"cache_read_input_tokens":{read},"output_tokens":5}}}}"#
            )
        };
        let lines = [
            a("m1", 100),
            a("m1", 100),
            r(100, 1.0),
            a("m2", 200),
            r(200, 2.0),
            a("m3", 300),
            r(300, 3.0),
            a("m4", 400),
            a("m4", 400),
            a("", 50),
            r#"{"type":"assistant","message":{"id":"m5","usage":{"input"#.to_string(),
        ];
        let (tin, tout, keep) = usage_of(&lines.join("\n"));
        // Three results (101 + 201 + 301) and the tail: m4 once, the
        // request with no id, the cut-short line skipped.
        assert_eq!(tin, Some(603 + 401 + 51));
        assert_eq!(tout, Some(15 + 2 + 2));
        assert_eq!(keep["stretches"], 3);
        assert_eq!(keep["complete"], false);
        assert_eq!(keep["usage"]["cache_read_input_tokens"], 1050);
        assert_eq!(keep["last_result_usage"]["cache_read_input_tokens"], 300);
        // A finished multi-stretch job is complete.
        let done = [a("m1", 100), r(100, 1.0), a("m2", 200), r(200, 2.0)];
        let (tin, _, keep) = usage_of(&format!("{}\n", done.join("\n")));
        assert_eq!(tin, Some(302));
        assert_eq!(keep["complete"], true);
        // Stopped before any result: its requests alone.
        let (tin, _, keep) = usage_of(&format!("{}\n", a("m1", 100)));
        assert_eq!(tin, Some(101));
        assert_eq!(keep["stretches"], 0);
        assert_eq!(usage_of("").0, None);
    }
}
