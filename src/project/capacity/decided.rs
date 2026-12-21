//! What the last scheduling tick decided, kept per project so the pages
//! show the scheduler's own reasons. A page never works a hold out again:
//! when the decision no longer applies it says the next tick decides.

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::output::line;
use crate::project::capacity::Capacity;
use serde_json::{Value, json};

const KEY: &str = "last_start";

/// A decision older than this says nothing about now.
const FRESH_MS: i64 = 10 * 60_000;

/// Stores the scheduling half's decision: `{at, version, slots, paused,
/// build_idle, queued: {issue: reason}, skipped}`. `build_idle` is why a
/// build slot stayed free (the review stage's own hold is not it).
pub fn record(repo: &Repo, cfg: &Config, p: &Value) -> Result<()> {
    let rows = p["workers"].as_array().cloned().unwrap_or_default();
    let build_idle = rows
        .iter()
        .rfind(|w| w["state"] == "idle" && w["stage"] != "review")
        .and_then(|w| w["reason"].as_str());
    let mut queued = serde_json::Map::new();
    for w in rows.iter().filter(|w| w["state"] == "queued") {
        if let (Some(i), Some(r)) = (w["issue"].as_str(), w["reason"].as_str()) {
            queued.entry(i).or_insert_with(|| json!(r));
        }
    }
    let v = json!({"at": crate::events::now_i64(), "version": env!("CARGO_PKG_VERSION"),
        "slots": crate::project::capacity::of_cfg(repo, cfg)?.slots,
        "paused": crate::peak::paused(repo)?.is_some(),
        "build_idle": build_idle, "queued": queued, "skipped": skipped(&rows)});
    let c = crate::db::open()?;
    crate::db::kv_set(&c, &repo.project, KEY, &v.to_string())
}

/// Why nothing started, when nothing did: the skipped, waiting and note
/// rows, so a page can say why ready work waits.
fn skipped(rows: &[Value]) -> String {
    let started = rows
        .iter()
        .any(|w| matches!(w["state"].as_str(), Some("started" | "rework" | "resumed")));
    if started {
        return String::new();
    }
    rows.iter()
        .filter(|w| matches!(w["state"].as_str(), Some("skipped" | "waiting" | "note")))
        .take(6)
        .map(|w| match w["issue"].as_str() {
            Some(i) => format!("{i}: {}", line(w["reason"].as_str().unwrap_or(""), 160)),
            None => line(w["reason"].as_str().unwrap_or(""), 200),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The last decision while it still applies to `now` (same aiq, same
/// slots, same pause, under ten minutes old); else what to say instead.
pub fn current(repo: &Repo, now: &Capacity) -> std::result::Result<Value, String> {
    let next = "the next scheduling tick decides";
    let v: Option<Value> = crate::db::open()
        .ok()
        .and_then(|c| crate::db::kv_get(&c, &repo.project, KEY).ok().flatten())
        .and_then(|t| serde_json::from_str(&t).ok());
    let Some(v) = v else {
        return Err(format!("no scheduling tick yet; {next}"));
    };
    let age = crate::events::now_i64() - v["at"].as_i64().unwrap_or(0);
    if age >= FRESH_MS {
        return Err(format!(
            "no scheduling tick for {} min (is aiq run running?)",
            age / 60_000
        ));
    }
    if v["version"] != env!("CARGO_PKG_VERSION") {
        return Err(format!(
            "the last tick ran aiq {}; {next}",
            v["version"].as_str().unwrap_or("?")
        ));
    }
    if v["slots"].as_u64() != Some(now.slots as u64) {
        return Err(format!(
            "the slots changed since the last tick ({} now {}); {next}",
            v["slots"], now.slots
        ));
    }
    let paused = crate::peak::paused(repo).ok().flatten().is_some();
    if v["paused"] != paused {
        return Err(format!("the pause changed since the last tick; {next}"));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn nothing_started_lists_why_and_a_start_clears_it() {
        let rows = vec![
            json!({"issue": "APP-1", "state": "skipped", "reason": "an open question"}),
            json!({"state": "idle", "reason": "peak hours"}),
        ];
        assert_eq!(super::skipped(&rows), "APP-1: an open question");
        let mut more = rows.clone();
        more.push(json!({"issue": "APP-2", "state": "started"}));
        assert_eq!(super::skipped(&more), "");
    }
}
