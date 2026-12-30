//! What a local gate is told about aiq's memory wait before it, and what
//! its record keeps: the wait (`waited_ms`) and the free commit the gate
//! used (`memory_mb`), so a project can read its gates' peaks and waits
//! instead of measuring them itself.

use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::gatemem::{BASELINE_MS, Starting, drop_in};
use serde_json::{Value, json};

/// The gate's line about its wait, for its log.
pub fn line(s: &Starting) -> String {
    let mb = |v: Option<f64>| v.map_or("unknown".to_string(), |m| format!("{m:.0} MB"));
    format!(
        "aiq waited {} s for memory before this gate (free commit needed {}, free at start {})",
        s.waited_ms / 1000,
        mb(s.need_mb),
        mb(s.free_mb)
    )
}

/// The environment a gate of candidate `t` runs with (`tok` its job
/// token): what it gates, and how long aiq waited for memory before it.
pub fn gate_env(
    t: &crate::jobs::Tree,
    tok: &str,
    s: Option<&Starting>,
) -> Vec<(&'static str, String)> {
    let mut env = vec![
        ("GATE_CITED_TESTS", crate::proof::cited_env(t.cited)),
        ("AIQ_ISSUE", t.members.join(" ")),
        ("AIQ_BASE", t.main.to_string()),
        ("AIQ_TIP", t.tip.to_string()),
        ("AIQ_JOB_TOKEN", tok.to_string()),
        ("AIQ_GATE_RUN", tok.to_string()),
        ("AIQ_TREE", t.tree.to_string()),
        ("GATE_SCOPE", t.scope.word().to_string()),
    ];
    if let Some(s) = s {
        env.push(("AIQ_GATE_WAITED_MS", s.waited_ms.to_string()));
        if let Some(n) = s.need_mb {
            env.push(("AIQ_GATE_NEED_MB", format!("{n:.0}")));
        }
    }
    env
}

/// The file in a gate's run folder that says how long it waited.
pub const MEMORY_FILE: &str = "memory-wait.txt";

/// A finished local gate's event gets its wait (`waited_ms`) and the free
/// commit it used (`memory_mb`, by [`drop_in`] over its run), and its run
/// folder the line saying how long it waited ([`MEMORY_FILE`]).
pub fn mark(
    ev: &mut Value,
    s: Option<&Starting>,
    seconds: u64,
    log: &std::path::Path,
) -> Result<()> {
    let Some(s) = s else { return Ok(()) };
    ev["waited_ms"] = json!(s.waited_ms);
    let to = now_i64();
    let from = to - i64::try_from(seconds).unwrap_or(0) * 1000;
    let c = db::open()?;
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
    if let Some(d) = drop_in(&free, from, to) {
        ev["memory_mb"] = json!(d.round());
    }
    // Beside the gate's log, never in it: aiq reads a red's cause from
    // the log's own lines.
    if let Some(dir) = log.parent() {
        let _ = std::fs::write(dir.join(MEMORY_FILE), format!("{}\n", line(s)));
    }
    Ok(())
}

/// The last local gates' memory use and waits, and the spread of the
/// slowest tests over their last five runs, since `from`: what `aiq stats`
/// shows under `gates`.
pub fn recent(project: &str, from: i64) -> Result<Value> {
    let gates: Vec<crate::gate_times::Gev> = crate::gate_times::gate_events(project, from)?
        .into_iter()
        .filter(|g| g.state == "green" || g.state == "red")
        .collect();
    let runs: Vec<Value> = gates
        .iter()
        .rev()
        .take(10)
        .map(|g| {
            json!({"at_ms": g.at, "result": g.state, "seconds": g.data["seconds"],
                "waited_ms": g.data["waited_ms"], "memory_mb": g.data["memory_mb"]})
        })
        .collect();
    let most = gates
        .iter()
        .filter_map(|g| g.data["memory_mb"].as_f64())
        .reduce(f64::max);
    let tests: Vec<Value> = crate::gate_times::slow_tests(&gates)
        .into_iter()
        .take(10)
        .map(|t| json!({"test": t["test"], "runs": t["runs"], "last5_min": t["last5_min"], "last5_max": t["last5_max"]}))
        .collect();
    Ok(json!({"runs": runs, "memory_mb_max": most, "tests": tests}))
}

/// How many of the newest local gates size the headroom a gate needs.
pub const HISTORY: usize = 10;

/// The free commit (MB) a gate needs to start: the typical drop in free
/// commit during the last [`HISTORY`] finished gates on this PC, plus the
/// floor. A gate counts only when [`drop_in`] can measure it and no other
/// gate on this PC overlapped it. `None` with no such gate yet.
pub fn need_mb(floor: f64) -> Result<Option<f64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT g.started, g.ended, g.state = 'failed' FROM jobs g WHERE g.kind = 'gate' AND g.ended IS NOT NULL
             AND json_extract(g.data, '$.machine') IS NULL
             AND NOT EXISTS (SELECT 1 FROM jobs o WHERE o.kind = 'gate' AND o.id <> g.id
                 AND json_extract(o.data, '$.machine') IS NULL
                 AND o.started < g.ended AND COALESCE(o.ended, g.ended) > g.started)
             ORDER BY g.id DESC LIMIT ?1",
        )
        .db()?;
    let gates: Vec<(i64, i64, bool)> = st
        .query_map([HISTORY as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let (mut drops, mut crashed) = (Vec::new(), None);
    for (i, (from, to, red)) in gates.into_iter().enumerate() {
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
        let drop = drop_in(&free, from, to);
        let out = |(at, f): &(i64, Option<f64>)| *at > from && f.is_some_and(|f| f < floor);
        if i == 0 && red && free.iter().any(out) {
            crashed = drop;
        }
        drops.extend(drop);
    }
    Ok(needed(drops, crashed).map(|d| d + floor))
}

/// What a gate usually takes, from the `drops` in free commit during past
/// ones: their median and a quarter more, never above the largest. The
/// largest alone would do for a PC of aiq's own, but a program outside aiq that grew during one gate would
/// then set what every later gate waits for.
pub fn typical(mut drops: Vec<f64>) -> Option<f64> {
    drops.sort_by(f64::total_cmp);
    let most = *drops.last()?;
    drops.get(drops.len() / 2).map(|d| (d * 1.25).min(most))
}

/// [`typical`], but not less than the newest gate's own drop (`last`) when
/// that gate was red and ran out of commit: its retry must not start with
/// less room than what just failed for lack of it.
pub fn needed(drops: Vec<f64>, last: Option<f64>) -> Option<f64> {
    let usual = typical(drops)?;
    Some(last.map_or(usual, |l| l.max(usual)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_gate_beside_a_growing_program_does_not_set_the_need() {
        let mut drops = vec![8_000.0; 9];
        drops.push(23_000.0);
        assert_eq!(typical(drops), Some(10_000.0));
        assert_eq!(typical(vec![4_000.0]), Some(4_000.0));
        assert_eq!(typical(Vec::new()), None);
        // Until the gate that crashed at a peak has had its retry.
        let mut drops = vec![8_000.0; 9];
        drops.push(23_000.0);
        assert_eq!(needed(drops, Some(23_000.0)), Some(23_000.0));
    }
}
