//! A gate's steps, timed while it runs: aiq reads the gate's output as it
//! grows and notes when each `start <step>` and `ok <step> (m:ss)` or
//! `FAIL <step> (m:ss, ...)` line arrives. Only for showing: it never
//! changes a gate's result, nor how a red one is read (crate::diagnose).

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Steps kept per run, characters per name, and bytes of output read.
const STEPS: usize = 60;
const NAME: usize = 80;
const BYTES: u64 = 1024 * 1024;
/// How often the output is looked at.
const EVERY: Duration = Duration::from_millis(250);

/// How far a line may be off in a gate of `seconds` for the picture of the
/// whole gate to hold.
pub fn near(seconds: f64) -> f64 {
    (seconds * 0.03).max(3.0)
}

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
    /// When the lines came is not known: they are read from an old log.
    unseen: bool,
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

    /// How far the time between a step's two lines is off the time it
    /// printed: above zero, its last line came late; below, its first.
    fn off(s: &Step) -> f64 {
        s.printed.map_or(0.0, |p| s.end - s.start - p)
    }

    /// Where the steps' starts come from: `measured` when each line came in
    /// time for a picture of the whole gate (a gate may print an `ok` some
    /// seconds after its step ended), else `order`: each step from the end
    /// of the one it came after. `none`: the steps are not the whole run, or
    /// one gave no time to check them by.
    fn placed(&self, seconds: f64) -> &'static str {
        let near = near(seconds);
        if self.broken || self.done.iter().any(|s| s.printed.is_none()) {
            "none"
        } else if !self.unseen && self.done.iter().all(|s| Self::off(s).abs() <= near) {
            "measured"
        } else {
            "order"
        }
    }

    /// What the `gate` event keeps; `Null` for a gate that names fewer than
    /// two finished steps. `seconds` is the gate command's own time.
    pub fn value(&self, seconds: u64) -> Value {
        if self.done.len() < 2 {
            return Value::Null;
        }
        let placed = self.placed(seconds as f64);
        let mut ends: HashMap<&str, f64> = HashMap::new();
        // Never before the end of the step it came after.
        let from = |after: &Option<String>, ends: &HashMap<&str, f64>, start: f64| {
            let end = after.as_deref().and_then(|a| ends.get(a)).copied();
            match placed {
                "order" => end.unwrap_or(0.0),
                "measured" => start.max(end.unwrap_or(0.0)),
                _ => start,
            }
        };
        let r = |s: f64| (s * 10.0).round() / 10.0;
        let mut steps = Vec::new();
        for s in &self.done {
            let took = s.printed.unwrap_or(s.end - s.start);
            let began = (s.start + Self::off(s).min(0.0)).max(0.0);
            let start = from(&s.after, &ends, began);
            ends.insert(&s.name, start + took);
            steps.push(
                json!({"name": s.name, "start": r(start), "seconds": r(took),
                "ok": s.ok, "after": s.after}),
            );
        }
        let open: Vec<Value> = self
            .open
            .iter()
            .map(|o| {
                json!({"name": o.name, "start": r(from(&o.after, &ends, o.start)),
                    "after": o.after})
            })
            .collect();
        json!({"steps": steps, "steps_open": open, "steps_exact": placed == "measured",
            "steps_placed": placed, "gate_seconds": seconds})
    }
}

/// The steps in the log of a gate nobody timed, placed by their order.
pub fn past(log: &Path, seconds: u64) -> std::io::Result<Value> {
    let mut tail = Tail::new(log);
    tail.steps.unseen = true;
    tail.read_new(true)?;
    tail.steps.broken |= tail.read >= BYTES;
    Ok(tail.steps.value(seconds))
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
        let _ = self.read_new(last);
    }

    fn read_new(&mut self, last: bool) -> std::io::Result<()> {
        let at = self.began.elapsed().as_secs_f64();
        let left = BYTES.saturating_sub(self.read);
        let mut f = std::fs::File::open(&self.log)?;
        if left == 0 {
            if f.metadata().is_ok_and(|m| m.len() > BYTES) {
                self.steps.broken = true;
            }
            return Ok(());
        }
        let mut new = Vec::new();
        f.seek(SeekFrom::Start(self.read))?;
        f.take(left).read_to_end(&mut new)?;
        self.read += new.len() as u64;
        self.rest.extend_from_slice(&new);
        // The whole lines, and at the end the last one without its newline.
        let whole = match self.rest.iter().rposition(|b| *b == b'\n') {
            _ if last => self.rest.len(),
            Some(i) => i + 1,
            None => return Ok(()),
        };
        let left = self.rest.split_off(whole);
        for line in std::mem::replace(&mut self.rest, left).split(|b| *b == b'\n') {
            self.steps
                .line(String::from_utf8_lossy(line).trim_end(), at);
        }
        Ok(())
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
    for k in [
        "steps",
        "steps_open",
        "steps_exact",
        "steps_placed",
        "gate_seconds",
    ] {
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
    fn one_line_that_comes_late_does_not_spoil_the_picture() {
        // A gate that prints `ok` when it next looks at its steps: a short
        // step's line comes 5 seconds late in a gate of 200.
        let v = run(&[
            (0.0, "start Long"),
            (0.0, "start Short"),
            (24.0, "ok Short (0:19)"),
            (24.0, "start Next"),
            (150.0, "ok Long (2:30)"),
            (195.0, "ok Next (2:51)"),
        ]);
        assert_eq!(v["steps_placed"], "measured", "{v}");
        assert_eq!(v["steps"][0]["seconds"], 19.0);
        assert_eq!(v["steps"][2]["start"], 24.0);
        // A first line that came late: the step began when its time says.
        let v = run(&[
            (0.0, "start A"),
            (20.0, "ok A (0:20)"),
            (25.0, "start B"),
            (60.0, "ok B (0:40)"),
        ]);
        assert_eq!(v["steps"][1]["start"], 20.0, "{v}");
        // Never before the step it came after ended.
        let v = run(&[
            (0.0, "start A"),
            (20.0, "ok A (0:20)"),
            (21.0, "start B"),
            (60.0, "ok B (0:44)"),
        ]);
        assert_eq!(v["steps_placed"], "measured", "{v}");
        assert_eq!(v["steps"][1]["start"], 20.0, "{v}");
    }

    #[test]
    fn output_that_came_all_at_once_is_placed_by_its_order() {
        let late = [
            (190.0, "start A"),
            (190.0, "start C"),
            (190.0, "ok A (1:00)"),
            (190.0, "start B"),
            (190.0, "ok C (1:10)"),
            (190.0, "ok B (0:30)"),
        ];
        let v = run(&late);
        assert_eq!(v["steps_placed"], "order", "{v}");
        assert_eq!(v["steps_exact"], false);
        assert_eq!(v["steps"][1]["start"], 0.0);
        assert_eq!(v["steps"][2]["start"], 60.0, "{v}");
        // A step without a time cannot be checked, late or not.
        let v = run(&[
            (0.0, "start A"),
            (60.0, "ok A (1:00)"),
            (60.0, "start B"),
            (60.0, "ok B"),
        ]);
        assert_eq!(v["steps_placed"], "none", "{v}");
        let mut l = late.to_vec();
        l.extend([(190.0, "start D"), (190.0, "ok D")]);
        assert_eq!(run(&l)["steps_placed"], "none");
        // A name used twice: the steps are not the whole run.
        let twice = run(&[
            (0.0, "start A"),
            (1.0, "ok A (0:01)"),
            (1.0, "start B"),
            (2.0, "ok B (0:01)"),
            (3.0, "start A"),
        ]);
        assert_eq!(twice["steps_placed"], "none");
    }

    #[test]
    fn an_old_log_that_cannot_be_read_is_an_error_not_a_gate_without_steps() {
        let dir = std::env::temp_dir();
        assert!(past(&dir.join("no-such-gate.log"), 10).is_err());
        assert!(past(&dir, 10).is_err(), "a folder opens but does not read");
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
