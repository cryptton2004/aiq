//! What the last scheduling tick decided, kept per project so the dashboard
//! shows the scheduler's own reasons and never works out a hold again.

use crate::config::Repo;
use serde_json::{Value, json};

pub const KEY: &str = "last_start";

/// What the scheduling half decided, for the dashboard to show as said:
/// `{at, idle: [reason], queued: {issue: reason}}`. The dashboard never
/// works out a hold or a limit again on its own.
pub fn record(p: &Value) -> Value {
    let rows = p["workers"].as_array().cloned().unwrap_or_default();
    let idle: Vec<Value> = rows
        .iter()
        .filter(|w| w["state"] == "idle")
        .filter_map(|w| w["reason"].as_str().map(|r| json!(r)))
        .collect();
    let mut queued = serde_json::Map::new();
    for w in rows.iter().filter(|w| w["state"] == "queued") {
        if let (Some(i), Some(r)) = (w["issue"].as_str(), w["reason"].as_str()) {
            queued.entry(i).or_insert_with(|| json!(r));
        }
    }
    json!({"at": crate::events::now_i64(), "idle": idle, "queued": queued})
}

/// The last scheduling tick's decision ([`record`]) while it is under
/// ten minutes old; an older one says nothing about now.
pub fn last(repo: &Repo) -> Option<Value> {
    let c = crate::db::open().ok()?;
    let v: Value = serde_json::from_str(&crate::db::kv_get(&c, &repo.project, KEY).ok()??).ok()?;
    let age = crate::events::now_i64() - v["at"].as_i64()?;
    (age < 10 * 60_000).then_some(v)
}
