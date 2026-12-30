//! How the landed issues went, per issue: right the first time, without
//! the owner, what the slowest and the dearest ones took, and what aiq's
//! or the machine's own faults cost. Counted over the issues aiq built;
//! those a live session submitted are only counted.

use crate::db::{self, Db};
use crate::error::Result;
use crate::failcause::Cause;
use crate::measures::{Job, events_between, jobs_between, median};
use crate::money::Sum;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Below this many issues a 95th percentile is one or two issues' story.
pub const P95_FROM: usize = 20;

/// The owner's words on an issue that let it land or sent it back.
const WORDS: &[&str] = &[
    "allowed",
    "answered",
    "refused",
    "approved",
    "regate",
    "promoted",
    "retried",
    "unparked",
    "overruled",
    "stopped",
    "landed-without-gate",
];

/// The smallest value that at least 95% of `v` do not exceed.
fn p95<T: Copy + PartialOrd>(v: &[T]) -> Option<T> {
    let mut v = v.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let at = (v.len() * 95).div_ceil(100);
    (v.len() >= P95_FROM).then(|| v[at - 1])
}

/// A build that ended for a reason that is not the work's: the next one
/// carries on with the same try.
fn not_the_work(j: &Job) -> bool {
    let cause = j.data["fail_cause"].as_str().unwrap_or("");
    j.data["aiq_error"].is_string()
        || [Cause::Machine, Cause::Account, Cause::Limit]
            .iter()
            .any(|c| c.word() == cause)
}

/// The issues with an event before they landed, from `sql` (issue, at).
fn before(project: &str, sql: &str, landed: &BTreeMap<String, i64>) -> Result<BTreeSet<String>> {
    let c = db::open()?;
    let mut st = c.prepare(sql).db()?;
    let rows = st
        .query_map(params![project], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows
        .into_iter()
        .filter(|(i, at)| landed.get(i).is_some_and(|l| at <= l))
        .map(|(i, _)| i)
        .collect())
}

/// The issues landed in `from..until`, as `aiq stats` and the Cost page
/// show them.
pub fn of(project: &str, from: i64, until: i64) -> Result<Value> {
    let mut landed: BTreeMap<String, i64> = BTreeMap::new();
    for (at, i, _) in events_between(project, "publish", "published", from, until)? {
        landed.insert(i, at);
    }
    let live = before(
        project,
        "SELECT issue, at_ms FROM events WHERE project = ?1 AND issue IS NOT NULL
         AND kind = 'interactive' AND to_state = 'submitted'",
        &landed,
    )?;
    let refused = before(
        project,
        "SELECT issue, at_ms FROM events WHERE project = ?1 AND issue IS NOT NULL
         AND ((kind = 'verify' AND to_state = 'failed') OR (kind = 'integrate' AND to_state = 'refused'))",
        &landed,
    )?;
    let words = WORDS
        .iter()
        .map(|w| format!("'{w}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let asked = before(
        project,
        &format!(
            "SELECT issue, at_ms FROM events WHERE project = ?1 AND issue IS NOT NULL
             AND (kind = 'allow' OR (kind = 'owner' AND to_state IN ({words})))"
        ),
        &landed,
    )?;
    let first = first_builds(project)?;
    let start = landed
        .keys()
        .filter_map(|i| first.get(i))
        .min()
        .copied()
        .unwrap_or(from)
        .min(from);
    let prices = crate::telemetry::prices()?;
    let mut tries: BTreeMap<String, i64> = BTreeMap::new();
    let mut spent: BTreeMap<String, (i64, Sum)> = BTreeMap::new();
    let mut lost = (0i64, 0i64, Sum::default());
    for j in jobs_between(project, start, until)? {
        let cost = crate::costs::cost_of(&prices, &j);
        if j.started >= from && not_the_work(&j) {
            lost.0 += 1;
            lost.1 += j.tokens;
            lost.2.add(&cost, &j);
        }
        let Some(i) = crate::costs::charged(&j).filter(|i| landed.contains_key(i)) else {
            continue;
        };
        if j.kind == "build" && j.started <= landed[&i] && !not_the_work(&j) {
            *tries.entry(i.clone()).or_default() += 1;
        }
        let e = spent.entry(i).or_default();
        e.0 += j.tokens;
        e.1.add(&cost, &j);
    }
    let built: Vec<&String> = landed
        .keys()
        .filter(|i| first.contains_key(*i) && !live.contains(*i))
        .collect();
    let share = |n: usize| (!built.is_empty()).then(|| (n * 100) as f64 / built.len() as f64);
    let count = |f: &dyn Fn(&String) -> bool| built.iter().filter(|i| f(i)).count();
    let one = |i: &String| tries.get(i).is_none_or(|n| *n <= 1) && !refused.contains(i);
    let lead: Vec<i64> = built
        .iter()
        .map(|i| landed[*i] - first[*i])
        .filter(|d| *d >= 0)
        .collect();
    let tokens: Vec<i64> = built
        .iter()
        .filter_map(|i| spent.get(*i).map(|s| s.0))
        .collect();
    let mut money: Vec<f64> = built
        .iter()
        .filter_map(|i| spent.get(*i))
        .filter(|s| s.1.complete())
        .filter_map(|s| s.1.amount())
        .collect();
    money.sort_by(f64::total_cmp);
    Ok(json!({
        "built": built.len(), "live": live.len(),
        "first_try": share(count(&one)),
        "without_you": share(count(&|i| !asked.contains(i))),
        "lead_ms": {"median": median(lead.clone()), "p95": p95(&lead)},
        "tokens": {"median": median(tokens.clone()), "p95": p95(&tokens)},
        "money": {"median": money.get(money.len() / 2), "p95": p95(&money),
            "left_out": built.len() - money.len()},
        "lost": {"jobs": lost.0, "tokens": lost.1, "money": lost.2.amount(),
            "money_complete": lost.2.complete(), "cause_not_recorded": unexplained(project, from, until)?},
    }))
}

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
        .collect::<rusqlite::Result<_>>()
        .db()
}

/// Jobs that ended badly before every end named its cause.
fn unexplained(project: &str, from: i64, until: i64) -> Result<i64> {
    let c = db::open()?;
    c.query_row(
        "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind != 'gate' AND started >= ?2
         AND started < ?3 AND state IN ('failed', 'interrupted')
         AND json_extract(data, '$.fail_cause') IS NULL
         AND json_extract(data, '$.aiq_error') IS NULL",
        params![project, from, until],
        |r| r.get(0),
    )
    .db()
}

/// The Cost page's cards.
pub fn cards(v: &Value) -> Vec<Value> {
    let card = |label: &str, value: String, note: String| json!({"label": label, "value": value, "note": note});
    let share = |k: &str| v[k].as_f64().map_or("-".into(), |v| format!("{v:.0}%"));
    let money = |k: &str| v["money"][k].as_f64().map(|m| format!("{m:.2}"));
    let or_dash = |m: Option<String>| m.unwrap_or("-".into());
    vec![
        card(
            "Right the first time",
            share("first_try"),
            format!(
                "of {} landed issues aiq built: one build, nothing refused",
                v["built"]
            ),
        ),
        card(
            "Without you",
            share("without_you"),
            "of the same issues: no answer, allow, approve or gate again from you".into(),
        ),
        card(
            "Dearest 5% of issues",
            or_dash(money("p95").map(|m| format!("over {m}"))),
            format!(
                "median {}; {} issues with a cost not fully known left out; needs {P95_FROM} issues",
                or_dash(money("median")),
                v["money"]["left_out"]
            ),
        ),
        card(
            "Lost to faults",
            crate::money::shown(&v["lost"]),
            format!(
                "{} jobs ended by aiq's, the account's or the machine's fault; {} more with no cause recorded",
                v["lost"]["jobs"], v["lost"]["cause_not_recorded"]
            ),
        ),
    ]
}

/// The line `aiq stats` prints; empty when nothing aiq built landed.
pub fn line(v: &Value) -> String {
    if v["built"].as_i64().unwrap_or(0) == 0 {
        return String::new();
    }
    let pct = |k: &str| {
        v[k].as_f64()
            .map_or("-".to_string(), |p| format!("{p:.0}%"))
    };
    let with = |label: &str, k: &str, f: &dyn Fn(&Value) -> Option<String>| {
        let slow = f(&v[k]["p95"]).map_or(String::new(), |p| format!(", 95% within {p}"));
        f(&v[k]["median"]).map(|m| format!("; {label} {m}{slow}"))
    };
    let hours = |v: &Value| v.as_i64().map(crate::measures::mins);
    let money = |v: &Value| v.as_f64().map(|m| format!("{m:.2}"));
    format!(
        "  {} landed issues aiq built: {} right the first time, {} without you{}{}\n",
        v["built"],
        pct("first_try"),
        pct("without_you"),
        with("first build to main", "lead_ms", &hours).unwrap_or_default(),
        with("money", "money", &money).unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::p95;

    #[test]
    fn the_95th_percentile_is_a_value_19_of_20_stay_within() {
        let v: Vec<i64> = (1..=20).collect();
        assert_eq!(p95(&v), Some(19));
        assert_eq!(p95(&v[..19]), None);
        let v: Vec<i64> = (1..=100).rev().collect();
        assert_eq!(p95(&v), Some(95));
    }
}
