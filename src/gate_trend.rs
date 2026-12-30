//! What the gates' recorded steps ([`crate::gate_steps`]) say: the last
//! runs to draw, and which step got slower since when.
//!
//! Only runs that can be compared count for the second: green, every test
//! run (`full`), every step paired with a time, no rerun of failed tests, and on the PC that ran the newest such gate.

use crate::error::Result;
use crate::gate_times::{Gev, gate_events};
use crate::measures::DAY;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Runs the Gate page can draw.
const RUNS: usize = 20;
/// A step's last gates, and the least before them, a comparison needs.
const NOW: usize = 5;
const BEFORE: usize = 7;
/// Of its last gates, those a step must have run in.
const ENOUGH: usize = 3;
/// How much slower a step must be: seconds, and as a ratio, both of its
/// own time and against how the other steps grew.
const SLOWER_S: f64 = 120.0;
const SLOWER: f64 = 1.25;
/// Shorter steps say little about how loaded the PC was.
const TYPICAL_S: f64 = 30.0;

/// The newest runs with steps, newest first, as the page draws them.
pub fn runs(gates: &[Gev]) -> Vec<Value> {
    gates
        .iter()
        .rev()
        .filter(|g| matches!(g.state.as_str(), "green" | "red") && g.data["steps"].is_array())
        .take(RUNS)
        .map(|g| {
            let mut v = json!({"at_ms": g.at, "result": g.state});
            for k in [
                "members",
                "seconds",
                "gate_seconds",
                "waited_ms",
                "holdout_seconds",
                "scope",
                "machine",
                "steps",
                "steps_open",
                "steps_exact",
                "steps_placed",
            ] {
                v[k] = g.data[k].clone();
            }
            if v["steps_placed"].is_null() {
                v["steps_placed"] = json!(placed(g));
            }
            v
        })
        .collect()
}

/// How the run's steps were placed. aiq 1.2 kept only `steps_exact`, which
/// one late line made false. Its starts hold when each step starts no
/// earlier than the one it came after ended and ends within the gate.
fn placed(g: &Gev) -> &str {
    if let Some(p) = g.data["steps_placed"].as_str() {
        return p;
    }
    if g.data["steps_exact"] == true {
        return "measured";
    }
    let wall = g.data["gate_seconds"].as_f64().unwrap_or(0.0);
    let near = crate::gate_steps::near(wall);
    let mut ends: BTreeMap<&str, f64> = BTreeMap::new();
    for s in g.data["steps"].as_array().into_iter().flatten() {
        let (Some(name), Some(start), Some(took)) = (
            s["name"].as_str(),
            s["start"].as_f64(),
            s["seconds"].as_f64(),
        ) else {
            return "none";
        };
        let after = s["after"].as_str().and_then(|a| ends.get(a));
        if start + near < after.copied().unwrap_or(0.0) || start + took > wall + near {
            return "none";
        }
        ends.insert(name, start + took);
    }
    "measured"
}

fn comparable(g: &Gev) -> bool {
    g.state == "green"
        && g.data["scope"] == "full"
        && placed(g) != "none"
        && g.data["steps_open"].as_array().is_some_and(Vec::is_empty)
        && g.data["rerun"].is_null()
}

fn median(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// One step's time in one run.
struct Seen<'a> {
    run: &'a Gev,
    seconds: f64,
}

/// The first run from which on it stayed above `level`, one run in five
/// aside.
fn first_above<'a>(seen: &[Seen<'a>], level: f64) -> Option<&'a Gev> {
    (0..seen.len())
        .find(|&i| {
            let rest = &seen[i..];
            let above = rest.iter().filter(|s| s.seconds > level).count();
            seen[i].seconds > level && above * 5 >= rest.len() * 4
        })
        .map(|i| seen[i].run)
}

/// Every step of the comparable runs: its time in the last [`NOW`] runs
/// and in the 7 days before them, whether it got slower, the first run at
/// the new level, and in how many runs it was the last to finish.
pub fn trend(gates: &[Gev]) -> Value {
    let all: Vec<&Gev> = gates.iter().filter(|g| comparable(g)).collect();
    let machine = all
        .last()
        .map_or(Value::Null, |g| g.data["machine"].clone());
    let all: Vec<&Gev> = all
        .into_iter()
        .filter(|g| g.data["machine"] == machine)
        .collect();
    let mut by: BTreeMap<String, Vec<Seen>> = BTreeMap::new();
    let mut last: BTreeMap<String, usize> = BTreeMap::new();
    for g in &all {
        let steps = g.data["steps"].as_array().map_or(&[][..], Vec::as_slice);
        for s in steps {
            if let (Some(n), Some(t)) = (s["name"].as_str(), s["seconds"].as_f64()) {
                by.entry(n.to_string())
                    .or_default()
                    .push(Seen { run: g, seconds: t });
            }
        }
        if let Some(n) = steps.last().and_then(|s| s["name"].as_str()) {
            *last.entry(n.to_string()).or_default() += 1;
        }
    }
    // (name, the week before, now, seen in the compared runs)
    let mut rows: Vec<(String, Option<f64>, f64, Vec<Seen>)> = Vec::new();
    // The same gates for every step: one that is not in them any more has
    // no time now.
    let newest = all.get(all.len().saturating_sub(NOW)).map_or(0, |g| g.at);
    for (name, seen) in by {
        let cut = seen.partition_point(|s| s.run.at < newest);
        if cut == seen.len() {
            continue;
        }
        let since = newest - 7 * DAY;
        let start = seen.iter().position(|s| s.run.at >= since).unwrap_or(cut);
        let secs = |v: &[Seen]| v.iter().map(|s| s.seconds).collect::<Vec<f64>>();
        let before = (cut.saturating_sub(start) >= BEFORE && seen.len() - cut >= ENOUGH)
            .then(|| median(&secs(&seen[start..cut])));
        let now = median(&secs(&seen[cut..]));
        let seen = seen.into_iter().skip(start).collect();
        rows.push((name, before, now, seen));
    }
    let growth: BTreeMap<String, f64> = rows
        .iter()
        .filter_map(|(name, b, n, _)| Some((name.clone(), n / b.filter(|b| *b >= TYPICAL_S)?)))
        .collect();
    // A step is held against the others only: its own jump would hide it
    // in a gate of few steps.
    let typical = |step: &str| {
        let mut v: Vec<f64> = growth
            .iter()
            .filter(|(n, _)| n.as_str() != step)
            .map(|(_, r)| *r)
            .collect();
        v.sort_by(f64::total_cmp);
        v.get(v.len().saturating_sub(1) / 2).copied().unwrap_or(1.0)
    };
    rows.sort_by(|a, b| b.2.total_cmp(&a.2));
    let steps: Vec<Value> = rows
        .iter()
        .map(|(name, before, now, seen)| {
            let slower = before.is_some_and(|b| {
                now - b >= SLOWER_S && *now >= b * SLOWER && *now >= b * typical(name) * SLOWER
            });
            let first = before.filter(|_| slower).and_then(|b| {
                let level = (b + now) / 2.0;
                // It came and went: the first of the last gates above it.
                first_above(seen, level).or_else(|| {
                    let late = seen.iter().filter(|s| s.run.at >= newest);
                    late.clone().find(|s| s.seconds > level).map(|s| s.run)
                })
            });
            json!({"step": name, "before": before, "now": now, "runs": seen.len(),
                "slower": slower, "last_to_finish": last.get(name).copied().unwrap_or(0),
                "first": first.map(|g| json!({"at_ms": g.at, "members": g.data["members"]}))})
        })
        .collect();
    // The three longest steps over time, for the chart.
    let lines: Vec<Value> = rows
        .iter()
        .take(3)
        .map(|(name, _, _, seen)| {
            json!({"step": name, "points": seen.iter()
                .map(|s| json!([s.run.at, s.seconds, s.run.data["members"]])).collect::<Vec<_>>()})
        })
        .collect();
    json!({"runs": all.len(), "need": NOW + BEFORE, "machine": machine, "steps": steps, "lines": lines})
}

/// The gate time `days` (crate::gate_times) with the minutes each day's
/// gates waited for memory: null on a day no gate recorded a wait.
pub fn with_waits(days: &[Value], gates: &[Gev]) -> Vec<Value> {
    days.iter()
        .map(|d| {
            let a = d["day_ms"].as_i64().unwrap_or(0);
            let waits: Vec<i64> = gates
                .iter()
                .filter(|g| g.at >= a && g.at < a + DAY)
                .filter_map(|g| g.data["waited_ms"].as_i64())
                .collect();
            let mut d = d.clone();
            d["wait_minutes"] = if waits.is_empty() {
                Value::Null
            } else {
                json!(waits.iter().sum::<i64>() as f64 / 60_000.0)
            };
            d
        })
        .collect()
}

/// The steps' trend of `project` as of `now`, for `aiq stats`: the same
/// whatever window the numbers beside it cover.
pub fn of(project: &str, now: i64) -> Result<Value> {
    let mut gates = gate_events(project, now - 14 * DAY)?;
    crate::gate_past::fill(project, &mut gates, now - 14 * DAY);
    let mut t = trend(&gates);
    if let Some(o) = t.as_object_mut() {
        o.remove("lines");
    }
    Ok(t)
}

/// What the Gate page draws beside its cards and tables.
pub fn view(project: &str, from: i64, now: i64, budget_minutes: u64) -> Result<Value> {
    let mut gates = gate_events(project, (now - 14 * DAY).min(from))?;
    crate::gate_past::fill(project, &mut gates, now - 14 * DAY);
    let days: Vec<Gev> = gates.iter().filter(|g| g.at >= from).cloned().collect();
    let pubs = crate::gate_times::publishes(project, from)?;
    Ok(json!({
        "runs": runs(&gates),
        "budget_minutes": (budget_minutes > 0).then_some(budget_minutes),
        "trend": trend(&gates.iter().filter(|g| g.at >= now - 14 * DAY).cloned().collect::<Vec<_>>()),
        "days": with_waits(&crate::gate_times::days(&days, &pubs, from, now), &days),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;

    fn gate(n: i64, steps: &[(&str, f64)]) -> Gev {
        Gev {
            seq: n,
            at: n * HOUR,
            state: "green".into(),
            data: json!({"members": [format!("APP-1-{n:02}")], "scope": "full",
                "steps_exact": true, "steps_open": [],
                "steps": steps.iter().map(|(k, s)| json!({"name": k, "seconds": s})).collect::<Vec<_>>()}),
        }
    }

    fn row<'a>(t: &'a Value, step: &str) -> &'a Value {
        t["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["step"] == step)
            .unwrap()
    }

    #[test]
    fn a_step_that_jumps_is_named_with_the_first_gate_at_its_new_level() {
        let mut g: Vec<Gev> = (0..10)
            .map(|n| gate(n, &[("Lint", 60.0), ("Unit", 600.0)]))
            .collect();
        // One quick run after the jump does not move the first gate.
        for (n, s) in [2000.0, 1990.0, 700.0, 2010.0, 2005.0, 1995.0]
            .iter()
            .enumerate()
        {
            g.push(gate(10 + n as i64, &[("Lint", 62.0), ("Unit", *s)]));
        }
        let t = trend(&g);
        let u = row(&t, "Unit");
        assert_eq!(u["slower"], true, "{t}");
        assert_eq!(u["first"]["members"], json!(["APP-1-10"]), "{t}");
        assert_eq!(u["last_to_finish"], 16);
        assert_eq!(row(&t, "Lint")["slower"], false);
        assert_eq!(t["lines"][0]["step"], "Unit");
    }

    #[test]
    fn a_loaded_pc_and_too_few_runs_flag_nothing() {
        let all = |n: i64, f: f64| gate(n, &[("Lint", 200.0 * f), ("Unit", 900.0 * f)]);
        let mut g: Vec<Gev> = (0..8).map(|n| all(n, 1.0)).collect();
        g.extend((8..13).map(|n| all(n, 1.8)));
        let t = trend(&g);
        assert_eq!(row(&t, "Unit")["slower"], false, "{t}");
        // Four runs before the last five are not enough to compare with.
        let mut g: Vec<Gev> = (0..4).map(|n| gate(n, &[("Unit", 100.0)])).collect();
        g.extend((4..9).map(|n| gate(n, &[("Unit", 900.0)])));
        let t = trend(&g);
        assert!(row(&t, "Unit")["before"].is_null(), "{t}");
        assert_eq!(row(&t, "Unit")["slower"], false);
    }

    #[test]
    fn a_step_the_last_gates_no_longer_run_is_not_slower() {
        let mut g: Vec<Gev> = (0..8)
            .map(|n| gate(n, &[("Unit", 600.0), ("Old", 300.0)]))
            .collect();
        g.extend((8..13).map(|n| gate(n, &[("Unit", 600.0), ("Old", 1500.0)])));
        assert_eq!(row(&trend(&g), "Old")["slower"], true);
        g.extend((13..18).map(|n| gate(n, &[("Unit", 600.0)])));
        let t = trend(&g);
        let steps = t["steps"].as_array().unwrap();
        assert!(steps.iter().all(|s| s["step"] != "Old"), "{t}");
    }

    #[test]
    fn a_slowdown_that_eased_again_still_names_where_it_began() {
        let mut g: Vec<Gev> = (0..8).map(|n| gate(n, &[("Unit", 100.0)])).collect();
        for (n, s) in [300.0, 300.0, 300.0, 100.0, 100.0].iter().enumerate() {
            g.push(gate(8 + n as i64, &[("Unit", *s)]));
        }
        let t = trend(&g);
        assert_eq!(row(&t, "Unit")["slower"], true, "{t}");
        assert_eq!(row(&t, "Unit")["first"]["members"], json!(["APP-1-08"]));
    }

    #[test]
    fn runs_that_cannot_be_compared_are_left_out() {
        let ok = gate(9, &[("Unit", 100.0)]);
        let with = |f: &dyn Fn(&mut Gev)| {
            let mut g = gate(1, &[("Unit", 900.0)]);
            f(&mut g);
            g
        };
        let g = [
            with(&|g| g.state = "red".into()),
            with(&|g| g.state = "cached".into()),
            with(&|g| g.data["scope"] = json!("affected")),
            with(&|g| g.data["steps_placed"] = json!("none")),
            with(&|g| g.data["steps_open"] = json!([{"name": "Browser"}])),
            with(&|g| g.data["rerun"] = json!({"result": "green"})),
            with(&|g| g.data["machine"] = json!("laptop")),
            ok,
        ];
        let t = trend(&g);
        assert_eq!(t["runs"], 1, "{t}");
        assert_eq!(row(&t, "Unit")["now"], 100.0);
        assert_eq!(trend(&[])["runs"], 0);
        assert_eq!(runs(&g).len(), 7, "a cached gate ran no steps");
    }

    #[test]
    fn an_old_event_is_drawn_only_when_its_times_agree() {
        let old = |start: f64, took: f64| {
            let mut g = gate(1, &[]);
            g.data = json!({"steps_exact": false, "gate_seconds": 300, "steps": [
                {"name": "A", "start": 0.0, "seconds": 120.0, "after": null},
                {"name": "B", "start": start, "seconds": took, "after": "A"}]});
            placed(&g).to_string()
        };
        assert_eq!(old(135.0, 160.0), "measured");
        assert_eq!(old(30.0, 60.0), "none", "it starts before A ended");
        assert_eq!(old(150.0, 200.0), "none", "it ends after the gate");
    }

    #[test]
    fn a_day_without_a_recorded_wait_is_not_a_day_without_waiting() {
        let mut g = [gate(1, &[]), gate(2, &[]), gate(30, &[])];
        g[0].data["waited_ms"] = json!(90_000);
        g[1].data["waited_ms"] = json!(30_000);
        let d = with_waits(&[json!({"day_ms": 0}), json!({"day_ms": DAY})], &g);
        assert_eq!(d[0]["wait_minutes"], 2.0);
        assert!(d[1]["wait_minutes"].is_null());
    }
}
