//! The steps of gates that ran before aiq timed them, read once from their
//! logs, so that the Gate page does not start empty after an update. What
//! was read is kept in kv; the events stay as they were written.

use crate::db::{self, Db};
use crate::error::Result;
use crate::gate_times::Gev;
use rusqlite::{Connection, params};
use serde_json::{Map, Value};
use std::collections::HashMap;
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
    let Ok(old) = saved(&c, project) else { return };
    let Ok(places) = places(&c, project, gates) else {
        return;
    };
    let mut new = Map::new();
    let began = Instant::now();
    for g in gates.iter_mut().rev().filter(|g| readable(g, since)) {
        let seq = g.seq.to_string();
        // An agent's log is copied to `log` here with its results.
        if let Some(m) = g.data["job"].as_i64().and_then(|j| places.get(&j)) {
            g.data["machine"] = Value::from(m.as_str());
        }
        let v = match old.get(&seq) {
            Some(v) => {
                crate::gate_steps::mark(&mut g.data, v);
                continue;
            }
            None if began.elapsed() > WITHIN => continue,
            None => {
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
        new.insert(seq, v);
    }
    if !new.is_empty() {
        // Not kept, it is read again next time.
        let oldest = gates.iter().map(|g| g.seq).min().unwrap_or(0);
        let _ = keep(&c, project, new, oldest);
    }
}

/// The agent PC each of these gates' jobs was placed on; none for this PC.
fn places(c: &Connection, project: &str, gates: &[Gev]) -> Result<HashMap<i64, String>> {
    let first = gates.iter().filter_map(|g| g.data["job"].as_i64()).min();
    let mut st = c
        .prepare(
            "SELECT id, json_extract(data, '$.machine') FROM jobs
             WHERE id >= ?1 AND project = ?2 AND kind = 'gate'
             AND json_extract(data, '$.machine') IS NOT NULL",
        )
        .db()?;
    st.query_map(params![first.unwrap_or(i64::MAX), project], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })
    .db()?
    .collect::<rusqlite::Result<_>>()
    .db()
}

fn saved(c: &Connection, project: &str) -> Result<Map<String, Value>> {
    let t = db::kv_get(c, project, KEY)?;
    Ok(t.and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default())
}

/// Adds `new` to what is saved now, which another request may have added
/// to meanwhile, and drops gates older than `oldest`.
fn keep(c: &Connection, project: &str, new: Map<String, Value>, oldest: i64) -> Result<()> {
    db::write(c, |c| {
        let mut all = saved(c, project)?;
        all.extend(new);
        all.retain(|seq, _| seq.parse::<i64>().is_ok_and(|s| s >= oldest));
        db::kv_set(c, project, KEY, &Value::Object(all).to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn what_another_request_saved_meanwhile_stays() {
        let c = db::memory().unwrap();
        let one = |k: &str| Map::from_iter([(k.to_string(), json!({"steps": []}))]);
        keep(&c, "demo", one("5"), 1).unwrap();
        keep(&c, "demo", one("9"), 1).unwrap();
        assert_eq!(saved(&c, "demo").unwrap().len(), 2);
        // A gate that left the window goes.
        keep(&c, "demo", one("12"), 9).unwrap();
        let left = saved(&c, "demo").unwrap();
        assert_eq!(left.keys().collect::<Vec<_>>(), ["12", "9"]);
    }
}
