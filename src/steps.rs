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
}
