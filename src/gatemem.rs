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
//! - **Backstop.** A solo red from a gate that ran through a peak anyway
//!   is the machine's, once per tip ([`machine_red`]).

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
/// floor. A gate counts only when [`drop_in`] can measure it and no other
/// gate on this PC overlapped it. `None` with no such gate yet.
pub fn need_mb() -> Result<Option<f64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT g.started, g.ended FROM jobs g WHERE g.kind = 'gate' AND g.ended IS NOT NULL
             AND json_extract(g.data, '$.machine') IS NULL
             AND NOT EXISTS (SELECT 1 FROM jobs o WHERE o.kind = 'gate' AND o.id <> g.id
                 AND json_extract(o.data, '$.machine') IS NULL
                 AND o.started < g.ended AND COALESCE(o.ended, g.ended) > g.started)
             ORDER BY g.id DESC LIMIT ?1",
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
                "SELECT at_ms, json_extract(data, '$.commit_free_mb') FROM samples
                 WHERE project = '*' AND at_ms BETWEEN ?1 AND ?2 ORDER BY at_ms",
            )
            .db()?;
        let free: Vec<(i64, Option<f64>)> = st
            .query_map([from - BASELINE_MS, to], |r| Ok((r.get(0)?, r.get(1)?)))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        drops.extend(drop_in(&free, from, to));
    }
    Ok(drops
        .into_iter()
        .reduce(f64::max)
        .map(|d| d + COMMIT_FLOOR_MB))
}

/// How far before a gate's start its baseline sample may be (ms).
const BASELINE_MS: i64 = 90_000;
/// The longest gap between samples a measured gate may have (ms).
const GAP_MS: i64 = 3 * 60_000;

/// How much free commit a gate used, from `samples` (time, free commit
/// MB) between `from` less [`BASELINE_MS`] and `to`: the last reading at
/// or before its start less the lowest reading during it. `None` when it
/// cannot be told: no baseline before the start, no reading during the
/// run, or a gap longer than [`GAP_MS`] (a stalled sampler).
pub fn drop_in(samples: &[(i64, Option<f64>)], from: i64, to: i64) -> Option<f64> {
    let read: Vec<(i64, f64)> = samples
        .iter()
        .filter_map(|(at, f)| f.map(|f| (*at, f)))
        .collect();
    let base = read.iter().rev().find(|(at, _)| *at <= from)?;
    let during: Vec<&(i64, f64)> = read
        .iter()
        .filter(|(at, _)| *at > from && *at <= to)
        .collect();
    let mut at = base.0;
    for (t, _) in &during {
        if t - at > GAP_MS {
            return None;
        }
        at = *t;
    }
    if during.is_empty() || to - at > GAP_MS {
        return None;
    }
    let low = during.iter().map(|(_, f)| *f).fold(base.1, f64::min);
    Some((base.1 - low).max(0.0))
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
    // "<since> <last asked>": builds yield to a wait asked about in the
    // last 5 minutes (`gate_busy`); the wait's own clock runs on.
    let kept = db::kv_get(&c, &repo.project, key)?.unwrap_or_default();
    let mut parts = kept
        .split_whitespace()
        .filter_map(|v| v.parse::<i64>().ok());
    let since = match (parts.next(), parts.next()) {
        // The same wait goes on across gaps between ticks (a long gate
        // elsewhere, a slow tick): only one nobody asked about for the
        // whole starve time is over, so a gap never restarts the clock.
        (Some(s), Some(asked)) if now - asked < STARVE_MS => s,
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

/// The worst memory reading on this PC while the gate of `tree` ran (and
/// the minute before it, what it started on; never one after it ended),
/// when it was a peak: memory at or above [`PEAK`]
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
        .query_map(rusqlite::params![from, finished], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    Ok(worst(&samples))
}

/// How a red that [`machine_red`] gave to the machine starts.
pub const PEAK_RED: &str = "the gate ran through a memory peak";

/// Why a solo red on this PC is the machine's, if it is: the samples
/// during the run show a peak (whatever the gate printed), every failed
/// test passes on main (`passing`, asked only then), and this tip has not
/// had its one free retry yet. That retry is recorded with the pending
/// retry itself ([`crate::redgate::not_charged`]), so a restart before it
/// cannot spend it, and a second peak red on the same tip is charged.
pub fn machine_red(
    repo: &Repo,
    id: &str,
    tip: &str,
    tree: &str,
    failed: &[String],
    passing: impl FnOnce() -> Result<Vec<String>>,
) -> Result<Option<String>> {
    let Some(peak) = peak_during(&repo.project, tree)? else {
        return Ok(None);
    };
    if !failed.is_empty() && passing()?.len() < failed.len() {
        return Ok(None);
    }
    let c = db::open()?;
    let was: serde_json::Value = db::kv_get(&c, &repo.project, &crate::redgate::env_key(id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    if was["tip"] == tip && was["peak"] == true {
        return Ok(None);
    }
    Ok(Some(format!(
        "{PEAK_RED} ({peak}): the machine's, not the change's (once per submission)"
    )))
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
        // A gate from 100 s to 400 s that went from 9 GB free to 1 GB used
        // 8 GB; readings before its baseline say nothing about it.
        let m = |at: i64, f: f64| (at * 1000, Some(f));
        let (from, to) = (100_000, 400_000);
        let run = [
            m(10, 2_000.0),
            m(90, 9_000.0),
            m(150, 5_000.0),
            m(210, 1_000.0),
            m(330, 4_000.0),
        ];
        assert_eq!(drop_in(&run, from, to), Some(8_000.0));
        assert_eq!(
            drop_in(&[m(90, 3_000.0), m(150, 3_500.0)], from, 200_000),
            Some(0.0)
        );
        // No baseline at or before the start, or nothing during the run.
        assert_eq!(drop_in(&run[2..], from, to), None, "no baseline");
        assert_eq!(drop_in(&run[..2], from, to), None, "no reading during it");
        // A stalled sampler (a gap over 3 minutes) is not measured.
        assert_eq!(drop_in(&[m(90, 9_000.0), m(390, 1_000.0)], from, to), None);
        // A missing reading is skipped, not a zero.
        assert_eq!(
            drop_in(
                &[
                    m(90, 9_000.0),
                    (150_000, None),
                    m(210, 8_000.0),
                    m(330, 8_500.0)
                ],
                from,
                to
            ),
            Some(1_000.0)
        );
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
