//! The dashboard's Gate page: gate time over time, per ship, per issue
//! and per test (see [`crate::gate_times`]), the runs, and flaky tests.

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::measures::{DAY, mins};
use crate::views_pages::table;
use serde_json::{Value, json};

/// `YYYY-MM-DD` of a UTC day.
pub fn date(ms: i64) -> String {
    // Days to a civil date (H. Hinnant's algorithm).
    let z = ms.div_euclid(DAY) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Minutes to one decimal, `-` when there is no number.
fn m1(v: &Value) -> Value {
    v.as_f64()
        .map_or(json!("-"), |m| json!(format!("{:.1}", m)))
}

type Page = (&'static str, Vec<Value>, Value, Vec<Value>);

/// The issues in review with their "Gate next" button; nothing when the
/// tracker does not answer (the rest of the page needs only aiq.db).
fn in_review(repo: &Repo, cfg: &Config) -> Vec<Value> {
    let rows = crate::ait::Ait::new(repo, cfg)
        .and_then(|a| a.in_review())
        .and_then(|issues| crate::batch::next::rows(repo, &issues))
        .unwrap_or_default();
    if rows.is_empty() {
        return Vec::new();
    }
    let mut t = table(
        "In review",
        &[
            "Issue",
            "Title",
            "Turn at the gate",
            "",
            "",
            "Last try to land now",
        ],
        rows,
    );
    t["note"] = json!(
        "Gate next: gated alone before the others once its reviews and proof hold; a running gate \
         finishes first, and after two of these in a row the ordinary batch goes. \
         Land now: on main without its gate, for a hotfix; only the quick check (pregate) runs \
         first, and main's full run follows"
    );
    vec![t]
}

pub fn page(repo: &Repo, cfg: &Config, from: i64, now: i64) -> Result<Page> {
    let p = repo.project.as_str();
    let card = |label: &str, value: String, note: String| -> Value {
        json!({"label": label, "value": value, "note": note})
    };
    let g = crate::gate_times::gates(p, from)?;
    let r = crate::gate_times::report(p, from, now)?;
    let list = |k: &str| r[k].as_array().cloned().unwrap_or_default();
    let days = list("days");
    let secs = r["seconds"].as_f64().unwrap_or(0.0);
    let causes = list("red_causes");
    let mut cards = vec![
        card(
            "Gate time",
            mins((secs * 1000.0) as i64),
            format!("{} run(s), {} cached", r["runs"], r["cached"]),
        ),
        card(
            "Per landed issue",
            r["per_landed_minutes"]
                .as_f64()
                .map_or("-".into(), |m| format!("{m:.1} min")),
            format!(
                "gate minutes in the window / {} issue(s) landed in it",
                r["landed"]
            ),
        ),
        card(
            "Red",
            r["red_share"]
                .as_f64()
                .map_or("-".into(), |s| format!("{s:.0}%")),
            "of gate time went to red runs".into(),
        ),
        card(
            "Median",
            g["median_seconds"]
                .as_i64()
                .map_or("-".into(), |s| mins(s * 1000)),
            "per gate run".into(),
        ),
        card(
            "Flaky tests",
            g["flaky"].as_array().map_or(0, Vec::len).to_string(),
            "failed, then passed on the same tree".into(),
        ),
        card(
            "Gate",
            cfg.get("gate", "not set"),
            format!("resources: {}", cfg.get("gate_resources", "none")),
        ),
    ];
    let timed = r["timed_runs"].as_i64().unwrap_or(0);
    if timed > 0 {
        cards.push(card(
            "Test time reported",
            mins((r["test_seconds"].as_f64().unwrap_or(0.0) * 1000.0) as i64),
            format!(
                "test-seconds from test-times.txt, {timed} of {} run(s) reported; tests run side by side can add up to more than the gate took",
                r["runs"]
            ),
        ));
    }
    // The chart in hours for the last two days, else in UTC days, over
    // the page's own window; an hour with nothing landed has no minutes
    // per landed issue (a gap, not zero).
    let chart = list("chart");
    let step = r["chart_step_ms"].as_i64().unwrap_or(crate::measures::DAY);
    let per = if step < crate::measures::DAY {
        "hour"
    } else {
        "day (UTC)"
    };
    let bars = |k: &str| -> Vec<Value> {
        chart
            .iter()
            .map(|d| {
                d[k].as_f64()
                    .map_or(Value::Null, |v| json!((v * 10.0).round() / 10.0))
            })
            .collect()
    };
    let edges: Vec<i64> = serde_json::from_value(r["chart_edges"].clone()).unwrap_or_default();
    let series = crate::chart::frame(
        &edges,
        step,
        vec![
            json!({"name": format!("gate minutes per {per}"), "unit": "min", "values": bars("minutes")}),
            json!({"name": format!("red gate minutes per {per}"), "unit": "min", "values": bars("red_minutes")}),
            json!({"name": format!("gate minutes per landed issue, per {per}"), "unit": "min/issue", "values": bars("per_landed")}),
        ],
    );
    if let Ok(v) = crate::fullrun::view(repo, cfg)
        && !v.is_null()
    {
        cards.push(card(
            "Commits since the full run on main",
            v["pending"].to_string(),
            crate::fullrun::words(&v),
        ));
    }
    let mut tables = in_review(repo, cfg);
    tables.push(table(
        "Gate time per day (UTC)",
        &[
            "Day",
            "Runs",
            "Cached",
            "Gate minutes",
            "Red minutes",
            "Landed",
            "Minutes per landed",
            "Median minutes",
        ],
        days.iter()
            .rev()
            .map(|d| {
                let day = date(d["day_ms"].as_i64().unwrap_or(0));
                vec![
                    json!(if d["partial"] == true {
                        format!("{day} (part)")
                    } else {
                        day
                    }),
                    d["runs"].clone(),
                    d["cached"].clone(),
                    m1(&d["minutes"]),
                    m1(&d["red_minutes"]),
                    d["landed"].clone(),
                    m1(&d["per_landed"]),
                    m1(&d["median_minutes"]),
                ]
            })
            .collect(),
    ));
    let mut ships = table(
        "Ships",
        &[
            "Landed",
            "Issues",
            "Gate runs",
            "Gate minutes",
            "Red minutes",
            "First gate to landed",
        ],
        list("ships")
            .iter()
            .map(|s| {
                vec![
                    s["landed_ms"].clone(),
                    s["issues"].clone(),
                    s["runs"].clone(),
                    json!(format!(
                        "{:.1}{}",
                        s["minutes"].as_f64().unwrap_or(0.0),
                        if s["before_window"] == true {
                            " (from before the window)"
                        } else {
                            ""
                        }
                    )),
                    m1(&s["red_minutes"]),
                    json!(mins(s["lead_ms"].as_i64().unwrap_or(0))),
                ]
            })
            .collect(),
    );
    ships["note"] = json!(
        "each issue's share of every gate run it was in since it last landed; a batch run is shared between its issues"
    );
    tables.push(ships);
    let mut issues = table(
        "Issues by gate time",
        &[
            "Issue",
            "Gate minutes",
            "Runs",
            "Red runs",
            "Landed in the window",
        ],
        list("issues")
            .iter()
            .map(|i| {
                vec![
                    i["issue"].clone(),
                    m1(&i["minutes"]),
                    i["runs"].clone(),
                    i["reds"].clone(),
                    json!(if i["landed"] == true { "yes" } else { "no" }),
                ]
            })
            .collect(),
    );
    issues["note"] = json!("a batch run's time is shared evenly between its issues");
    tables.push(issues);
    tables.push(table(
        "Red gate time by recorded cause",
        &["Cause", "Runs", "Minutes"],
        causes
            .iter()
            .map(|c| vec![c["cause"].clone(), c["runs"].clone(), m1(&c["minutes"])])
            .collect(),
    ));
    if timed > 0 {
        let mut slow = table(
            "Slowest tests",
            &[
                "Test",
                "Median seconds",
                "Latest seconds",
                "Runs seen",
                "Change (newest third vs oldest)",
                "Last 5 runs (min-max)",
            ],
            list("slow_tests")
                .iter()
                .map(|t| {
                    vec![
                        t["test"].clone(),
                        t["median"].clone(),
                        t["latest"].clone(),
                        t["runs"].clone(),
                        t["change"].as_f64().map_or(json!("-"), |c| json!(c)),
                        match (t["last5_min"].as_f64(), t["last5_max"].as_f64()) {
                            (Some(lo), Some(hi)) => json!(format!("{lo:.1}-{hi:.1}")),
                            _ => json!("-"),
                        },
                    ]
                })
                .collect(),
        );
        slow["note"] = json!("seconds from the runs where the test was among the 20 slowest");
        tables.push(slow);
    }
    let mem = crate::gatewait::recent(p, from)?;
    let rows: Vec<Vec<Value>> = mem["runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| !r["waited_ms"].is_null() || !r["memory_mb"].is_null())
        .map(|r| {
            vec![
                r["result"].clone(),
                r["seconds"].clone(),
                json!(
                    r["waited_ms"]
                        .as_i64()
                        .map_or("-".into(), |w| format!("{} s", w / 1000))
                ),
                json!(
                    r["memory_mb"]
                        .as_f64()
                        .map_or("-".into(), |m| format!("{m:.0} MB"))
                ),
            ]
        })
        .collect();
    if !rows.is_empty() {
        tables.push(table(
            "Gates' memory",
            &["Result", "Seconds", "Waited for memory", "Free commit used"],
            rows,
        ));
    }
    tables.push(table(
        "Flaky tests",
        &["Test", "Times"],
        g["flaky"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| vec![f["test"].clone(), f["times"].clone()])
            .collect(),
    ));
    let retried = crate::flaky::gate_retried(p, from)?;
    if !retried.is_empty() {
        let mut t = table(
            "Passed on the gate's own retry",
            &["Test", "Runs", "Last"],
            retried
                .iter()
                .map(|r| vec![r["test"].clone(), r["runs"].clone(), r["last_ms"].clone()])
                .collect(),
        );
        t["note"] = json!(
            "from the gate's flaky-tests.txt: tests that failed and passed when the gate retried \
             them itself; reported only, aiq charges nothing differently"
        );
        tables.push(t);
    }
    let mut confirmed = table(
        "Confirmed flaky tests",
        &[
            "Test",
            "Pairs",
            "Issues",
            "Last red run",
            "Last green run",
            "When",
        ],
        crate::flaky::confirmed(p, from)?
            .iter()
            .map(|f| {
                vec![
                    f["test"].clone(),
                    f["pairs"].clone(),
                    f["issues"].clone(),
                    f["last"]["red_job"].clone(),
                    f["last"]["green_job"].clone(),
                    f["last"]["at"].clone(),
                ]
            })
            .collect(),
    );
    confirmed["note"] = json!(
        "a red that passed its retry on the same issue, commit and tree, the failed tests run \
         again; gate job numbers (aiq log <n>)"
    );
    tables.push(confirmed);
    tables.push(table(
        "Gate runs",
        &["When", "Members", "Result", "Seconds", "Failed tests"],
        g["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                vec![
                    r["at_ms"].clone(),
                    r["members"].clone(),
                    r["result"].clone(),
                    r["seconds"].clone(),
                    r["failed"].clone(),
                ]
            })
            .collect(),
    ));
    Ok(("Gate", cards, series, tables))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_utc_days() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_796_060_007_000), "2026-11-30");
        assert_eq!(date(951_868_801_000), "2000-03-01");
    }
}
