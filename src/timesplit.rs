//! Where the time went for issues published in a window (the Builders
//! page): building, waiting for review, review, waiting for the gate, gate
//! and rework, as clock time per item added over the items, so items that
//! overlap count once each (item-hours, not machine hours). Each phase also
//! says how much of it one of the item's own jobs was running (a build, its
//! review, its gate) and how much was other elapsed time: in one week of a
//! project's run, 545 hours of "rework" held 55 hours of jobs; the rest
//! was waiting for a slot or for the owner (2026-12-15).

use crate::db::{self, Db};
use crate::error::Result;
use crate::measures::events;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

type Event = (i64, String, Value);

/// The phases in the order they are shown.
const PHASES: [&str; 6] = [
    "building",
    "wait review",
    "review",
    "wait gate",
    "gate",
    "rework",
];

/// Events by the issues they are about, oldest first.
type ByName<'a> = HashMap<String, Vec<&'a Event>>;

fn by_name(events: &[Event], names: impl Fn(&Event) -> Vec<String>) -> ByName<'_> {
    let mut out: ByName = HashMap::new();
    for e in events {
        for n in names(e) {
            out.entry(n).or_default().push(e);
        }
    }
    out
}

/// Where the time went for issues published since `from` (ms): each part
/// has `ms` and `pct` as before, plus `job_ms` (one of the item's jobs was
/// running) and `other_ms` (the rest of `ms`).
pub fn time_split(project: &str, from: i64) -> Result<Value> {
    let pubs = events(project, "publish", "published", from)?;
    let started = events(project, "build", "started", 0)?;
    let submitted = events(project, "build", "submitted", 0)?;
    let refused = events(project, "integrate", "refused", 0)?;
    let vstart = events(project, "verify", "started", 0)?;
    let vpass = events(project, "verify", "passed", 0)?;
    let gates = events(project, "gate", "", 0)?;
    let jobs = job_runs(project)?;
    // Each issue's own events, so that a long history is walked once.
    let own = |e: &Event| vec![e.1.clone()];
    let parent = |e: &Event| {
        let p = e.2["parent"].as_str().map(str::to_string);
        p.into_iter().collect()
    };
    let (started, submitted) = (by_name(&started, own), by_name(&submitted, own));
    let refused = by_name(&refused, own);
    let (vstart, vpass) = (by_name(&vstart, parent), by_name(&vpass, parent));
    let gates = by_name(&gates, |e| {
        let m = e.2["members"].as_array().into_iter().flatten();
        m.filter_map(|x| x.as_str().map(str::to_string)).collect()
    });
    let mut sum: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    let mut items = 0;
    for (at, id, _) in &pubs {
        let first = |v: &ByName| v.get(id).and_then(|v| v.iter().map(|e| e.0).min());
        let last = |v: &ByName| {
            let v = v.get(id)?;
            v.iter().map(|e| e.0).filter(|t| t <= at).max()
        };
        let Some(b0) = first(&started) else {
            continue;
        };
        let Some(sub) = last(&submitted) else {
            continue;
        };
        let first_refusal = first(&refused);
        let vs = last(&vstart).filter(|v| *v >= sub);
        let vp = last(&vpass).filter(|v| *v >= sub);
        let mine_gates: Vec<&Event> = gates
            .get(id)
            .into_iter()
            .flatten()
            .copied()
            .filter(|e| e.0 <= *at)
            .collect();
        let g = mine_gates.iter().max_by_key(|e| e.0);
        let gate_ms = g.and_then(|e| e.2["seconds"].as_i64()).unwrap_or(0) * 1000;
        let gate_end = g.map_or(*at, |e| e.0);
        let rework = first_refusal.map_or(0, |r| (sub - r).max(0));
        items += 1;
        // The item's own job runs: its builds, its reviews, its gates.
        let mut runs: Vec<(i64, i64)> = jobs.get(id.as_str()).cloned().unwrap_or_default();
        runs.extend(mine_gates.iter().map(|e| {
            let s = e.2["seconds"].as_i64().unwrap_or(0) * 1000;
            (e.0 - s, e.0)
        }));
        let review_end = vp.unwrap_or(sub);
        let review_start = vs.unwrap_or(sub);
        let windows: [(&str, i64, i64); 6] = [
            ("building", b0, sub - rework),
            ("rework", sub - rework, sub),
            ("wait review", sub, vs.unwrap_or(sub)),
            ("review", review_start, review_end),
            ("wait gate", review_end, gate_end - gate_ms),
            ("gate", gate_end - gate_ms, gate_end),
        ];
        for (name, lo, hi) in windows {
            let ms = (hi - lo).max(0);
            let e = sum.entry(name).or_default();
            e.0 += ms;
            e.1 += covered(&runs, lo, hi).min(ms);
        }
    }
    let total: i64 = sum.values().map(|v| v.0).sum();
    let parts: Vec<Value> = PHASES
        .iter()
        .map(|k| {
            let (ms, job) = sum.get(k).copied().unwrap_or((0, 0));
            json!({"name": k, "ms": ms, "job_ms": job, "other_ms": ms - job,
                "pct": if total > 0 { ms * 100 / total } else { 0 }})
        })
        .collect();
    Ok(json!({"items": items, "parts": parts}))
}

/// Each issue's build and review job runs (start, end), an unfinished one
/// up to now. A review is its parent's.
fn job_runs(project: &str) -> Result<BTreeMap<String, Vec<(i64, i64)>>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT kind, COALESCE(issue, ''), started, ended, data FROM jobs
             WHERE project = ?1 AND kind IN ('build', 'verify')",
        )
        .db()?;
    let now = crate::events::now_i64();
    let mut out: BTreeMap<String, Vec<(i64, i64)>> = BTreeMap::new();
    let rows = st
        .query_map(params![project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .db()?;
    for row in rows {
        let (kind, issue, s, e, data) = row.db()?;
        let owner = if kind == "verify" {
            let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            d["parent"].as_str().map_or(issue, str::to_string)
        } else {
            issue
        };
        out.entry(owner).or_default().push((s, e.unwrap_or(now)));
    }
    Ok(out)
}

/// How long `runs` (which may overlap) cover of `lo..hi`.
fn covered(runs: &[(i64, i64)], lo: i64, hi: i64) -> i64 {
    let mut iv: Vec<(i64, i64)> = runs
        .iter()
        .map(|&(a, b)| (a.max(lo), b.min(hi)))
        .filter(|(a, b)| b > a)
        .collect();
    iv.sort_unstable();
    let mut total = 0;
    let mut cur: Option<(i64, i64)> = None;
    for (a, b) in iv {
        match cur {
            Some((ca, cb)) if a <= cb => cur = Some((ca, cb.max(b))),
            Some((ca, cb)) => {
                total += cb - ca;
                cur = Some((a, b));
            }
            None => cur = Some((a, b)),
        }
    }
    total + cur.map_or(0, |(a, b)| b - a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_runs_count_once_and_only_inside_the_window() {
        assert_eq!(covered(&[], 0, 10), 0);
        assert_eq!(covered(&[(0, 4), (2, 6)], 0, 10), 6);
        assert_eq!(covered(&[(-5, 3), (8, 20)], 0, 10), 5);
        assert_eq!(covered(&[(1, 2), (4, 5)], 0, 10), 2);
        assert_eq!(covered(&[(1, 9)], 3, 3), 0);
    }
}
