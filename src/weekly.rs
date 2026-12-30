//! The goal measures week by week (the dashboard's Measures page): one
//! chart per question (faster, cheaper, quality, your time, comparable),
//! with the weeks before aiq typed in as a baseline (`baseline` setting)
//! and the markers drawn. A week aiq has no record for is `null`, "not
//! measured", never a zero.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::measures::{self, DAY, HOUR};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const WEEK: i64 = 7 * DAY;

/// (key, question, label, unit, which way is better).
const SERIES: &[(&str, &str, &str, &str, &str)] = &[
    (
        "lead_h",
        "Faster",
        "Median hours from first build to publish",
        "h",
        "lower",
    ),
    (
        "tokens_m",
        "Cheaper",
        "Million new tokens per publish (cache reads not counted), failed runs and reviews included",
        "M",
        "lower",
    ),
    (
        "money",
        "Cheaper",
        "Money per publish: your prices, else the engine's own figure",
        "$",
        "lower",
    ),
    (
        "first_pass",
        "Quality",
        "Publishes never sent back, %",
        "%",
        "higher",
    ),
    (
        "escape",
        "Quality",
        "Publishes followed by main red or a revert, %",
        "%",
        "lower",
    ),
    (
        "owner",
        "Your time",
        "Your answers per 10 publishes",
        "",
        "lower",
    ),
    (
        "publishes",
        "Comparable",
        "Publishes per week",
        "",
        "higher",
    ),
    (
        "risk",
        "Comparable",
        "Share of work without a high-risk change, %",
        "%",
        "higher",
    ),
];

/// Why a series has no points at all.
fn unmeasured(key: &str) -> Option<&'static str> {
    match key {
        "risk" => Some("not measured: aiq does not record a risk level for a change yet"),
        "money" => {
            Some("not measured: no prices set (aiq price) and no cost reported by the engine")
        }
        _ => None,
    }
}

/// Monday 00:00 UTC of the week holding `t`.
pub fn week_start(t: i64) -> i64 {
    (t + 3 * DAY).div_euclid(WEEK) * WEEK - 3 * DAY
}

/// Days since 1970-01-01 of a calendar date.
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn date(s: &str) -> Option<i64> {
    let mut p = s.split('-');
    let (y, m, d) = (p.next()?, p.next()?, p.next()?);
    let (y, m, d) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    if p.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) || y < 2000 {
        return None;
    }
    Some(days(y, m, d) * DAY)
}

/// The `baseline` setting: `<series> <YYYY-MM-DD> <value>` entries split by
/// `;`, each the value of one week before aiq (the date is any day of it).
pub fn baseline(spec: &str) -> std::result::Result<Vec<(String, i64, f64)>, String> {
    let mut out = Vec::new();
    for part in spec.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let w: Vec<&str> = part.split_whitespace().collect();
        let bad = || {
            format!(
                "baseline: '{part}' is not '<series> <YYYY-MM-DD> <value>' (series: {})",
                SERIES.iter().map(|s| s.0).collect::<Vec<_>>().join(", ")
            )
        };
        let [key, day, value] = w[..] else {
            return Err(bad());
        };
        if !SERIES.iter().any(|s| s.0 == key) {
            return Err(bad());
        }
        let at = date(day).ok_or_else(bad)?;
        let v: f64 = value.trim_end_matches('%').parse().map_err(|_| bad())?;
        out.push((key.to_string(), week_start(at), v));
    }
    Ok(out)
}

/// Publishes: (at, issue).
fn publishes(project: &str, from: i64) -> Result<Vec<(i64, String)>> {
    Ok(measures::events(project, "publish", "published", from)?
        .into_iter()
        .map(|(at, i, _)| (at, i))
        .collect())
}

/// The first build of each issue.
fn first_builds(project: &str) -> Result<BTreeMap<String, i64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT issue, MIN(started) FROM jobs WHERE project = ?1 AND kind = 'build'
             AND issue IS NOT NULL GROUP BY issue",
        )
        .db()?;
    st.query_map(params![project], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()
        .db()
}

fn first_event(project: &str) -> Result<Option<i64>> {
    let c = db::open()?;
    c.query_row(
        "SELECT MIN(at_ms) FROM events WHERE project = ?1",
        params![project],
        |r| r.get(0),
    )
    .db()
}

/// Reverts on main, by when they were committed.
fn reverts(repo: &Repo, cfg: &Config, from: i64) -> Vec<i64> {
    let since = format!("--since=@{}", from / 1000);
    crate::git::run(
        &repo.root,
        &[
            "log",
            &cfg.main_branch,
            "--first-parent",
            &since,
            "--format=%ct %s",
        ],
    )
    .map(|r| {
        String::from_utf8_lossy(&r.stdout)
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(_, s)| s.starts_with("Revert "))
            .filter_map(|(t, _)| t.parse::<i64>().ok().map(|t| t * 1000))
            .collect()
    })
    .unwrap_or_default()
}

fn round(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// The page: `weeks` (Monday starts), one entry per question with its
/// series (a value or null per week, and the baseline weeks), and markers.
pub fn weeks(repo: &Repo, cfg: &Config, count: i64) -> Result<Value> {
    let p = repo.project.as_str();
    let base = baseline(&cfg.get("baseline", "")).unwrap_or_default();
    let now = now_i64();
    let last = week_start(now);
    let oldest_base = base.iter().map(|b| b.1).min().unwrap_or(last);
    let first = (last - (count - 1) * WEEK)
        .min(oldest_base)
        .max(last - 25 * WEEK);
    let weeks: Vec<i64> = (0..)
        .map(|i| first + i * WEEK)
        .take_while(|w| *w <= last)
        .collect();
    let idx = |t: i64| {
        ((t - first) >= 0)
            .then_some(((t - first) / WEEK) as usize)
            .filter(|i| *i < weeks.len())
    };
    let started = first_event(p)?;
    let n = weeks.len();
    // Weeks before aiq kept any record are not measured.
    let measured: Vec<bool> = weeks
        .iter()
        .map(|w| started.is_some_and(|s| s < w + WEEK))
        .collect();

    let pubs = publishes(p, first)?;
    let builds = first_builds(p)?;
    let refused: Vec<(i64, String)> = measures::events(p, "integrate", "refused", 0)?
        .into_iter()
        .map(|(at, i, _)| (at, i))
        .collect();
    let mut count_pub = vec![0i64; n];
    let mut leads: Vec<Vec<i64>> = vec![Vec::new(); n];
    let mut clean = vec![0i64; n];
    for (at, issue) in &pubs {
        let Some(i) = idx(*at) else { continue };
        count_pub[i] += 1;
        if let Some(b) = builds.get(issue).filter(|b| **b <= *at) {
            leads[i].push(at - b);
        }
        // Never sent back before it was published: the same redo the
        // Bridge and `aiq stats` count.
        if measures::redone(&[(*at, issue.clone())], &refused) == 0 {
            clean[i] += 1;
        }
    }
    let mut tokens = vec![0i64; n];
    let mut money = vec![crate::money::Sum::default(); n];
    let prices = crate::telemetry::prices()?;
    for j in measures::jobs(p, first)? {
        let Some(i) = idx(j.started) else { continue };
        tokens[i] += j.new_tokens();
        money[i].add(&crate::costs::cost_of(&prices, &j), &j);
    }
    let mut bad = vec![0i64; n];
    for (at, _, _) in measures::events(p, "main", "red", first)? {
        if let Some(i) = idx(at) {
            bad[i] += 1;
        }
    }
    for at in reverts(repo, cfg, first) {
        if let Some(i) = idx(at) {
            bad[i] += 1;
        }
    }
    let mut owner = vec![0i64; n];
    for at in measures::owner_answers(p, first, i64::MAX)? {
        if let Some(i) = idx(at) {
            owner[i] += 1;
        }
    }

    let per_pub = |i: usize, v: f64| {
        (measured[i] && count_pub[i] > 0).then(|| round(v / count_pub[i] as f64))
    };
    let value = |key: &str, i: usize| -> Option<f64> {
        match key {
            "lead_h" => measured[i]
                .then(|| measures::median(leads[i].clone()))
                .flatten()
                .map(|m| round(m as f64 / HOUR as f64)),
            "tokens_m" => per_pub(i, tokens[i] as f64 / 1e6),
            // A week with no job priced is not measured, never $0.
            "money" => money[i].amount().and_then(|m| per_pub(i, m)),
            "first_pass" => per_pub(i, clean[i] as f64 * 100.0),
            "escape" => per_pub(i, bad[i].min(count_pub[i]) as f64 * 100.0),
            "owner" => per_pub(i, owner[i] as f64 * 10.0),
            "publishes" => measured[i].then_some(count_pub[i] as f64),
            _ => None,
        }
    };
    let mut questions: Vec<Value> = Vec::new();
    for (key, q, label, unit, better) in SERIES {
        let points: Vec<Option<f64>> = (0..n).map(|i| value(key, i)).collect();
        let base_pts: Vec<Value> = base
            .iter()
            .filter(|b| b.0 == *key)
            .map(|b| json!({"week_ms": b.1, "value": b.2}))
            .collect();
        let note = if points.iter().all(Option::is_none) {
            unmeasured(key).unwrap_or("no week measured yet")
        } else if *key == "money" && money.iter().any(|m| !m.complete()) {
            "a week with jobs of unknown cost shows only what is known, so it is no saving"
        } else {
            ""
        };
        let s = json!({"key": key, "label": label, "unit": unit, "better": better,
            "points": points, "baseline": base_pts, "note": note});
        match questions.iter_mut().find(|v| v["name"] == *q) {
            Some(v) => {
                if let Some(a) = v["series"].as_array_mut() {
                    a.push(s);
                }
            }
            None => questions.push(json!({"name": q, "series": [s]})),
        }
    }
    let markers = crate::telemetry::markers(p, first)?;
    Ok(
        json!({"project": p, "weeks": weeks, "questions": questions, "markers": markers,
        "baseline": cfg.get("baseline", ""), "measured_from": started}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weeks_start_on_monday_and_dates_parse() {
        // 2026-11-23 is a Monday; 2026-11-29 the Sunday of the same week.
        let mon = date("2026-11-23").unwrap_or(0);
        assert_eq!(week_start(mon), mon);
        assert_eq!(week_start(date("2026-11-29").unwrap_or(0) + 23 * HOUR), mon);
        assert_eq!(week_start(date("2026-11-30").unwrap_or(0)), mon + WEEK);
        let b = baseline("lead_h 2026-11-25 0.9; first_pass 2026-11-23 71%").unwrap_or_default();
        assert_eq!(
            b,
            vec![
                ("lead_h".into(), mon, 0.9),
                ("first_pass".into(), mon, 71.0)
            ]
        );
        assert!(baseline("speed 2026-11-23 1").is_err());
        assert!(baseline("lead_h 2026-13-01 1").is_err());
        assert!(baseline("lead_h 2026-11-23").is_err());
    }
}
