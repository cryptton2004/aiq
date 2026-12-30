//! A gate's steps, timed while it runs: aiq reads the gate's output as it
//! grows and notes when each `start <step>` and `ok <step> (m:ss)` or
//! `FAIL <step> (m:ss, ...)` line arrives. Only for showing: it never
//! changes a gate's result, nor how a red one is read (crate::diagnose).

use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Steps kept per run, characters per name, and bytes of output read.
const STEPS: usize = 60;
const NAME: usize = 80;
const BYTES: u64 = 1024 * 1024;
/// How often the output is looked at.
const EVERY: Duration = Duration::from_millis(250);

struct Step {
    name: String,
    start: f64,
    end: f64,
    /// The time the gate printed, when it printed one.
    printed: Option<f64>,
    ok: bool,
    after: Option<String>,
}

struct Open {
    name: String,
    start: f64,
    after: Option<String>,
}

/// The steps read so far. A step is in `done` in the order they ended.
#[derive(Default)]
pub struct Steps {
    done: Vec<Step>,
    open: Vec<Open>,
    /// A name used twice, a limit reached: the steps are not the whole run.
    broken: bool,
    /// A failing step's block began: what follows is that step's output.
    over: bool,
}

/// `m:ss` or `h:mm:ss` in seconds.
fn clock(t: &str) -> Option<f64> {
    let p: Vec<&str> = t.split(':').collect();
    if !(2..=3).contains(&p.len()) {
        return None;
    }
    p.iter().try_fold(0.0, |s, x| {
        (!x.is_empty() && x.len() <= 4 && x.bytes().all(|b| b.is_ascii_digit()))
            .then(|| x.parse::<f64>().ok())
            .flatten()
            .map(|n| s * 60.0 + n)
    })
}

/// The name after `word`, with its last group when that holds a digit
/// (`Build (Release) (0:26, exit 1)`: the name is `Build (Release)`).
fn named<'a>(line: &'a str, word: &str) -> Option<(&'a str, &'a str)> {
    let rest = line.trim().strip_prefix(word)?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim();
    Some(match rest.rfind(" (") {
        Some(i) if word != "start" && rest[i..].bytes().any(|b| b.is_ascii_digit()) => {
            (rest[..i].trim(), rest[i + 2..].trim_end_matches(')'))
        }
        _ => (rest, ""),
    })
}

fn clean(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(NAME)
        .collect()
}

impl Steps {
    /// One line of the gate's output, seen `at` seconds after it started.
    pub fn line(&mut self, line: &str, at: f64) {
        if self.over {
            return;
        }
        if line.starts_with("=== ") && line.contains(": FAIL") {
            self.over = true;
            return;
        }
        if let Some((n, _)) = named(line, "start") {
            let name = clean(n);
            if self.open.iter().any(|o| o.name == name)
                || self.done.iter().any(|d| d.name == name)
                || self.open.len() + self.done.len() >= STEPS
            {
                self.broken = true;
                return;
            }
            self.open.push(Open {
                name,
                start: at,
                after: self.done.last().map(|d| d.name.clone()),
            });
            return;
        }
        for (word, ok) in [("ok", true), ("FAIL", false)] {
            let Some((n, group)) = named(line, word) else {
                continue;
            };
            // A line that ends no started step is some other output.
            let Some(i) = self.open.iter().position(|o| o.name == clean(n)) else {
                return;
            };
            let o = self.open.remove(i);
            self.done.push(Step {
                printed: group.split(',').next().and_then(|t| clock(t.trim())),
                name: o.name,
                start: o.start,
                end: at,
                ok,
                after: o.after,
            });
        }
    }

    /// Whether the times can be drawn: nothing broken, and every time the
    /// gate printed agrees with the one measured. They differ when the
    /// gate's output reaches the log late.
    fn exact(&self) -> bool {
        !self.broken
            && self.done.iter().all(|s| {
                s.printed
                    .is_some_and(|p| (s.end - s.start - p).abs() <= (p * 0.05).max(3.0))
            })
    }

    /// What the `gate` event keeps; `Null` for a gate that names fewer than
    /// two finished steps. `seconds` is the gate command's own time.
    pub fn value(&self, seconds: u64) -> Value {
        if self.done.len() < 2 {
            return Value::Null;
        }
        let r = |s: f64| (s * 10.0).round() / 10.0;
        json!({
            "steps": self.done.iter().map(|s| json!({"name": s.name, "start": r(s.start),
                "seconds": r(s.printed.unwrap_or(s.end - s.start)), "ok": s.ok,
                "after": s.after})).collect::<Vec<_>>(),
            "steps_open": self.open.iter().map(|o| json!({"name": o.name, "start": r(o.start),
                "after": o.after})).collect::<Vec<_>>(),
            "steps_exact": self.exact(),
            "gate_seconds": seconds,
        })
    }
}

/// Reads a growing log's new whole lines into [`Steps`].
pub struct Tail {
    log: PathBuf,
    began: Instant,
    looked: Option<Instant>,
    read: u64,
    rest: Vec<u8>,
    pub steps: Steps,
}

impl Tail {
    pub fn new(log: &Path) -> Tail {
        Tail {
            log: log.to_path_buf(),
            began: Instant::now(),
            looked: None,
            read: 0,
            rest: Vec::new(),
            steps: Steps::default(),
        }
    }

    /// Reads what the log gained, at most every [`EVERY`] unless `last`. A
    /// log that cannot be read leaves the steps as they are.
    pub fn look(&mut self, last: bool) {
        if !last && self.looked.is_some_and(|t| t.elapsed() < EVERY) {
            return;
        }
        self.looked = Some(Instant::now());
        let at = self.began.elapsed().as_secs_f64();
        let left = BYTES.saturating_sub(self.read);
        let Ok(mut f) = std::fs::File::open(&self.log) else {
            return;
        };
        if left == 0 {
            if f.metadata().is_ok_and(|m| m.len() > BYTES) {
                self.steps.broken = true;
            }
            return;
        }
        let mut new = Vec::new();
        if f.seek(SeekFrom::Start(self.read)).is_err()
            || f.take(left).read_to_end(&mut new).is_err()
        {
            return;
        }
        self.read += new.len() as u64;
        self.rest.extend_from_slice(&new);
        while let Some(i) = self.rest.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.rest.drain(..=i).collect();
            self.steps
                .line(String::from_utf8_lossy(&line).trim_end(), at);
        }
        if last && !self.rest.is_empty() {
            let line = std::mem::take(&mut self.rest);
            self.steps
                .line(String::from_utf8_lossy(&line).trim_end(), at);
        }
    }
}

/// The file beside a gate's log that carries its steps, so that a gate run
/// on an agent PC brings them back with its other results.
pub fn file(dir: &Path) -> PathBuf {
    dir.join("gate-steps.json")
}

/// The steps a finished gate left in `dir`; `Null` when it left none.
pub fn kept(dir: &Path) -> Value {
    std::fs::read_to_string(file(dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

/// Copies the steps' fields onto a `gate` event.
pub fn mark(ev: &mut Value, steps: &Value) {
    for k in ["steps", "steps_open", "steps_exact", "gate_seconds"] {
        if !steps[k].is_null() {
            ev[k] = steps[k].clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(lines: &[(f64, &str)]) -> Value {
        let mut s = Steps::default();
        for (at, l) in lines {
            s.line(l, *at);
        }
        s.value(200)
    }

    #[test]
    fn steps_side_by_side_keep_their_own_start_and_what_ended_before_them() {
        let v = run(&[
            (0.0, "  start  Lint"),
            (10.0, "  start  Build (Release)"),
            (60.0, "  ok     Lint (1:00)"),
            (61.0, "  start  Unit tests"),
            (110.0, "  ok     Build (Release) (1:40)"),
            (111.0, "  FAIL   Unit tests (0:50, exit 1)"),
            (112.0, "ok to go on"),
        ]);
        assert_eq!(v["steps_exact"], true, "{v}");
        assert_eq!(v["steps"][1]["name"], "Build (Release)");
        assert_eq!(v["steps"][1]["start"], 10.0);
        assert_eq!(v["steps"][1]["after"], Value::Null);
        assert_eq!(v["steps"][2]["after"], "Lint");
        assert_eq!(v["steps"][2]["ok"], false);
        assert_eq!(v["gate_seconds"], 200);
    }

    #[test]
    fn times_that_do_not_add_up_are_not_drawn() {
        // The output reached the log all at once, at the end.
        let late = run(&[
            (90.0, "start A"),
            (90.0, "ok A (1:00)"),
            (90.0, "start B"),
            (90.0, "ok B (0:30)"),
        ]);
        assert_eq!(late["steps_exact"], false, "{late}");
        assert_eq!(late["steps"][0]["seconds"], 60.0);
        // A name used twice, and a step without a time.
        let twice = [(0.0, "start A"), (1.0, "ok A (0:01)"), (1.0, "start B")];
        let mut l = twice.to_vec();
        l.extend([(2.0, "ok B (0:01)"), (3.0, "start A")]);
        assert_eq!(run(&l)["steps_exact"], false);
        let mut l = twice.to_vec();
        l.push((2.0, "ok B"));
        assert_eq!(run(&l)["steps_exact"], false);
    }

    #[test]
    fn a_stopped_step_stays_open_and_a_failing_steps_output_is_not_read() {
        let v = run(&[
            (0.0, "start A"),
            (0.0, "start B"),
            (0.0, "start C"),
            (5.0, "ok A (0:05)"),
            (9.0, "FAIL B (0:09)"),
            (9.0, "=== B: FAIL"),
            (9.0, "start inner"),
            (9.0, "ok C (0:09)"),
        ]);
        assert_eq!(v["steps"].as_array().map(Vec::len), Some(2), "{v}");
        assert_eq!(v["steps_open"][0]["name"], "C");
        assert_eq!(v["steps_open"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn a_gate_without_step_lines_has_none() {
        let v = run(&[(0.0, "start server"), (1.0, "ok 3 tests"), (2.0, "done")]);
        assert!(v.is_null(), "{v}");
        assert_eq!(clock("1:02:03"), Some(3723.0));
        assert_eq!(clock("12"), None);
        assert_eq!(clock("1:x"), None);
    }

    #[test]
    fn too_many_steps_are_not_called_the_whole_run() {
        let mut s = Steps::default();
        for i in 0..STEPS + 5 {
            s.line(&format!("start S{i}"), i as f64);
            s.line(&format!("ok S{i} (0:00)"), i as f64);
        }
        let v = s.value(100);
        assert_eq!(v["steps"].as_array().map(Vec::len), Some(STEPS));
        assert_eq!(v["steps_exact"], false);
    }
}
