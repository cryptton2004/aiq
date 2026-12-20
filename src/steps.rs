//! How long each step of a tick took, so a slow tick says why.
//!
//! [`time`] adds a step's wall time to this thread's list; [`spawned`]
//! adds the time spent waiting on a child program (`spawn:git`, ...).
//! A tick half [`take`]s its list at the end; the slowest half since the
//! last sample is kept for it ([`offer`], [`take_slowest`]).

use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Instant;

/// A half at least this long writes its steps to run.log.
const SLOW_MS: i64 = 10_000;

/// [`SLOW_MS`], or `AIQ_SLOW_TICK_MS` (for tests).
pub fn slow_ms() -> i64 {
    std::env::var("AIQ_SLOW_TICK_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(SLOW_MS)
}

thread_local! {
    static STEPS: RefCell<BTreeMap<String, i64>> = const { RefCell::new(BTreeMap::new()) };
}

/// The slowest half since the last sample: `(ms, {project, half, took_ms})`.
static SLOWEST: Mutex<Option<(i64, Value)>> = Mutex::new(None);

fn add(name: &str, ms: i64) {
    STEPS.with(|s| *s.borrow_mut().entry(name.to_string()).or_insert(0) += ms);
}

/// Runs `f` as the step `name`, adding its wall time to this thread's list.
pub fn time<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let v = f();
    add(name, t.elapsed().as_millis() as i64);
    v
}

/// Adds `ms` spent waiting on the program `prog` (`spawn:<prog>`).
pub fn spawned(prog: &str, t: Instant) {
    add(&format!("spawn:{prog}"), t.elapsed().as_millis() as i64);
}

/// A step of a tick at least this long is over its budget: named on its
/// own in run.log, so the next slow step shows the first time it runs.
const BUDGET_MS: i64 = 30_000;

/// The steps of `took` (a half's `took_ms`) over [`BUDGET_MS`], or
/// `AIQ_STEP_BUDGET_MS` (for tests); child-program time is not a step.
pub fn over_budget(took: &Value) -> Value {
    let budget = std::env::var("AIQ_STEP_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(BUDGET_MS);
    let mut m = Map::new();
    for (k, v) in took.as_object().into_iter().flatten() {
        if !k.starts_with("spawn:") && v.as_i64().is_some_and(|ms| ms >= budget) {
            m.insert(k.clone(), v.clone());
        }
    }
    Value::Object(m)
}

/// This thread's steps since the last take (the 15 longest), and
/// clears them.
pub fn take() -> Value {
    let all = STEPS.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let mut v: Vec<(String, i64)> = all.into_iter().filter(|(_, ms)| *ms > 0).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut m = Map::new();
    for (k, ms) in v.into_iter().take(15) {
        m.insert(k, json!(ms));
    }
    Value::Object(m)
}

/// Keeps `took` as the slowest half when it is.
pub fn offer(project: &str, half: &str, ms: i64, took: &Value) {
    if let Ok(mut s) = SLOWEST.lock()
        && s.as_ref().is_none_or(|(best, _)| ms > *best)
    {
        *s = Some((
            ms,
            json!({"project": project, "half": half, "ms": ms, "took_ms": took}),
        ));
    }
}

/// The slowest half since the last call, and clears it.
pub fn take_slowest() -> Option<Value> {
    SLOWEST
        .lock()
        .ok()
        .and_then(|mut s| s.take())
        .map(|(_, v)| v)
}

/// The Machines page's table of the window's slowest tick halves (10 s
/// or more), slowest first, each with its five longest steps.
pub fn slow_table(samples: &[(i64, Value)]) -> Value {
    let mut slow: Vec<(i64, &Value)> = samples
        .iter()
        .filter(|(_, d)| {
            d["tick_steps"]["ms"]
                .as_i64()
                .is_some_and(|ms| ms >= SLOW_MS)
        })
        .map(|(at, d)| (*at, &d["tick_steps"]))
        .collect();
    slow.sort_by_key(|(at, s)| (std::cmp::Reverse(s["ms"].as_i64()), *at));
    let rows: Vec<Value> = slow
        .iter()
        .take(20)
        .map(|(at, s)| {
            let mut steps: Vec<(&String, i64)> = s["took_ms"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k, v.as_i64()?)))
                        .collect()
                })
                .unwrap_or_default();
            steps.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            let named = steps
                .iter()
                .take(5)
                .map(|(k, ms)| format!("{k} {:.1} s", *ms as f64 / 1000.0))
                .collect::<Vec<_>>()
                .join(", ");
            json!([
                crate::holds::clock(*at),
                s["project"],
                s["half"],
                format!("{:.1}", s["ms"].as_i64().unwrap_or(0) as f64 / 1000.0),
                named
            ])
        })
        .collect();
    json!({"title": "Slow ticks (10 s or more) and where their time went",
        "columns": ["Time", "Project", "Half", "Seconds", "Longest steps"],
        "rows": rows})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_add_up_and_a_take_clears_them() {
        let _ = take();
        add("a", 5);
        add("a", 7);
        add("b", 20);
        add("zero", 0);
        let t = take();
        assert_eq!(t, json!({"b": 20, "a": 12}));
        assert_eq!(take(), json!({}));
        let slept = time("c", || {
            std::thread::sleep(std::time::Duration::from_millis(3));
            3
        });
        assert_eq!(slept, 3);
        assert!(take().get("c").is_some_and(|v| v.as_i64().is_some()));
    }

    #[test]
    fn the_slowest_half_is_kept_until_taken() {
        let _ = take_slowest();
        offer("p", "scheduling", 10, &json!({"x": 1}));
        offer("p", "integration", 30, &json!({"y": 2}));
        offer("q", "scheduling", 20, &json!({}));
        let s = take_slowest().unwrap_or_default();
        assert_eq!(s["ms"], 30);
        assert_eq!(s["half"], "integration");
        assert!(take_slowest().is_none());
    }

    #[test]
    fn the_slow_ticks_table_lists_slow_halves_slowest_first() {
        let sample = |ms: i64, took: Value| {
            json!({"tick_steps": {"project": "demo",
            "half": "scheduling", "ms": ms, "took_ms": took}})
        };
        let s = vec![
            (
                1,
                sample(12_000, json!({"spawn:ait": 9_000, "dispatch": 11_000})),
            ),
            (2, sample(3_000, json!({"queue": 2_000}))),
            (3, sample(40_000, json!({"integrate": 39_000}))),
            (4, json!({"tick_ms": 5})),
        ];
        let t = slow_table(&s);
        let rows = t["rows"].as_array().cloned().unwrap_or_default();
        assert_eq!(rows.len(), 2, "{t}");
        assert_eq!(rows[0][3], "40.0");
        assert_eq!(rows[1][4], "dispatch 11.0 s, spawn:ait 9.0 s");
    }

    #[test]
    fn only_steps_past_the_budget_are_named() {
        let took = json!({"review-start": 149_000, "leftovers": 29_000, "spawn:git": 109_000});
        assert_eq!(over_budget(&took), json!({"review-start": 149_000}));
    }
}
