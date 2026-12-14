//! Memory headroom for gates. A gate alone took this PC from 77% to 98%
//! of its memory and its tests timed out at the peak (2026-12-14), while
//! the build hold (`memory_hold`) only ever stopped new builds. Now a gate
//! that would run on this PC waits while its last two fresh samples read
//! memory at or above `gate_memory_start` percent, or less than 2 GB of
//! commit free (what Windows may still promise to programs). After 30
//! minutes of waiting it starts anyway and says so. While a gate runs
//! here, new builds use the tighter of `memory_hold` and the running
//! gate's `gate_memory_start`.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use serde_json::json;

/// Less free commit than this (MB) is full, whatever the percentage says.
pub const COMMIT_FLOOR_MB: f64 = 2048.0;
/// How old a sample may be and still hold anything (ms).
pub const FRESH_MS: i64 = 3 * 60_000;
/// How long a gate waits for headroom before it starts anyway (ms).
pub const STARVE_MS: i64 = 30 * 60_000;
/// A wait not asked about for this long is over (ms).
const DEMAND_MS: i64 = 5 * 60_000;
/// The kv key (project `*`) with the running local gate's threshold.
pub const RUNNING_LIMIT: &str = "gate_memory_running";

/// One machine sample: when, memory in use (%), free commit (MB).
pub type Sample = (i64, Option<f64>, Option<f64>);

/// The machine's last two samples, newest first.
pub fn last_two() -> Result<Vec<Sample>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT at_ms, json_extract(data, '$.mem'), json_extract(data, '$.commit_free_mb')
             FROM samples WHERE project = '*' ORDER BY at_ms DESC LIMIT 2",
        )
        .db()?;
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()
}

/// Whether both samples are fresh and full: memory at or above `limit`
/// percent, or free commit under the floor. Missing or old samples are
/// never full, so a stopped sampler holds nothing.
pub fn full(last: &[Sample], limit: u64, now: i64) -> bool {
    let one = |(at, mem, free): &Sample| {
        now - at < FRESH_MS
            && (mem.is_some_and(|m| m >= limit as f64) || free.is_some_and(|f| f < COMMIT_FLOOR_MB))
    };
    last.len() == 2 && last.iter().all(one)
}

/// How a sample reads, for a reason: `memory in use is 91%` and, when
/// commit is short, `, 1.2 GB of commit free`.
pub fn reads(s: &Sample) -> String {
    let mut t = format!("memory in use is {:.0}%", s.1.unwrap_or(0.0));
    if let Some(f) = s.2.filter(|f| *f < COMMIT_FLOOR_MB) {
        t.push_str(&format!(", {:.1} GB of commit free", f / 1024.0));
    }
    t
}

/// Why a gate that would run on this PC must wait now, if it must. Also
/// keeps the wait's start, so after [`STARVE_MS`] the gate starts anyway.
pub fn hold(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    let limit = cfg.num("gate_memory_start")?;
    let c = db::open()?;
    let key = "gate_memory_waiting";
    if limit == 0 {
        return Ok(None);
    }
    let last = last_two()?;
    let now = now_i64();
    if !full(&last, limit, now) {
        db::kv_set(&c, &repo.project, key, "")?;
        return Ok(None);
    }
    // "<since> <last asked>": a wait nobody asked about for 5 minutes is
    // over, so an old start never lets a new gate through at once.
    let kept = db::kv_get(&c, &repo.project, key)?.unwrap_or_default();
    let mut parts = kept
        .split_whitespace()
        .filter_map(|v| v.parse::<i64>().ok());
    let since = match (parts.next(), parts.next()) {
        (Some(s), Some(asked)) if now - asked < DEMAND_MS => s,
        _ => now,
    };
    let what = reads(&last[0]);
    if now - since >= STARVE_MS {
        db::kv_set(&c, &repo.project, key, "")?;
        events::append(
            repo,
            None,
            "gate",
            "memory-start",
            json!({"waited_min": (now - since) / 60_000, "reason":
                format!("the gate started at {what} after waiting 30 min")}),
        )?;
        return Ok(None);
    }
    db::kv_set(&c, &repo.project, key, &format!("{since} {now}"))?;
    Ok(Some(format!(
        "{what} (gate_memory_start = {limit}); the gate waits for headroom \
         (it starts anyway after 30 minutes)"
    )))
}

/// The tighter build threshold while a gate runs on this PC: the running
/// gate's `gate_memory_start` when it is set and below `memory_hold`.
pub fn build_limit(memory_hold: u64) -> Result<u64> {
    let c = db::open()?;
    let running: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE kind = 'gate' AND state = 'running'
             AND json_extract(data, '$.machine') IS NULL",
            [],
            |r| r.get(0),
        )
        .db()?;
    if running == 0 {
        return Ok(memory_hold);
    }
    let gate = db::kv_get(&c, "*", RUNNING_LIMIT)?
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    Ok(match (memory_hold, gate) {
        (0, g) => g,
        (m, 0) => m,
        (m, g) => m.min(g),
    })
}

/// Memory in use (%) at which a gate's timeouts are the machine's.
pub const PEAK: f64 = 95.0;

/// The worst memory reading on this PC while the gate of `tree` ran (a
/// minute either side), when it was a peak: memory at or above [`PEAK`]
/// or under 2 GB of commit free. Read from the gate's own record and the
/// samples, so a cached red replays the same answer.
pub fn peak_during(project: &str, tree: &str) -> Result<Option<String>> {
    let c = db::open()?;
    let row: Option<(i64, i64)> = rusqlite::OptionalExtension::optional(c.query_row(
        "SELECT seconds, finished FROM gates WHERE project = ?1 AND tree = ?2",
        rusqlite::params![project, tree],
        |r| Ok((r.get::<_, Option<i64>>(0)?.unwrap_or(0), r.get(1)?)),
    ))
    .db()?;
    let Some((seconds, finished)) = row else {
        return Ok(None);
    };
    let from = finished - seconds * 1000 - 60_000;
    let mut st = c
        .prepare(
            "SELECT at_ms, json_extract(data, '$.mem'), json_extract(data, '$.commit_free_mb')
             FROM samples WHERE project = '*' AND at_ms BETWEEN ?1 AND ?2",
        )
        .db()?;
    let samples: Vec<Sample> = st
        .query_map(rusqlite::params![from, finished + 60_000], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    Ok(worst(&samples))
}

/// The worst peak reading among `samples`, as a reason says it.
pub fn worst(samples: &[Sample]) -> Option<String> {
    let peak =
        |s: &&Sample| s.1.is_some_and(|m| m >= PEAK) || s.2.is_some_and(|f| f < COMMIT_FLOOR_MB);
    samples
        .iter()
        .filter(peak)
        .max_by(|a, b| a.1.unwrap_or(0.0).total_cmp(&b.1.unwrap_or(0.0)))
        .map(reads)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gate_waits_only_on_two_fresh_full_samples() {
        let now = 10_000_000;
        let s = |ago: i64, mem: f64, free: Option<f64>| (now - ago, Some(mem), free);
        assert!(full(
            &[s(1_000, 80.0, None), s(61_000, 76.0, None)],
            75,
            now
        ));
        // One sample under the limit, or an old one: no wait.
        assert!(!full(
            &[s(1_000, 80.0, None), s(61_000, 70.0, None)],
            75,
            now
        ));
        assert!(!full(
            &[s(1_000, 80.0, None), s(400_000, 80.0, None)],
            75,
            now
        ));
        assert!(!full(&[s(1_000, 80.0, None)], 75, now));
        // Commit short with memory under the limit: full.
        let short = [s(1_000, 60.0, Some(900.0)), s(61_000, 61.0, Some(1_500.0))];
        assert!(full(&short, 75, now));
        assert_eq!(
            reads(&short[0]),
            "memory in use is 60%, 0.9 GB of commit free"
        );
        // The worst peak while a gate ran, if there was one.
        let run = [s(0, 88.0, None), s(0, 98.0, None), s(0, 96.0, None)];
        assert_eq!(worst(&run).as_deref(), Some("memory in use is 98%"));
        assert_eq!(worst(&run[..1]), None);
        // Unknown readings hold nothing.
        assert!(!full(&[(now, None, None), (now - 1, None, None)], 75, now));
    }
}
