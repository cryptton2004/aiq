//! The Bridge's charts over time (design §13): builders, waiting, shipped,
//! breaker and paused per bucket, with the owner's and automatic markers.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::measures::DAY;
use crate::views::log;
use rusqlite::params;
use serde_json::{Value, json};

/// When `project`'s record starts: its first event. Nothing is pruned.
fn first(project: &str, now: i64) -> Result<i64> {
    let at: Option<i64> = db::open()?
        .query_row(
            "SELECT MIN(at_ms) FROM events WHERE project = ?1",
            params![project],
            |r| r.get(0),
        )
        .db()?;
    Ok(at.unwrap_or(now))
}

/// The window of `p`'s page and its even buckets: `24h` (hourly), `7d`
/// (4-hourly), `30d` (daily), or `all` (daily up to 60 days, then weekly),
/// from the first event on, a day at least.
pub fn range(p: &str, r: &str) -> Result<(i64, i64)> {
    Ok(match r {
        "all" => {
            let now = now_i64();
            let window = (now - first(p, now)?).max(DAY);
            let n = match window / DAY {
                0..=2 => 24,
                3..=14 => 42,
                d @ 15..=60 => d,
                d => (d / 7).min(170),
            };
            (window, n)
        }
        "7d" => (7 * DAY, 42),
        "30d" => (30 * DAY, 30),
        _ => (DAY, 24),
    })
}

/// Spans during which events of `kind` (filtered by `filter`) left it in
/// state `on`, until one in another state.
fn spans(p: &str, kind: &str, filter: &str, on: &str) -> Result<Vec<(i64, i64)>> {
    let c = db::open()?;
    let sql = format!(
        "SELECT at_ms, to_state FROM events WHERE project = ?1 AND kind = ?2 {filter} ORDER BY seq"
    );
    let mut st = c.prepare(&sql).db()?;
    let rows: Vec<(i64, String)> = st
        .query_map(params![p, kind], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut out = Vec::new();
    let mut since: Option<i64> = None;
    for (at, to) in rows {
        match (since, to == on) {
            (None, true) => since = Some(at),
            (Some(s), false) => {
                out.push((s, at));
                since = None;
            }
            _ => {}
        }
    }
    if let Some(s) = since {
        out.push((s, now_i64()));
    }
    Ok(out)
}

fn covered(spans: &[(i64, i64)], a: i64, b: i64) -> f64 {
    let ms: i64 = spans
        .iter()
        .map(|(s, e)| (e.min(&b) - s.max(&a)).max(0))
        .sum();
    ms as f64 / (b - a).max(1) as f64
}

/// The charts over `window` in `n` buckets: builders running against the
/// cap, waiting for the owner, shipped (rolling 24 h), breaker open,
/// What a Bridge chart counts, for its scale and its tooltips: `share`
/// is the part of each bucket (0 to 1) the state held.
fn unit(series: &str) -> &'static str {
    match series {
        "builders" => "builders",
        "waiting" => "items",
        "shipped" => "issues",
        _ => "share",
    }
}

/// paused; and the markers (owner markers, setting changes, delegations).
pub fn charts(repo: &Repo, cfg: &Config, r: &str) -> Result<Value> {
    let p = repo.project.as_str();
    let (window, n) = range(p, r)?;
    let now = now_i64();
    let from = now - window;
    let step = window / n;
    let builds = crate::measures::jobs(p, from - DAY)?;
    let builds: Vec<(i64, i64)> = builds
        .iter()
        .filter(|j| j.kind == "build")
        .map(|j| (j.started, j.ended.unwrap_or(now)))
        .collect();
    let pubs: Vec<i64> = crate::measures::events(p, "publish", "published", from - DAY)?
        .into_iter()
        .map(|e| e.0)
        .collect();
    let samples = crate::measures::samples(p, from)?;
    let breaker = spans(p, "breaker", "", "open")?;
    let paused = spans(
        p,
        "setting",
        "AND to_state IN ('paused', 'resumed')",
        "paused",
    )?;
    let mut series: Vec<(&str, Vec<f64>)> = vec![
        ("builders", vec![]),
        ("waiting", vec![]),
        ("shipped", vec![]),
        ("breaker", vec![]),
        ("paused", vec![]),
    ];
    for i in 0..n {
        let (a, b) = (from + i * step, from + (i + 1) * step);
        let busy: i64 = builds
            .iter()
            .map(|(s, e)| (e.min(&b) - s.max(&a)).max(0))
            .sum();
        series[0]
            .1
            .push(((busy as f64 / step as f64) * 10.0).round() / 10.0);
        let w: Vec<f64> = samples
            .iter()
            .filter(|(at, _)| *at >= a && *at < b)
            .filter_map(|(_, d)| d["waits"].as_f64())
            .collect();
        let prev = series[1].1.last().copied().unwrap_or(0.0);
        series[1].1.push(if w.is_empty() {
            prev
        } else {
            w.iter().sum::<f64>() / w.len() as f64
        });
        series[2]
            .1
            .push(pubs.iter().filter(|t| **t > b - DAY && **t <= b).count() as f64);
        series[3].1.push(covered(&breaker, a, b));
        series[4].1.push(covered(&paused, a, b));
    }
    // Each marker says its kind (`owner`, `setting`, `delegate`, `breaker`)
    // so the chart can colour, legend and list it; oldest first.
    let mut markers = crate::telemetry::markers(p, from)?;
    for m in &mut markers {
        m["kind"] = json!("owner");
    }
    for e in log(
        p,
        from,
        "AND kind IN ('setting', 'delegate', 'breaker')",
        100,
    )? {
        markers
            .push(json!({"name": e["text"], "at_ms": e["at_ms"], "until_ms": null, "auto": true, "kind": e["kind"]}));
    }
    markers.sort_by_key(|m| m["at_ms"].as_i64().unwrap_or(0));
    Ok(
        json!({"range": r, "from_ms": from, "to_ms": now, "step_ms": step,
        "edges_ms": (0..=n).map(|i| from + i * step).collect::<Vec<_>>(), "utc_days": false,
        "cap": cfg.num("workers")?, "slots": crate::project::capacity::of_cfg(repo, cfg)?.slots,
        "series": series.into_iter().map(|(k, v)| json!({"name": k, "values": v, "unit": unit(k)})).collect::<Vec<_>>(),
        "markers": markers}),
    )
}
