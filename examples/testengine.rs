//! A scripted model engine for aiq's worker scenarios (built by `cargo
//! test`, never shipped). Usage: `testengine <control-file> [args...]`.
//!
//! It reads the brief on stdin, appends one line to `<control-file>.calls`
//! (`issue= attempt= session= args=`), saves the brief as
//! `<control-file>.brief.<issue>.<attempt>`, and prints stream-json lines as a real
//! engine does (a `--resume` run's first request replays 90,000 tokens of
//! history; resuming a session no `--session-id` run started fails at once
//! with "No conversation found", 0 turns, exit 1). Then it follows the control file, line by line; a line
//! `on <n> <step>` runs only on attempt n, `for <ISSUE> <step>` only for that issue, and a step after `build` or
//! `verify` only in that kind of job (`AIQ_KIND`). Steps: `write <path> <text>`,
//! `commit`, `check <evidence>` (checks every criterion, through ait), `checkone <n> <evidence>` (checks criterion n),
//! `question` (a question note and a release), `release` (a release alone), `sleep <seconds>`, `waitfile <path>`
//! (wait, at most 120 s, until that file exists; a scenario writes it),
//! `beat <file> <until>` (grows `file` until the file `until` exists), `leave <file> <until>` (the same in a process this engine leaves behind),
//! `exit <code>`, `background <what>` (the list of work running in the background: one such command, or none without `<what>`), `subagent <what>` (a subagent the engine's exit kills), `limit <resets-at seconds>` (the plan usage limit: a rejected
//! rate-limit report, the engine's words for it and exit 1), `usage <tokens>` (a request of that many input tokens), `stretch <tokens>` (such a request and the result of a stretch: a session that pauses and wakes), `tool <name> <command>` (a tool call; a `git` command also runs, its output the call's result),
//! `note <text>` (an ait note), `say <text>` (the run's final result text), `repoint <n> <evidence>` (a line added to `AIQ_EVIDENCE`), `uphold <n>` (a refutation's verdict), `plan <line>` (appended to `AIQ_PLAN`, or `AIQ_RETRO`), `verdict pass`, `verdict fail <lens> <where>
//! <text>`, `verdict new <lens> <where> <text>` (a fail that clears every earlier finding the
//! brief lists and raises a new one) or `verdict followup <where> <text>` (a pass with a point
//! for later) or `verdict lines <line> ;; <line>` (those lines as they are), written to `AIQ_VERDICT`. With `exec` as the first argument it prints
//! Codex's `codex exec --json` lines instead of stream-json, and with `CODEX_HOME` set
//! writes Codex's session file naming the model (`--model`'s, else `gpt-session`).
//! `testengine plugin list --json` prints `plugin-list.json` of `CLAUDE_CONFIG_DIR`, or exits 1 without one.
//! While `<control-file>.signedout` exists, every run ends at once as Claude Code's do when
//! the account's sign-in has ended (its own message, no model turn, exit 1).

#![forbid(unsafe_code)]

mod priority;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Command;

fn ait(args: &[&str]) -> String {
    let exe = std::env::var("AIT_EXE").unwrap_or_else(|_| "ait".into());
    Command::new(exe)
        .args(args)
        .arg("--json")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

/// Grows `p` every 50 ms until the file `until` exists (at most 60 s), so
/// a scenario can see whether this process still runs.
fn beat(p: &str, until: &str) {
    let start = std::time::Instant::now();
    while !std::path::Path::new(until).exists()
        && start.elapsed() < std::time::Duration::from_secs(60)
    {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
        {
            let _ = f.write_all(b".");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `plugin list --json`: what a scenario put in the Claude folder, or a
    // Claude Code too old to say.
    if args.first().is_some_and(|a| a == "plugin") {
        let dir = PathBuf::from(std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_default());
        match std::fs::read_to_string(dir.join("plugin-list.json")) {
            Ok(list) => println!("{list}"),
            Err(_) => std::process::exit(1),
        }
        return;
    }
    if let [flag, p, until] = args.as_slice()
        && flag == "--beat"
    {
        return beat(p, until);
    }
    let ctl = PathBuf::from(args.first().cloned().unwrap_or_default());
    let issue = std::env::var("AIQ_ISSUE").unwrap_or_default();
    let attempt = std::env::var("AIQ_ATTEMPT").unwrap_or_default();
    let session = std::env::var("AIT_SESSION").unwrap_or_default();
    let generation = std::env::var("AIQ_GEN").unwrap_or_default();
    let kind = std::env::var("AIQ_KIND").unwrap_or_default();
    let mut brief = String::new();
    let _ = std::io::stdin().read_to_string(&mut brief);
    let path = |ext: &str| {
        let mut p = ctl.clone().into_os_string();
        p.push(ext);
        PathBuf::from(p)
    };
    let _ = std::fs::write(path(&format!(".brief.{issue}.{attempt}")), &brief);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path(".calls"))
    {
        let _ = writeln!(
            f,
            "issue={issue} attempt={attempt} session={session} args={}",
            args[1..].join(" ")
        );
    }
    // How it was started: its priority and the core variables.
    let _ = std::fs::write(path(&format!(".cpu.{kind}")), priority::line());
    let _ = std::fs::write(path(&format!(".secrets.{kind}")), priority::secrets());
    // The effort Claude Code would run at (`-` when none was set).
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path(".effort"))
    {
        let effort = std::env::var("CLAUDE_CODE_EFFORT_LEVEL").unwrap_or_else(|_| "-".into());
        let _ = writeln!(f, "kind={kind} effort={effort}");
    }
    // As the real engine: a session exists once `--session-id` started it
    // (in `<control-file>.sessions`); resuming any other one fails at once,
    // before a turn ("No conversation found", 2026-12-04).
    let after = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let known = std::fs::read_to_string(path(".sessions")).unwrap_or_default();
    if let Some(s) = after("--session-id")
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path(".sessions"))
    {
        let _ = writeln!(f, "{s}");
    }
    if let Some(s) = after("--resume")
        && !known.lines().any(|l| l == s)
    {
        println!("No conversation found with session ID: {s}");
        println!(
            "{{\"type\":\"result\",\"subtype\":\"error_during_execution\",\"duration_ms\":0,\"is_error\":true,\"num_turns\":0,\"session_id\":\"{s}\",\"errors\":[\"No conversation found with session ID: {s}\"]}}"
        );
        std::process::exit(1);
    }
    // `exec` as the first argument: Codex's `codex exec --json` lines
    // instead (a thread, one turn, its usage at the turn's end).
    let codex = args.get(1).is_some_and(|a| a == "exec");
    if codex {
        println!("{{\"type\":\"thread.started\",\"thread_id\":\"t-{attempt}\"}}");
        println!("{{\"type\":\"turn.started\"}}");
        // Like Codex, the session file under CODEX_HOME names the model:
        // `--model`'s, else the one Codex's own config picks.
        if let Ok(home) = std::env::var("CODEX_HOME") {
            let model = args
                .iter()
                .position(|a| a == "--model")
                .and_then(|i| args.get(i + 1))
                .map_or("gpt-session", |m| m.as_str());
            let day = std::path::Path::new(&home).join("sessions/2026/01/02");
            let _ = std::fs::create_dir_all(&day);
            let _ = std::fs::write(
                day.join(format!("rollout-2026-01-02T00-00-00-t-{attempt}.jsonl")),
                format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"t-{attempt}\"}}}}\n\
                     {{\"type\":\"turn_context\",\"payload\":{{\"model\":\"{model}\"}}}}\n"
                ),
            );
        }
    } else {
        println!("{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-{attempt}\"}}");
    }
    if !codex && path(".signedout").exists() {
        let said = "Failed to authenticate: this login reached its time limit and cannot be renewed. Run `claude auth login` to sign in again";
        println!(
            "{}",
            serde_json::json!({"type": "assistant", "error": "authentication_failed", "is_api_error_message": true,
                "message": {"model": "<synthetic>", "content": [{"type": "text", "text": said}],
                    "usage": {"input_tokens": 0, "output_tokens": 0}}})
        );
        println!(
            "{}",
            serde_json::json!({"type": "result", "subtype": "success", "is_error": true, "num_turns": 1,
                "result": said, "session_id": format!("s-{attempt}"),
                "usage": {"input_tokens": 0, "output_tokens": 0}})
        );
        std::process::exit(1);
    }
    // The first request: what the engine loaded before the brief (175). A
    // resumed session replays its earlier conversation too (90,000 more,
    // read from the cache).
    let replay = if args.iter().any(|a| a == "--resume") {
        90_000
    } else {
        0
    };
    // The brief costs a token per two bytes (as dense as briefs get), so
    // the start-up before it stays 175 whatever its length.
    let replay = replay + brief.len() / 2;
    if !codex {
        println!(
            "{{\"type\":\"assistant\",\"message\":{{\"usage\":{{\"input_tokens\":5,\"cache_creation_input_tokens\":20,\"cache_read_input_tokens\":{},\"output_tokens\":1}}}}}}",
            150 + replay
        );
    }
    let script = std::fs::read_to_string(&ctl).unwrap_or_default();
    let mut code = 0;
    let mut said = "done".to_string();
    let mut calls = 0;
    for l in script.lines() {
        let mut w: Vec<&str> = l.split_whitespace().collect();
        if w.first() == Some(&"on") {
            if w.get(1) != Some(&attempt.as_str()) {
                continue;
            }
            w.drain(..2);
        }
        if w.first() == Some(&"for") {
            if w.get(1) != Some(&issue.as_str()) {
                continue;
            }
            w.drain(..2);
        }
        if let Some(k) = w.first().copied().filter(|k| {
            [
                "build", "verify", "evidence", "refute", "frame", "refine", "retro", "triage",
            ]
            .contains(k)
        }) {
            if k != kind {
                continue;
            }
            w.remove(0);
        }
        match w.as_slice() {
            ["write", p, text @ ..] => {
                let _ = std::fs::write(p, format!("{}\n", text.join(" ")));
            }
            ["remove", p] => {
                let _ = std::fs::remove_file(p);
            }
            ["commit"] => {
                let _ = Command::new("git").args(["add", "-A"]).status();
                let _ = Command::new("git")
                    .args(["commit", "-q", "-m", &format!("build {issue}")])
                    .status();
            }
            ["checkone", n, ev] => {
                ait(&[
                    "criteria",
                    &issue,
                    "--check",
                    n,
                    "--evidence",
                    ev,
                    "--gen",
                    &generation,
                ]);
            }
            ["check", ev @ ..] if !ev.is_empty() => {
                let ev: &str = &ev.join(" ");
                let show = ait(&["show", &issue]);
                let n = show.matches("\"done_by\"").count().max(1);
                for i in 1..=n {
                    ait(&[
                        "criteria",
                        &issue,
                        "--check",
                        &i.to_string(),
                        "--evidence",
                        ev,
                        "--gen",
                        &generation,
                    ]);
                }
            }
            ["question"] => {
                ait(&["note", &issue, "question: which colour?"]);
                ait(&["release", &issue, "--gen", &generation]);
            }
            ["release"] => {
                ait(&["release", &issue, "--gen", &generation]);
            }
            ["sleep", s] => {
                let s: u64 = s.parse().unwrap_or(1);
                std::thread::sleep(std::time::Duration::from_secs(s));
            }
            ["waitfile", p] => {
                let start = std::time::Instant::now();
                while !std::path::Path::new(p).exists()
                    && start.elapsed() < std::time::Duration::from_secs(120)
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            ["beat", p, until] => beat(p, until),
            ["leave", p, until] => {
                // Left running when this engine ends, holding its output.
                #[allow(clippy::zombie_processes)]
                let _ = Command::new(std::env::current_exe().unwrap_or_default())
                    .args(["--beat", p, until])
                    .spawn();
            }
            ["exit", c] => code = c.parse().unwrap_or(1),
            ["background", what @ ..] => {
                let tasks = if what.is_empty() {
                    String::new()
                } else {
                    format!(
                        "{{\"task_id\":\"b1\",\"task_type\":\"local_bash\",\"description\":\"{}\"}}",
                        what.join(" ")
                    )
                };
                println!(
                    "{{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[{tasks}]}}"
                );
            }
            ["subagent", what @ ..] => {
                let what = what.join(" ");
                println!(
                    "{{\"type\":\"system\",\"subtype\":\"task_started\",\"task_id\":\"a1\",\"run_id\":\"r1\",\"task_type\":\"local_agent\",\"description\":\"{what}\"}}"
                );
                println!(
                    "{{\"type\":\"system\",\"subtype\":\"task_updated\",\"task_id\":\"a1\",\"run_id\":\"r1\",\"patch\":{{\"status\":\"killed\"}}}}"
                );
                said =
                    "The subagent is still working; I'll check when it reports back.".to_string();
            }
            ["limit", at] => {
                println!(
                    "{{\"type\":\"rate_limit_event\",\"rate_limit_info\":{{\"status\":\"rejected\",\"rateLimitType\":\"five_hour\",\"resetsAt\":{at}}}}}"
                );
                said = "You've hit your 5-hour limit".to_string();
                code = 1;
            }
            ["note", text @ ..] => {
                ait(&["note", &issue, &text.join(" ")]);
            }
            ["say", text @ ..] => said = text.join(" "),
            ["plan", text @ ..] => {
                let to = std::env::var("AIQ_PLAN")
                    .or_else(|_| std::env::var("AIQ_RETRO"))
                    .unwrap_or_default();
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(to)
                {
                    let _ = writeln!(f, "{}", text.join(" "));
                }
            }
            ["uphold", n] => {
                let to = std::env::var("AIQ_VERDICT").unwrap_or_default();
                let _ = std::fs::write(to, format!("upheld: {n}\n"));
            }
            ["repoint", n, ev @ ..] => {
                let ev = ev.join(" ");
                let to = std::env::var("AIQ_EVIDENCE").unwrap_or_default();
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(to)
                {
                    let _ = writeln!(f, "{n}: {ev}");
                }
            }
            ["verdict", "pass"] => {
                let to = std::env::var("AIQ_VERDICT").unwrap_or_default();
                let _ = std::fs::write(to, "verdict: pass\nsummary: looks right\nscope: none\n");
            }
            ["verdict", "odd"] => {
                // A verdict line that is neither pass nor fail.
                let to = std::env::var("AIQ_VERDICT").unwrap_or_default();
                let _ = std::fs::write(to, "verdict: maybe\nsummary: unsure\nscope: none\n");
            }
            ["verdict", "lines", text @ ..] => {
                let to = std::env::var("AIQ_VERDICT").unwrap_or_default();
                let _ = std::fs::write(to, text.join(" ").replace(" ;; ", "\n") + "\n");
            }
            ["verdict", "followup", at, text @ ..] => {
                let to = std::env::var("AIQ_VERDICT").unwrap_or_default();
                let _ = std::fs::write(
                    to,
                    format!(
                        "verdict: pass\nsummary: looks right\nfollowup: {at} | {}\nscope: none\n",
                        text.join(" ")
                    ),
                );
            }
            ["verdict", "new", lens, at, text @ ..] => {
                // A fail that clears every earlier finding the brief lists
                // (`- R<n>.<m>: ...`) and raises a new one.
                let earlier: String = brief
                    .lines()
                    .filter_map(|l| l.strip_prefix("- R"))
                    .filter_map(|l| l.split_once(':'))
                    .filter(|(id, _)| id.starts_with(|c: char| c.is_ascii_digit()))
                    .map(|(id, _)| format!("earlier: R{id} | fixed\n"))
                    .collect();
                let to = std::env::var("AIQ_VERDICT").unwrap_or_default();
                let _ = std::fs::write(
                    to,
                    format!(
                        "verdict: fail\nsummary: changes needed\n{earlier}finding: {lens} | {at} | {}\nscope: none\n",
                        text.join(" ")
                    ),
                );
            }
            ["verdict", "fail", lens, at, text @ ..] => {
                let to = std::env::var("AIQ_VERDICT").unwrap_or_default();
                let _ = std::fs::write(
                    to,
                    format!(
                        "verdict: fail\nsummary: changes needed\nfinding: {lens} | {at} | {}\nscope: none\n",
                        text.join(" ")
                    ),
                );
            }
            ["tool", name, input @ ..] => {
                calls += 1;
                let id = format!("t{}-{calls}", std::process::id());
                let command = input.join(" ");
                println!(
                    "{}",
                    serde_json::json!({"type": "assistant", "message": {"content": [{"type": "tool_use",
                        "id": id, "name": name, "input": {"command": command}}]}})
                );
                // A git command runs, and its output is the tool's result.
                if let ["git", args @ ..] = input {
                    let out = Command::new("git")
                        .args(args)
                        .output()
                        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                        .unwrap_or_default();
                    println!(
                        "{}",
                        serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result",
                            "tool_use_id": id, "content": out, "is_error": false}]}})
                    );
                }
            }
            // One stretch of a session that pauses and wakes: a request
            // and the result the engine writes for that stretch alone.
            ["stretch", n] => {
                println!(
                    "{{\"type\":\"assistant\",\"message\":{{\"usage\":{{\"input_tokens\":{n},\"output_tokens\":0}}}}}}"
                );
                println!(
                    "{{\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"s-{attempt}\",\"usage\":{{\"input_tokens\":{n},\"output_tokens\":0}}}}"
                );
            }
            ["usage", n] => println!(
                "{{\"type\":\"assistant\",\"message\":{{\"usage\":{{\"input_tokens\":{n},\"output_tokens\":0}}}}}}"
            ),
            _ => {}
        }
        println!("{{\"type\":\"assistant\",\"step\":\"{}\"}}", l.trim());
    }
    if codex {
        // Codex counts cached tokens inside input_tokens.
        println!(
            "{{\"type\":\"item.completed\",\"item\":{{\"id\":\"item_0\",\"type\":\"agent_message\",\"text\":\"{said}\"}}}}"
        );
        println!(
            "{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":4000,\"cached_input_tokens\":3000,\"cache_write_input_tokens\":0,\"output_tokens\":40,\"reasoning_output_tokens\":10}}}}"
        );
        std::process::exit(code);
    }
    println!(
        "{{\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"s-{attempt}\",\"result\":\"{said}\",\"usage\":{{\"input_tokens\":10,\"cache_creation_input_tokens\":200,\"cache_read_input_tokens\":3000,\"output_tokens\":40}}}}"
    );
    std::process::exit(code);
}
