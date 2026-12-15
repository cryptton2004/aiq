//! Token use from a Codex log (`codex exec --json`), in the same shape
//! [`crate::worker::usage_of`] gives a Claude log, so tokens, money and
//! the Measures count a Codex job like any other (reviews moved to Codex
//! to spare the Claude plan were counted as nothing, 2026-12-16).
//!
//! The log is JSON lines: `thread.started` names the session, each turn
//! ends in `turn.completed` with that whole turn's usage, or in
//! `turn.failed` / `error`. Codex's `input_tokens` includes the tokens
//! read from and written to its prompt cache, and its `output_tokens`
//! includes reasoning: fresh input is what is left once both cache counts
//! are taken out. A failure that ran out of context is marked
//! `prompt_too_long`, as Claude's is, so its issue is parked, not charged.

use serde_json::{Value, json};

/// The usage of a Codex log; `None` when `text` is not one (no line of
/// Codex's own types), so a Claude log is read as before.
pub fn usage(text: &str) -> Option<(Option<i64>, Option<i64>, Value)> {
    let mut codex = false;
    let mut sum = [0i64; 4];
    let mut turns = 0i64;
    let mut session = Value::Null;
    let mut last_text: Option<String> = None;
    let mut failure: Option<String> = None;
    let mut open = false;
    // A line cut short (the engine killed mid-write) does not parse.
    for v in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
    {
        let n = |k: &str| v["usage"][k].as_i64().unwrap_or(0).max(0);
        match v["type"].as_str().unwrap_or("") {
            "thread.started" => {
                codex = true;
                session = v["thread_id"].clone();
            }
            "turn.started" => {
                codex = true;
                open = true;
            }
            "turn.completed" => {
                codex = true;
                open = false;
                turns += 1;
                let (read, written) = (n("cached_input_tokens"), n("cache_write_input_tokens"));
                sum[0] += (n("input_tokens") - read - written).max(0);
                sum[1] += written;
                sum[2] += read;
                sum[3] += n("output_tokens");
                failure = None;
            }
            "turn.failed" => {
                codex = true;
                open = false;
                failure = Some(text_of(&v["error"]["message"]));
            }
            "error" if v["message"].is_string() => failure = Some(text_of(&v["message"])),
            "item.completed" if v["item"]["type"] == "agent_message" => {
                last_text = Some(text_of(&v["item"]["text"]));
            }
            _ => {}
        }
    }
    if !codex {
        return None;
    }
    let too_long = failure
        .as_deref()
        .is_some_and(|f| f.contains("context window") || f.contains("context_length_exceeded"));
    let terminal = if too_long {
        json!("prompt_too_long")
    } else {
        Value::Null
    };
    if turns == 0 {
        // Stopped or failed before any turn ended: Codex reports usage
        // only at a turn's end, so nothing is known.
        let keep = json!({"session_id": session, "stretches": 0, "complete": false,
            "engine": "codex", "is_error": failure.is_some(), "result": failure,
            "terminal_reason": terminal});
        return Some((None, None, keep));
    }
    let usage = json!({
        "input_tokens": sum[0],
        "cache_creation_input_tokens": sum[1],
        "cache_read_input_tokens": sum[2],
        "output_tokens": sum[3],
    });
    let keep = json!({
        "engine": "codex",
        "session_id": session,
        "subtype": if failure.is_some() { "error" } else { "success" },
        "usage": usage,
        "stretches": turns,
        "complete": !open,
        "subagent_tokens": crate::costs::Sub::default().json(),
        "result": failure.clone().or(last_text),
        "is_error": failure.is_some(),
        "terminal_reason": terminal,
    });
    Some((Some(sum[0] + sum[1] + sum[2]), Some(sum[3]), keep))
}

fn text_of(v: &Value) -> String {
    v.as_str().unwrap_or("").chars().take(2000).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(input: i64, cached: i64, out: i64) -> String {
        format!(
            r#"{{"type":"turn.completed","usage":{{"input_tokens":{input},"cached_input_tokens":{cached},"cache_write_input_tokens":0,"output_tokens":{out},"reasoning_output_tokens":3}}}}"#
        )
    }

    #[test]
    fn turns_are_summed_and_cached_tokens_are_cache_reads() {
        let lines = [
            r#"{"type":"thread.started","thread_id":"t-1"}"#.to_string(),
            r#"{"type":"turn.started"}"#.to_string(),
            r#"{"type":"item.completed","item":{"id":"i0","type":"agent_message","text":"first"}}"#
                .to_string(),
            turn(1000, 800, 50),
            r#"{"type":"turn.started"}"#.to_string(),
            r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"I passed it."}}"#
                .to_string(),
            turn(500, 400, 20),
        ];
        let (tin, tout, keep) = usage(&lines.join("\n")).unwrap();
        assert_eq!(tin, Some(1500));
        assert_eq!(tout, Some(70));
        assert_eq!(keep["usage"]["input_tokens"], 300);
        assert_eq!(keep["usage"]["cache_read_input_tokens"], 1200);
        assert_eq!(keep["session_id"], "t-1");
        assert_eq!(keep["stretches"], 2);
        assert_eq!(keep["complete"], true);
        assert_eq!(keep["is_error"], false);
        assert_eq!(keep["result"], "I passed it.");
    }

    #[test]
    fn a_run_stopped_mid_turn_keeps_the_ended_turns_and_is_incomplete() {
        let lines = [
            r#"{"type":"thread.started","thread_id":"t-2"}"#.to_string(),
            r#"{"type":"turn.started"}"#.to_string(),
            turn(100, 0, 10),
            r#"{"type":"turn.started"}"#.to_string(),
            r#"{"type":"item.started","item":{"id":"i2","type":"command_execu"#.to_string(),
        ];
        let (tin, _, keep) = usage(&lines.join("\n")).unwrap();
        assert_eq!(tin, Some(100));
        assert_eq!(keep["complete"], false);
        // Killed before any turn ended: unknown, not zero.
        let (tin, tout, keep) =
            usage("{\"type\":\"thread.started\",\"thread_id\":\"t\"}\n{\"type\":\"turn.started\"}")
                .unwrap();
        assert_eq!((tin, tout), (None, None));
        assert_eq!(keep["complete"], false);
    }

    #[test]
    fn a_failed_turn_is_an_error_with_its_message() {
        let lines = [
            r#"{"type":"thread.started","thread_id":"t-3"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"turn.failed","error":{"message":"stream disconnected before completion"}}"#,
        ];
        let (tin, _, keep) = usage(&lines.join("\n")).unwrap();
        assert_eq!(tin, None);
        assert_eq!(keep["is_error"], true);
        assert_eq!(keep["result"], "stream disconnected before completion");
        assert!(keep["terminal_reason"].is_null());
        // Out of context: parked as a brief that did not fit.
        let full = r#"{"type":"turn.failed","error":{"message":"Codex ran out of room in the model's context window. Start a new thread or clear earlier history before retrying."}}"#;
        let (_, _, keep) = usage(&format!("{}\n{full}", lines[0])).unwrap();
        assert_eq!(keep["terminal_reason"], "prompt_too_long");
    }

    #[test]
    fn cache_reads_and_writes_both_come_out_of_input() {
        // Codex's own fixture: 100 input of which 40 read and 60 written.
        let line = r#"{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":60,"output_tokens":10,"reasoning_output_tokens":5}}"#;
        let (tin, tout, keep) = usage(line).unwrap();
        let u = &keep["usage"];
        assert_eq!(u["input_tokens"], 0);
        assert_eq!(u["cache_read_input_tokens"], 40);
        assert_eq!(u["cache_creation_input_tokens"], 60);
        assert_eq!((tin, tout), (Some(100), Some(10)));
        // Priced at four different rates, each count at its own.
        let p = [
            json!({"model": "gpt", "input": 1.0, "output": 2.0, "cache_read": 0.5, "cache_write": 3.0}),
        ];
        let money = crate::telemetry::job_cost(&p, "gpt-test", u).unwrap();
        assert!((money - (10.0 * 2.0 + 40.0 * 0.5 + 60.0 * 3.0) / 1e6).abs() < 1e-12);
    }

    #[test]
    fn a_claude_log_is_not_read_as_codex() {
        let claude = r#"{"type":"result","subtype":"success","usage":{"input_tokens":1}}"#;
        assert!(usage(claude).is_none());
        assert!(usage("plain text output").is_none());
    }
}
