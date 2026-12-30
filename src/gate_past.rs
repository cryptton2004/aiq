//! The steps of gates that ran before aiq timed them, read once from their
//! logs, so that the Gate page does not start empty after an update. What
//! was read is kept in kv; the events stay as they were written.

use crate::db;
use crate::gate_times::Gev;
use serde_json::{Map, Value};
use std::path::Path;
use std::time::{Duration, Instant};

const KEY: &str = "gate-steps-past";
/// The longest one call may read: a slow disk must not hold the page. The
/// next call goes on where this one stopped.
const WITHIN: Duration = Duration::from_secs(2);

/// Whether the gate's own log can tell its steps. After a rerun or a red
/// holdout, `seconds` or the log is not the gate command's own.
fn readable(g: &Gev, since: i64) -> bool {
    let log = g.data["log"].as_str().unwrap_or("");
    g.real()
        && g.at >= since
        && !g.data["steps"].is_array()
        && g.data["rerun"].is_null()
        && log.rsplit(['/', '\\']).next() == Some("gate.log")
}

/// Adds the steps to the `gates` since `since` that have none, newest
/// first. Only for showing: what cannot be read stays without steps.
pub fn fill(project: &str, gates: &mut [Gev], since: i64) {
    if !gates.iter().any(|g| readable(g, since)) {
        return;
    }
    let Ok(c) = db::open() else { return };
    let old: Map<String, Value> = db::kv_get(&c, project, KEY)
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let (mut kept, mut read) = (Map::new(), false);
    let began = Instant::now();
    for g in gates.iter_mut().rev().filter(|g| readable(g, since)) {
        let seq = g.seq.to_string();
        let v = match old.get(&seq) {
            Some(v) => v.clone(),
            None if began.elapsed() > WITHIN => continue,
            None => {
                read = true;
                let own = g.seconds() - g.data["holdout_seconds"].as_f64().unwrap_or(0.0);
                let log = Path::new(g.data["log"].as_str().unwrap_or(""));
                match crate::gate_steps::past(log, own.max(0.0) as u64) {
                    Ok(v) => v,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
                    Err(_) => continue,
                }
            }
        };
        crate::gate_steps::mark(&mut g.data, &v);
        kept.insert(seq, v);
    }
    if read {
        // Not kept, it is read again next time.
        let _ = db::kv_set(&c, project, KEY, &Value::Object(kept).to_string());
    }
}
