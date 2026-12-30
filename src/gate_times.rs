//! Gate time: how long gates took, per day, per ship, per issue and per
//! test, read from the `gate` and `publish` events aiq already writes.
//!
//! - A real run is a `gate` event `green` or `red` (it has `seconds`); a
//!   `cached` one reused an earlier result and took no gate time.
//! - A batch run's time is shared evenly between its members, kept as a
//!   fraction until shown. A gate of main alone (no members) counts in the
//!   totals and is charged to no issue.
//! - A ship is the green (or cached) gate whose `merge` is the commit a
//!   `publish published` event names. Its gate time is every real run that
//!   held one of its issues since that issue last landed, each run's share
//!   for that issue only, so a failed batch split into two ships is not
//!   counted twice.
//! - Per-test times come from the optional `test-times.txt` (see
//!   [`crate::gate::parse_times`]); each event keeps the total, the count and
//!   the 20 slowest.

use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::measures::{DAY, median};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// How far before the window ships look for the runs that led to them.
pub const LOOKBACK: i64 = 7 * DAY;
/// How many of a run's slowest tests its event keeps.
pub const SLOWEST: usize = 20;

/// The total seconds of `times` and its [`SLOWEST`] slowest, as
/// `[[key, seconds]]`, ranked on the exact times, shown to 0.1 s.
pub fn summary(times: &[(String, f64)]) -> (f64, Value) {
    let total: f64 = times.iter().map(|(_, s)| s).sum();
    let mut v: Vec<&(String, f64)> = times.iter().collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top = v
        .into_iter()
        .take(SLOWEST)
        .map(|(k, s)| json!([k, (s * 10.0).round() / 10.0]))
        .collect();
    ((total * 1000.0).round() / 1000.0, Value::Array(top))
}

/// One `gate` event.
#[derive(Clone, Debug)]
pub struct Gev {
    pub seq: i64,
    pub at: i64,
    /// `green`, `red` or `cached`.
    pub state: String,
    pub data: Value,
}

impl Gev {
    pub fn real(&self) -> bool {
        self.state != "cached"
    }
    pub fn seconds(&self) -> f64 {
        if self.real() {
            self.data["seconds"].as_f64().unwrap_or(0.0)
        } else {
            0.0
        }
    }
    pub fn members(&self) -> Vec<String> {
        self.data["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m.as_str().map(str::to_string))
            .collect()
    }
}

/// One `publish published` event.
#[derive(Clone, Debug)]
pub struct Pub {
    pub seq: i64,
    pub at: i64,
    pub issue: String,
    pub merge: String,
}

/// The `gate` events of a project from `from`, oldest first (one read on
/// the project and time index).
pub fn gate_events(project: &str, from: i64) -> Result<Vec<Gev>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT seq, at_ms, COALESCE(to_state, ''), data FROM events
             WHERE project = ?1 AND at_ms >= ?2 AND kind = 'gate' ORDER BY seq",
        )
        .db()?;
    st.query_map(params![project, from], |r| {
        let d: String = r.get(3)?;
        Ok(Gev {
            seq: r.get(0)?,
            at: r.get(1)?,
            state: r.get(2)?,
            data: serde_json::from_str(&d).unwrap_or(Value::Null),
        })
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// The `publish published` events of a project from `from`, oldest first.
pub fn publishes(project: &str, from: i64) -> Result<Vec<Pub>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT seq, at_ms, COALESCE(issue, ''), data FROM events
             WHERE project = ?1 AND at_ms >= ?2 AND kind = 'publish' AND to_state = 'published'
             ORDER BY seq",
        )
        .db()?;
    st.query_map(params![project, from], |r| {
        let d: String = r.get(3)?;
        let d: Value = serde_json::from_str(&d).unwrap_or(Value::Null);
        Ok(Pub {
            seq: r.get(0)?,
            at: r.get(1)?,
            issue: r.get(2)?,
            merge: d["merge"].as_str().unwrap_or("").to_string(),
        })
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// When each gate job started (the event is written when it ends).
fn job_starts(project: &str, from: i64) -> Result<HashMap<i64, i64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, started FROM jobs WHERE project = ?1 AND kind = 'gate' AND started >= ?2",
        )
        .db()?;
    st.query_map(params![project, from], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<HashMap<_, _>>>()
        .db()
}

/// Per issue: (gate seconds, its share of every real run; runs; red runs).
pub fn issue_shares(gates: &[Gev]) -> BTreeMap<String, (f64, i64, i64)> {
    let mut out: BTreeMap<String, (f64, i64, i64)> = BTreeMap::new();
    for g in gates.iter().filter(|g| g.real()) {
        let m = g.members();
        for i in &m {
            let e = out.entry(i.clone()).or_default();
            e.0 += g.seconds() / m.len() as f64;
            e.1 += 1;
            e.2 += i64::from(g.state == "red");
        }
    }
    out
}

/// One ship: the gate that landed `issues`, and what gating them took.
#[derive(Debug, PartialEq)]
pub struct Ship {
    pub landed: i64,
    pub issues: Vec<String>,
    pub runs: usize,
    pub seconds: f64,
    pub red_seconds: f64,
    /// From the first run's start to the last of its issues landing (ms).
    pub lead_ms: i64,
    /// A run before the window held one of its issues.
    pub before_window: bool,
}

/// The ships whose publishes are at or after `from`. `gates` and `pubs`
/// reach back [`LOOKBACK`] further, for the runs that led to them.
pub fn ships(gates: &[Gev], pubs: &[Pub], starts: &HashMap<i64, i64>, from: i64) -> Vec<Ship> {
    // Looked up by name, so that a long history is walked once.
    let mut merged: HashMap<&str, Vec<&Gev>> = HashMap::new();
    let mut holding: HashMap<String, Vec<&Gev>> = HashMap::new();
    let mut landings: HashMap<&str, Vec<i64>> = HashMap::new();
    for g in gates {
        if let Some(m) = g.data["merge"].as_str().filter(|_| g.state != "red") {
            merged.entry(m).or_default().push(g);
        }
        for m in g.members().into_iter().filter(|_| g.real()) {
            holding.entry(m).or_default().push(g);
        }
    }
    for p in pubs {
        landings.entry(&p.issue).or_default().push(p.seq);
    }
    let mut by_gate: BTreeMap<i64, (&Gev, Vec<&Pub>)> = BTreeMap::new();
    for p in pubs.iter().filter(|p| p.at >= from && !p.merge.is_empty()) {
        let of = merged.get(p.merge.as_str());
        if let Some(g) = of.and_then(|v| v.iter().rev().find(|g| g.seq < p.seq)) {
            by_gate.entry(g.seq).or_insert((g, vec![])).1.push(p);
        }
    }
    let mut out = Vec::new();
    for (seq, (g, landed)) in by_gate {
        let members = g.members();
        let mut runs: BTreeSet<i64> = BTreeSet::new();
        let (mut secs, mut red, mut first) = (0.0, 0.0, i64::MAX);
        for m in &members {
            let since = landings
                .get(m.as_str())
                .and_then(|v| v.iter().copied().filter(|s| *s < seq).max())
                .unwrap_or(i64::MIN);
            for r in holding
                .get(m)
                .into_iter()
                .flatten()
                .filter(|r| r.seq > since && r.seq <= seq)
            {
                let share = r.seconds() / r.members().len().max(1) as f64;
                secs += share;
                if r.state == "red" {
                    red += share;
                }
                runs.insert(r.seq);
                let start = r.data["job"]
                    .as_i64()
                    .and_then(|j| starts.get(&j).copied())
                    .unwrap_or(r.at - (r.seconds() * 1000.0) as i64);
                first = first.min(start);
            }
        }
        let last = landed.iter().map(|p| p.at).max().unwrap_or(g.at);
        out.push(Ship {
            landed: last,
            issues: members,
            runs: runs.len(),
            seconds: secs,
            red_seconds: red,
            lead_ms: if first == i64::MAX {
                0
            } else {
                (last - first).max(0)
            },
            before_window: first < from,
        });
    }
    out
}

/// One row per UTC day from `from` to `now`, quiet days included.
pub fn days(gates: &[Gev], pubs: &[Pub], from: i64, now: i64) -> Vec<Value> {
    buckets(gates, pubs, from, now, DAY)
}

/// Gate time in buckets of `size` ms (UTC-aligned: whole days, or hours
/// for a chart of the last day, which would be one bar in days).
pub fn buckets(gates: &[Gev], pubs: &[Pub], from: i64, now: i64, size: i64) -> Vec<Value> {
    let mut out = Vec::new();
    let mut d = from / size * size;
    while d <= now {
        let (a, b) = (d.max(from), (d + size).min(now + 1));
        let mut v = span_stats(gates, pubs, a, b);
        v["day_ms"] = json!(d);
        v["partial"] = json!(a > d || b < d + size);
        out.push(v);
        d += size;
    }
    out
}

/// Gate time over each bucket of `edges` (the Over time chart).
pub fn over(gates: &[Gev], pubs: &[Pub], edges: &[i64]) -> Vec<Value> {
    let last = edges.len().saturating_sub(2);
    edges
        .windows(2)
        .enumerate()
        .map(|(i, w)| span_stats(gates, pubs, w[0], w[1] + i64::from(i == last)))
        .collect()
}

/// Runs, gate and red minutes, landings and medians in `a..b`.
fn span_stats(gates: &[Gev], pubs: &[Pub], a: i64, b: i64) -> Value {
    let mine: Vec<&Gev> = gates.iter().filter(|g| g.at >= a && g.at < b).collect();
    let real: Vec<&&Gev> = mine.iter().filter(|g| g.real()).collect();
    // An empty f64 sum is -0.0, which the page would print as "-0.0".
    let secs: f64 = real.iter().map(|g| g.seconds()).sum::<f64>() + 0.0;
    let red: f64 = real
        .iter()
        .filter(|g| g.state == "red")
        .map(|g| g.seconds())
        .sum::<f64>()
        + 0.0;
    let landed = pubs.iter().filter(|p| p.at >= a && p.at < b).count();
    let med = median(real.iter().map(|g| g.seconds() as i64).collect());
    json!({
        "runs": real.len(), "cached": mine.len() - real.len(),
        "minutes": secs / 60.0, "red_minutes": red / 60.0, "landed": landed,
        "per_landed": (landed > 0).then_some(secs / 60.0 / landed as f64),
        "median_minutes": med.map(|s| s as f64 / 60.0),
    })
}

/// Red gate time by the cause recorded on the event (`unknown` when an
/// older event has none): (cause, runs, seconds), most time first.
pub fn red_causes(gates: &[Gev]) -> Vec<(String, i64, f64)> {
    let mut m: BTreeMap<String, (i64, f64)> = BTreeMap::new();
    for g in gates.iter().filter(|g| g.state == "red") {
        let e = m
            .entry(g.data["class"].as_str().unwrap_or("unknown").to_string())
            .or_default();
        e.0 += 1;
        e.1 += g.seconds();
    }
    let mut v: Vec<(String, i64, f64)> = m.into_iter().map(|(k, (n, s))| (k, n, s)).collect();
    v.sort_by(|a, b| b.2.total_cmp(&a.2));
    v
}

/// The slowest tests seen in runs' top lists: key, median, latest, runs
/// seen, and the change from the oldest third of those runs to the newest.
pub fn slow_tests(gates: &[Gev]) -> Vec<Value> {
    let mut seen: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for g in gates.iter().filter(|g| g.real()) {
        for t in g.data["slowest"].as_array().into_iter().flatten() {
            if let (Some(k), Some(s)) = (t[0].as_str(), t[1].as_f64()) {
                seen.entry(k.to_string()).or_default().push(s);
            }
        }
    }
    let med = |v: &[f64]| -> f64 {
        let mut v = v.to_vec();
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    };
    let mut rows: Vec<(f64, Value)> = seen
        .into_iter()
        .map(|(k, v)| {
            let third = v.len() / 3;
            let change = (v.len() >= 3).then(|| {
                let (old, new) = (med(&v[..third]), med(&v[v.len() - third..]));
                ((new - old) * 10.0).round() / 10.0
            });
            let m = med(&v);
            // The spread over its last five runs seen.
            let last5 = &v[v.len().saturating_sub(5)..];
            let lo = last5.iter().copied().reduce(f64::min);
            let hi = last5.iter().copied().reduce(f64::max);
            (
                m,
                json!({"test": k, "median": m, "latest": v.last(), "runs": v.len(), "change": change,
                    "last5_min": lo, "last5_max": hi}),
            )
        })
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    rows.into_iter().take(30).map(|(_, v)| v).collect()
}

/// Gate runs, their durations, and flaky tests: a test that failed on a
/// tree that later passed on the same tree, or in the same gate's rerun.
pub fn gates(project: &str, from: i64) -> Result<Value> {
    let runs = gate_events(project, from)?;
    let mut flaky: BTreeMap<String, i64> = BTreeMap::new();
    // Newest first, remembering the trees that passed later on.
    let mut green: BTreeSet<String> = BTreeSet::new();
    for g in runs.iter().rev().filter(|g| g.real()) {
        let tree = g.data["tree"].as_str().unwrap_or("").to_string();
        // Failed and passed again inside one gate (crate::jobs' rerun).
        for t in crate::jobs::cleared(Some(&g.data["rerun"])) {
            *flaky.entry(t).or_default() += 1;
        }
        if g.state == "green" {
            green.insert(tree);
        } else if !tree.is_empty() && green.contains(&tree) {
            let again = crate::jobs::cleared(Some(&g.data["rerun"]));
            for t in g.data["failed"].as_array().into_iter().flatten() {
                if again.iter().any(|a| t == a.as_str()) {
                    continue;
                }
                *flaky
                    .entry(t.as_str().unwrap_or("?").to_string())
                    .or_default() += 1;
            }
        }
    }
    let secs: Vec<i64> = runs
        .iter()
        .filter(|g| g.real())
        .filter_map(|g| g.data["seconds"].as_i64())
        .collect();
    Ok(json!({
        "runs": runs.iter().rev().take(50).map(|g| json!({"at_ms": g.at, "result": g.state,
            "green": g.state != "red", "cached": !g.real(), "seconds": g.data["seconds"],
            "members": g.data["members"], "failed": g.data["failed"]})).collect::<Vec<_>>(),
        "median_seconds": median(secs.clone()), "count": secs.len(),
        "flaky": flaky.into_iter().map(|(t, n)| json!({"test": t, "times": n})).collect::<Vec<_>>(),
    }))
}

/// Tests known to be flaky in the last 30 days (see [`gates`]).
pub fn flaky_tests(project: &str) -> Result<Vec<String>> {
    let g = gates(project, now_i64() - 30 * DAY)?;
    Ok(g["flaky"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["test"].as_str().map(str::to_string))
        .collect())
}

/// Everything the Gate page shows about gate time over `from..now`.
/// The Gate page's numbers over `from..now`; `now` is the page's own, so
/// its chart and cards end at the same moment.
pub fn report(project: &str, from: i64, now: i64) -> Result<Value> {
    let all = gate_events(project, from - LOOKBACK)?;
    let pubs = publishes(project, from - LOOKBACK)?;
    let starts = job_starts(project, from - LOOKBACK - DAY)?;
    let win: Vec<Gev> = all.iter().filter(|g| g.at >= from).cloned().collect();
    let landed: Vec<Pub> = pubs.iter().filter(|p| p.at >= from).cloned().collect();
    let real: Vec<&Gev> = win.iter().filter(|g| g.real()).collect();
    let secs: f64 = real.iter().map(|g| g.seconds()).sum();
    let red: f64 = real
        .iter()
        .filter(|g| g.state == "red")
        .map(|g| g.seconds())
        .sum();
    let timed: Vec<&&Gev> = real
        .iter()
        .filter(|g| g.data["tests_timed"].as_i64().unwrap_or(0) > 0)
        .collect();
    let step = crate::chart::step_for(now - from);
    let edges = crate::chart::edges(from, now, step);
    let mut ships = ships(&all, &pubs, &starts, from);
    ships.reverse();
    ships.truncate(50);
    let mut issues: Vec<(String, (f64, i64, i64))> = issue_shares(&win).into_iter().collect();
    issues.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    issues.truncate(50);
    Ok(json!({
        "seconds": secs, "runs": real.len(), "cached": win.len() - real.len(),
        "landed": landed.len(),
        "per_landed_minutes": (!landed.is_empty()).then_some(secs / 60.0 / landed.len() as f64),
        "red_share": (secs > 0.0).then_some(red * 100.0 / secs),
        "red_causes": red_causes(&win).into_iter()
            .map(|(c, n, s)| json!({"cause": c, "runs": n, "minutes": s / 60.0})).collect::<Vec<_>>(),
        "days": days(&win, &landed, from, now),
        "chart_step_ms": step,
        "chart_edges": edges,
        "chart": over(&win, &landed, &edges),
        "ships": ships.iter().map(|s| json!({"landed_ms": s.landed, "issues": s.issues,
            "runs": s.runs, "minutes": s.seconds / 60.0, "red_minutes": s.red_seconds / 60.0,
            "lead_ms": s.lead_ms, "before_window": s.before_window})).collect::<Vec<_>>(),
        "issues": issues.iter().map(|(i, (s, n, r))| json!({"issue": i, "minutes": s / 60.0,
            "runs": n, "reds": r, "landed": landed.iter().any(|p| p.issue == *i)})).collect::<Vec<_>>(),
        "timed_runs": timed.len(),
        "test_seconds": timed.iter().map(|g| g.data["test_seconds"].as_f64().unwrap_or(0.0)).sum::<f64>(),
        "slow_tests": slow_tests(&win),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(seq: i64, state: &str, members: &[&str], secs: i64, merge: &str) -> Gev {
        Gev {
            seq,
            at: seq * 60_000,
            state: state.into(),
            data: if state == "cached" {
                json!({"members": members, "merge": merge})
            } else {
                json!({"members": members, "seconds": secs, "merge": merge, "job": seq})
            },
        }
    }

    fn p(seq: i64, issue: &str, merge: &str) -> Pub {
        Pub {
            seq,
            at: seq * 60_000,
            issue: issue.into(),
            merge: merge.into(),
        }
    }

    #[test]
    fn a_failed_batch_is_shared_between_the_ships_split_out_of_it() {
        // A+B red for 10 minutes, then each green alone for 2 and landed:
        // 7 minutes each, 14 in all, as the gates really took.
        let gates = [
            g(1, "red", &["A", "B"], 600, "m0"),
            g(2, "green", &["A"], 120, "mA"),
            g(4, "green", &["B"], 120, "mB"),
        ];
        let pubs = [p(3, "A", "mA"), p(5, "B", "mB")];
        let s = ships(&gates, &pubs, &HashMap::new(), 0);
        assert_eq!(s.len(), 2);
        for x in &s {
            assert_eq!(x.runs, 2);
            assert!((x.seconds - 420.0).abs() < 1e-9, "{x:?}");
            assert!((x.red_seconds - 300.0).abs() < 1e-9);
        }
        let total: f64 = s.iter().map(|x| x.seconds).sum();
        assert!((total - 840.0).abs() < 1e-9);
    }

    #[test]
    fn a_batch_that_lands_together_is_one_ship_and_a_cache_hit_adds_no_time() {
        let gates = [
            g(1, "red", &["A", "B"], 600, "m0"),
            g(2, "green", &["A", "B"], 300, "mB"),
            g(3, "cached", &["A", "B"], 0, "mB"),
        ];
        // Each member gets its own publish; the batch queues the last merge.
        let pubs = [p(4, "A", "mA"), p(5, "B", "mB")];
        let s = ships(&gates, &pubs, &HashMap::new(), 0);
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(s[0].issues, vec!["A", "B"]);
        assert_eq!(s[0].runs, 2);
        assert!((s[0].seconds - 900.0).abs() < 1e-9);
        // A publish no gate names is left out, not guessed.
        let s = ships(&gates, &[p(6, "C", "mC")], &HashMap::new(), 0);
        assert!(s.is_empty());
    }

    #[test]
    fn runs_before_an_issues_last_landing_and_outside_the_window_are_marked() {
        let gates = [
            g(1, "green", &["A"], 100, "m1"),
            g(3, "red", &["A"], 50, "m2"),
            g(4, "green", &["A"], 60, "m3"),
        ];
        let pubs = [p(2, "A", "m1"), p(5, "A", "m3")];
        let mut starts = HashMap::new();
        starts.insert(3, 3 * 60_000 - 50_000);
        let s = ships(&gates, &pubs, &starts, 5 * 60_000);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].runs, 2, "the earlier landing's run is not counted");
        assert!((s[0].seconds - 110.0).abs() < 1e-9);
        assert_eq!(s[0].lead_ms, 2 * 60_000 + 50_000);
        assert!(s[0].before_window);
    }

    #[test]
    fn days_cover_quiet_days_and_mark_the_partial_ones() {
        let gates = [g(1, "red", &["A"], 60, "m")];
        let d = days(&gates, &[], DAY / 2, 2 * DAY + 5);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0]["partial"], true);
        assert_eq!(d[1]["partial"], false);
        assert_eq!(d[1]["runs"], 0);
        assert!(d[1]["per_landed"].is_null() && d[1]["median_minutes"].is_null());
        // A quiet day reads 0, not "-0.0".
        assert!(d[1]["minutes"].as_f64().is_some_and(f64::is_sign_positive));
        assert_eq!(d[2]["partial"], true);
        let d = days(&gates, &[p(2, "A", "m")], 0, DAY - 1);
        assert_eq!(d[0]["red_minutes"], 1.0);
        assert_eq!(d[0]["per_landed"], 1.0);
    }

    #[test]
    fn shares_keep_fractions_and_main_gates_are_nobodys() {
        let s = issue_shares(&[
            g(1, "green", &["A", "B"], 5, "m"),
            g(2, "red", &[], 30, "x"),
        ]);
        assert_eq!(s.len(), 2);
        assert!((s["A"].0 - 2.5).abs() < 1e-9);
    }

    #[test]
    fn summary_ranks_before_rounding_and_keeps_twenty() {
        let times: Vec<(String, f64)> = (0..25)
            .map(|i| (format!("T{i}"), f64::from(i) + 0.04))
            .collect();
        let (total, top) = summary(&times);
        assert!((total - 301.0).abs() < 1e-6);
        assert_eq!(top.as_array().unwrap().len(), SLOWEST);
        assert_eq!(top[0], json!(["T24", 24.0]));
        let mut gates = vec![];
        for (n, s) in [1.0, 2.0, 9.0].iter().enumerate() {
            let mut e = g(n as i64, "green", &["A"], 10, "m");
            e.data["slowest"] = json!([["Slow", s]]);
            gates.push(e);
        }
        let t = slow_tests(&gates);
        assert_eq!(t[0]["runs"], 3);
        assert_eq!(t[0]["change"], 8.0);
        assert_eq!(
            (&t[0]["last5_min"], &t[0]["last5_max"]),
            (&json!(1.0), &json!(9.0))
        );
    }
}
