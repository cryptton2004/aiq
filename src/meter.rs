//! What a worker's watchdog reads from the engine's stream-json log as it
//! grows: token use (start-up cost, the budget's count, the rework
//! ceiling's count), tool calls still running, and a loop: the same tool
//! call answered with the same result three times with no commit between.
//! A poll whose answer changes is progress, not a loop (builders that
//! polled a background test run were stopped as loops, 2026-12-04); a
//! poll that never ends is still caught by the stall, budget and time
//! limits.

pub mod limits;

use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

/// Token use as the log grows: the first request's input (start-up cost)
/// and the running total that counts against the budget (fresh input,
/// cache writes and output; cache reads are left out).
#[derive(Default)]
pub struct Meter {
    pub read: usize,
    pub boot: Option<i64>,
    pub used: i64,
    /// Every input token so far (cache reads too, subagents too), each
    /// request counted once: what the token ceiling measures.
    pub total_in: i64,
    /// Output tokens so far, each request counted once.
    pub total_out: i64,
    pub seen: std::collections::HashSet<String>,
    /// The worker's folder, whose HEAD marks progress.
    pub dir: PathBuf,
    pub head: String,
    /// Tool calls answered since HEAD last moved (name, input and the
    /// answer), and their counts.
    pub calls: std::collections::HashMap<String, u32>,
    /// Tool calls started, by id: their name and input, until answered.
    pub asked: std::collections::HashMap<String, (String, String)>,
    /// A tool call answered the same way 3 times with no commit in between
    /// (§11).
    pub looped: Option<String>,
    /// Tool calls started and not yet answered (their `tool_use` ids).
    pub open: std::collections::HashSet<String>,
    /// Whether commands or subagents the session left in the background
    /// still run, by the engine's last list of them. Their tool calls are
    /// answered at once, so `open` does not hold them.
    pub background: bool,
}

impl Meter {
    pub fn feed(&mut self, log: &std::path::Path) {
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
            // Codex (`codex exec --json`): a command runs from its
            // `item.started` to its `item.completed`.
            if let Some(id) = v["item"]["id"].as_str()
                && matches!(
                    v["item"]["type"].as_str(),
                    Some("command_execution" | "mcp_tool_call")
                )
            {
                match v["type"].as_str() {
                    Some("item.started") => {
                        self.open.insert(id.to_string());
                    }
                    Some("item.completed") => {
                        self.open.remove(id);
                    }
                    _ => {}
                }
                continue;
            }
            // The engine lists all of them again at every start and end, so
            // each list replaces the one before. An unreadable list changes
            // nothing: the time limits still end the wait.
            if v["type"] == "system"
                && v["subtype"] == "background_tasks_changed"
                && let Some(tasks) = v["tasks"].as_array()
            {
                self.background = !tasks.is_empty();
            }
            if v["type"] == "user" {
                for t in v["message"]["content"].as_array().into_iter().flatten() {
                    if let Some(id) = t["tool_use_id"].as_str() {
                        self.open.remove(id);
                        self.answered(id, &t["content"]);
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
                self.total_out += n("output_tokens");
            }
        }
        self.read += end + 1;
    }

    /// Notes the message's tool calls as asked.
    fn tools(&mut self, v: &Value) {
        for t in v["message"]["content"].as_array().into_iter().flatten() {
            if t["type"] != "tool_use" {
                continue;
            }
            if let Some(id) = t["id"].as_str() {
                self.open.insert(id.to_string());
                let name = t["name"].as_str().unwrap_or("").to_string();
                self.asked
                    .insert(id.to_string(), (name, t["input"].to_string()));
            }
        }
    }

    /// Counts an answered call with its answer; the counts reset when the
    /// folder's HEAD moved.
    fn answered(&mut self, id: &str, content: &Value) {
        let Some((name, input)) = self.asked.remove(id) else {
            return;
        };
        let head = crate::git::run(&self.dir, &["rev-parse", "HEAD"])
            .map(|r| r.out().trim().to_string())
            .unwrap_or_default();
        if head != self.head {
            self.head = head;
            self.calls.clear();
        }
        let answer = match content {
            Value::String(s) => s.trim().to_string(),
            other => other.to_string(),
        };
        let n = self
            .calls
            .entry(format!("{name} {input}\n{answer}"))
            .or_insert(0);
        *n += 1;
        if *n >= 3 && self.looped.is_none() {
            self.looped = Some(name);
        }
    }
}

/// How long the log may stay quiet, and what still runs, as the stop reason
/// says it: longer while a tool call or background work runs.
pub fn quiet(meter: &Meter, stall: Duration, tool_stall: Duration) -> (Duration, &'static str) {
    if !meter.open.is_empty() {
        (tool_stall, ", with a tool call still running")
    } else if meter.background {
        (tool_stall, ", with background work still running")
    } else {
        (stall, "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_tool_call_gets_the_longer_quiet_time() {
        // WEB-105-11 (2026-12-04) was stopped as "no progress" while its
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
        assert_eq!(quiet(&m, stall, tool).0, tool);
        let answer = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#;
        std::fs::write(&log, format!("{call}\n{answer}\n")).unwrap();
        m.feed(&log);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(quiet(&m, stall, tool).0, stall);
    }

    #[test]
    fn a_running_codex_command_gets_the_longer_quiet_time() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-quiet-codex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("engine.log");
        let start = r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"pregate","status":"in_progress"}}"#;
        std::fs::write(&log, format!("{start}\n")).unwrap();
        let (stall, tool) = (Duration::from_secs(20), Duration::from_secs(90));
        let mut m = Meter::default();
        m.feed(&log);
        assert_eq!(quiet(&m, stall, tool).0, tool);
        let done = r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","exit_code":0,"status":"completed"}}"#;
        std::fs::write(&log, format!("{start}\n{done}\n")).unwrap();
        m.feed(&log);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(quiet(&m, stall, tool).0, stall);
    }

    #[test]
    fn background_work_gets_the_longer_quiet_time_until_the_last_one_ends() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-quiet-background-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("engine.log");
        let list = |tasks: &str| {
            format!(r#"{{"type":"system","subtype":"background_tasks_changed","tasks":{tasks}}}"#)
                + "\n"
        };
        let (stall, tool) = (Duration::from_secs(20), Duration::from_secs(90));
        let mut m = Meter::default();
        let mut text = String::new();
        let mut after = |more: &str| {
            text.push_str(more);
            std::fs::write(&log, &text).unwrap();
            m.feed(&log);
            quiet(&m, stall, tool).0
        };
        assert_eq!(after(&list(r#"[{"task_id":"a"},{"task_id":"b"}]"#)), tool);
        assert_eq!(after(&list(r#"[{"task_id":"b"}]"#)), tool);
        assert_eq!(after(&list(r#""unreadable""#)), tool);
        // The last list arrives in two writes.
        let none = list("[]");
        let (first, rest) = none.split_at(40);
        assert_eq!(after(first), tool);
        assert_eq!(after(rest), stall);
        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn a_poll_is_a_loop_only_when_its_answer_does_not_change() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-loop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("engine.log");
        let call = |id: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Monitor","input":{{"task":"tests"}}}}]}}}}"#
            )
        };
        let answer = |id: &str, text: &str| {
            format!(
                r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","content":"{text}"}}]}}}}"#
            )
        };
        let mut lines = Vec::new();
        for (i, text) in ["10 passed", "20 passed", "30 passed"].iter().enumerate() {
            let id = format!("p{i}");
            lines.push(call(&id));
            lines.push(answer(&id, text));
        }
        std::fs::write(&log, format!("{}\n", lines.join("\n"))).unwrap();
        let mut m = Meter {
            dir: dir.clone(),
            ..Meter::default()
        };
        m.feed(&log);
        assert!(m.looped.is_none(), "a poll with new output is progress");
        for i in 3..6 {
            let id = format!("p{i}");
            lines.push(call(&id));
            lines.push(answer(&id, "still running"));
        }
        std::fs::write(&log, format!("{}\n", lines.join("\n"))).unwrap();
        m.feed(&log);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(m.looped.as_deref(), Some("Monitor"));
    }
}
