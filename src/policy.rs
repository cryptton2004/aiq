//! The dispatch order as a policy (design §12, §16.1 item 21): given the
//! ready issues in ait's order, which is built first. A policy only orders;
//! it never writes state. `policy` picks one per project; the owner
//! approves each change by setting it. Each pick is recorded with its
//! candidates, so `aiq replay` can show what another policy would have
//! picked and how those issues fared.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::output::Output;
use rusqlite::params;
use serde_json::{Value, json};

pub const POLICIES: [&str; 3] = ["default", "oldest", "smallest"];

fn size_rank(v: &Value) -> u8 {
    match v["size"].as_str().unwrap_or("") {
        "XS" | "xs" => 0,
        "S" | "s" => 1,
        "L" | "l" => 3,
        "XL" | "xl" => 4,
        _ => 2,
    }
}

/// `issues` (ait's order) in the order `name` builds them.
pub fn order(name: &str, mut issues: Vec<Value>) -> Vec<Value> {
    match name {
        // Sorts are stable: ties keep ait's order.
        "oldest" => issues.sort_by(|a, b| {
            a["created_at"]
                .as_str()
                .unwrap_or("")
                .cmp(b["created_at"].as_str().unwrap_or(""))
        }),
        "smallest" => issues.sort_by_key(size_rank),
        _ => {}
    }
    issues
}

/// The project's policy, refused when unknown.
pub fn of(cfg: &Config) -> Result<&'static str> {
    let p = cfg.get("policy", "default");
    if let Some(known) = POLICIES.iter().find(|k| **k == p) {
        Ok(known)
    } else {
        Err(AiqError::config(format!(
            "policy '{p}' is not one of {}",
            POLICIES.join(", ")
        )))
    }
}

/// Records a pick: the issue built and the candidates it was picked from
/// (ait's order, at most 20), for `aiq replay`.
pub fn record(repo: &Repo, picked: &str, candidates: &[Value], policy: &str) -> Result<()> {
    let cands: Vec<Value> = candidates
        .iter()
        .take(20)
        .map(|i| json!({"id": i["id"], "created_at": i["created_at"], "size": i["size"]}))
        .collect();
    events::append(
        repo,
        Some(picked),
        "dispatch",
        "picked",
        json!({"policy": policy, "candidates": cands}),
    )
}

/// Hours from an issue's first build start to its publish, if it published.
fn lead_hours(c: &rusqlite::Connection, project: &str, issue: &str) -> Result<Option<f64>> {
    let (start, publ): (Option<i64>, Option<i64>) = c
        .query_row(
            "SELECT (SELECT MIN(started) FROM jobs WHERE project = ?1 AND issue = ?2 AND kind = 'build'),
                    (SELECT MIN(at_ms) FROM events WHERE project = ?1 AND issue = ?2
                       AND kind = 'publish' AND to_state = 'published')",
            params![project, issue],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .db()?;
    Ok(match (start, publ) {
        (Some(s), Some(p)) => Some((p - s) as f64 / 3_600_000.0),
        _ => None,
    })
}

fn refused(c: &rusqlite::Connection, project: &str, issue: &str) -> Result<bool> {
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND issue = ?2
             AND kind = 'integrate' AND to_state = 'refused'",
            params![project, issue],
            |r| r.get(0),
        )
        .db()?;
    Ok(n > 0)
}

/// `aiq replay --policy <name> [--since 30d]`: over the recorded picks,
/// how often `name` would have picked another issue, and how the issues
/// each would have picked fared (median lead time, share refused).
pub fn cmd_replay(repo: &Repo, policy: &str, since: Option<&str>) -> Result<Output> {
    if !POLICIES.contains(&policy) {
        return Err(AiqError::usage(format!(
            "policy '{policy}' is not one of {}",
            POLICIES.join(", ")
        )));
    }
    let from = now_i64() - crate::telemetry::span(since.unwrap_or("30d"))?;
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT issue, data FROM events WHERE project = ?1 AND kind = 'dispatch'
             AND to_state = 'picked' AND at_ms >= ?2 ORDER BY at_ms",
        )
        .db()?;
    let picks: Vec<(String, Value)> = st
        .query_map(params![repo.project, from], |r| {
            let d: String = r.get(1)?;
            Ok((
                r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                serde_json::from_str(&d).unwrap_or(Value::Null),
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let (mut differ, mut actual, mut other) = (0, Vec::new(), Vec::new());
    for (picked, d) in &picks {
        let cands = d["candidates"].as_array().cloned().unwrap_or_default();
        let alt = order(policy, cands)
            .first()
            .and_then(|i| i["id"].as_str())
            .unwrap_or(picked)
            .to_string();
        if alt != *picked {
            differ += 1;
            actual.push(picked.clone());
            other.push(alt);
        }
    }
    let fare = |ids: &[String]| -> Result<Value> {
        let mut lead = Vec::new();
        let mut bad = 0;
        for i in ids {
            if let Some(h) = lead_hours(&c, &repo.project, i)? {
                lead.push(h);
            }
            if refused(&c, &repo.project, i)? {
                bad += 1;
            }
        }
        lead.sort_by(f64::total_cmp);
        Ok(json!({"issues": ids.len(), "published": lead.len(),
            "median_lead_hours": lead.get(lead.len() / 2).map(|h| (h * 10.0).round() / 10.0),
            "refused": bad}))
    };
    let (a, o) = (fare(&actual)?, fare(&other)?);
    let text = format!(
        "{} picks since then; {policy} would have picked another issue {differ} time(s).\n\
         where they differ, the issues picked: {} published, median {} h, {} refused;\n\
         the issues {policy} would have picked: {} published, median {} h, {} refused (built later or not at all)\n",
        picks.len(),
        a["published"],
        a["median_lead_hours"],
        a["refused"],
        o["published"],
        o["median_lead_hours"],
        o["refused"]
    );
    Ok(Output::new(
        json!({"policy": policy, "picks": picks.len(), "differ": differ,
            "picked": a, "alternative": o}),
        text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policies_order_the_ready_issues() {
        let issues = vec![
            json!({"id": "A", "created_at": "2026-11-03T00:00:00Z", "size": "L"}),
            json!({"id": "B", "created_at": "2026-11-01T00:00:00Z", "size": null}),
            json!({"id": "C", "created_at": "2026-11-02T00:00:00Z", "size": "XS"}),
        ];
        let ids = |v: Vec<Value>| -> Vec<String> {
            v.iter()
                .map(|i| i["id"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(ids(order("default", issues.clone())), ["A", "B", "C"]);
        assert_eq!(ids(order("oldest", issues.clone())), ["B", "C", "A"]);
        assert_eq!(ids(order("smallest", issues)), ["C", "B", "A"]);
    }
}
