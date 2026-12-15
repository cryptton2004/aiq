//! Memory headroom for gates. A gate alone took this PC from 77% to 98%
//! of its memory and its tests timed out at the peak (2026-12-14), while
//! the build hold (`memory_hold`) only ever stopped new builds; a gate
//! that started at 66% with two builds beside it reached 95% and its
//! tests crashed (2026-12-15). Gates are admitted, not patched after:
//!
//! - **Admission.** A gate that would run on this PC waits while its last
//!   two fresh samples read memory at or above `gate_memory_start`
//!   percent, or less free commit (what Windows may still promise to
//!   programs) than past gates here used: the largest drop in free commit
//!   during the last [`HISTORY`] local gates, plus 2 GB. After 30 minutes
//!   of waiting it starts anyway and says so.
//! - **Builds yield.** While a gate runs on this PC or waits for headroom,
//!   no new build starts (`gate_memory_start = 0` turns both off).
//! - **Backstop.** A red from a gate that ran through a peak anyway is the
//!   machine's, once per tip ([`crate::jobs`]).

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

/// How many of the newest local gates size the headroom a gate needs.
pub const HISTORY: usize = 10;

/// The free commit (MB) a gate needs to start: the largest drop in free
/// commit during the last [`HISTORY`] finished gates on this PC, plus the
/// floor. `None` with no such gate sampled yet.
pub fn need_mb() -> Result<Option<f64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT started, ended FROM jobs WHERE kind = 'gate' AND ended IS NOT NULL
             AND json_extract(data, '$.machine') IS NULL ORDER BY id DESC LIMIT ?1",
        )
        .db()?;
    let gates: Vec<(i64, i64)> = st
        .query_map([HISTORY as i64], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let mut drops = Vec::new();
    for (from, to) in gates {
        let mut st = c
            .prepare(
                "SELECT json_extract(data, '$.commit_free_mb') FROM samples
                 WHERE project = '*' AND at_ms BETWEEN ?1 AND ?2 ORDER BY at_ms",
            )
            .db()?;
        let free: Vec<f64> = st
            .query_map([from - 90_000, to], |r| r.get::<_, Option<f64>>(0))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?
            .into_iter()
            .flatten()
            .collect();
        drops.extend(drop_of(&free));
    }
    Ok(drops
        .into_iter()
        .reduce(f64::max)
        .map(|d| d + COMMIT_FLOOR_MB))
}

/// How much free commit a gate used: its first sample less its lowest.
/// `None` with fewer than two samples.
pub fn drop_of(free: &[f64]) -> Option<f64> {
    let first = *free.first()?;
    (free.len() >= 2).then(|| (first - free.iter().copied().fold(first, f64::min)).max(0.0))
}

/// Whether both samples are fresh and have less free commit than `need`.
pub fn short(last: &[Sample], need: f64, now: i64) -> bool {
    last.len() == 2
        && last
            .iter()
            .all(|(at, _, free)| now - at < FRESH_MS && free.is_some_and(|f| f < need))
}

/// Why new builds wait for a gate on this PC, if they do: one runs, or
/// one waits for headroom. Builds that started beside a gate drove it to
/// its peak (2026-12-15).
pub fn gate_busy(cfg: &Config) -> Result<Option<String>> {
    if cfg.num("gate_memory_start")? == 0 {
        return Ok(None);
    }
    let c = db::open()?;
    let running: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE kind = 'gate' AND state = 'running'
             AND json_extract(data, '$.machine') IS NULL",
            [],
            |r| r.get(0),
        )
        .db()?;
    if running > 0 {
        return Ok(Some(
            "a gate is running on this PC; no new build starts until it ends".to_string(),
        ));
    }
    let now = now_i64();
    let mut st = c
        .prepare("SELECT value FROM kv WHERE key = 'gate_memory_waiting' AND value <> ''")
        .db()?;
    let waits: Vec<String> = st
        .query_map([], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    // "<since> <last asked>": a wait asked about in the last 5 minutes.
    let waiting = waits.iter().any(|w| {
        w.split_whitespace()
            .nth(1)
            .and_then(|a| a.parse::<i64>().ok())
            .is_some_and(|asked| now - asked < DEMAND_MS)
    });
    Ok(waiting.then(|| {
        "a gate on this PC waits for memory headroom; no new build starts until it has started"
            .to_string()
    }))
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
    let need = need_mb()?;
    let low = need.filter(|n| short(&last, *n, now));
    if !full(&last, limit, now) && low.is_none() {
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
    let mut what = reads(&last[0]);
    if let Some(n) = low {
        what = format!(
            "{:.1} GB of commit free, and gates here have needed {:.1} GB",
            last[0].2.unwrap_or(0.0) / 1024.0,
            n / 1024.0
        );
    }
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

/// Whether a red at a memory peak on `tip` is the first: one free gate
/// again per submission. Records it, so the next one is not.
pub fn first_peak(repo: &Repo, tip: &str) -> Result<bool> {
    let c = db::open()?;
    let key = format!("peak_red:{tip}");
    if db::kv_get(&c, &repo.project, &key)?.is_some() {
        return Ok(false);
    }
    db::kv_set(&c, &repo.project, &key, &now_i64().to_string())?;
    Ok(true)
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

    #[test]
    fn a_gate_needs_the_commit_past_gates_used() {
        // A gate that went from 9 GB free to 1 GB used 8 GB.
        assert_eq!(
            drop_of(&[9_000.0, 5_000.0, 1_000.0, 4_000.0]),
            Some(8_000.0)
        );
        assert_eq!(drop_of(&[3_000.0, 3_500.0]), Some(0.0));
        assert_eq!(drop_of(&[3_000.0]), None, "one sample says nothing");
        let now = 10_000_000;
        let s = |ago: i64, free: Option<f64>| (now - ago, Some(60.0), free);
        let low = [s(1_000, Some(6_000.0)), s(61_000, Some(7_000.0))];
        assert!(short(&low, 10_000.0, now));
        assert!(!short(&low, 6_500.0, now), "one sample has room");
        assert!(!short(&[s(1_000, None), s(61_000, None)], 10_000.0, now));
        assert!(!short(
            &[s(400_000, Some(1.0)), s(460_000, Some(1.0))],
            10_000.0,
            now
        ));
    }
}
