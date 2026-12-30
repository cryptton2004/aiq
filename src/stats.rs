//! `aiq stats`: the dashboard's numbers as JSON, with a line of text per
//! project.

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::events::now_i64;
use crate::output::Output;
use serde_json::json;

/// `aiq stats [--since 7d] [--project p]`: the dashboard's numbers as JSON.
pub fn cmd_stats(projects: &[(Repo, Config)], since: Option<&str>) -> Result<Output> {
    let from = now_i64() - crate::telemetry::span(since.unwrap_or("7d"))?;
    let mut rows = Vec::new();
    let mut text = String::new();
    for (repo, cfg) in projects {
        let mut n = crate::measures::numbers(repo, cfg, from)?;
        text.push_str(&format!(
            "{}: {} published, {} refused, {} jobs, {} tokens{}\n",
            repo.project,
            n["published"],
            n["refused"],
            n["jobs"],
            n["tokens"],
            if n["money"].is_null() {
                String::new()
            } else {
                format!(
                    ", {} in money ({})",
                    crate::money::shown(&n),
                    n["money_from"].as_str().unwrap_or("")
                )
            }
        ));
        let landed = crate::landed_measures::of(&repo.project, from, now_i64())?;
        text.push_str(&crate::landed_measures::line(&landed));
        n["landed_issues"] = landed;
        crate::failcause::add(&repo.project, from, &mut n, &mut text)?;
        let checks = crate::recheck::tally::numbers(&repo.project, from)?;
        if checks["runs"].as_i64() > Some(0) {
            text.push_str(&format!(
                "  pre-queue checks: {} run, {} passed, {} sent back, {} undecided\n",
                checks["runs"], checks["passed"], checks["failed"], checks["undecided"]
            ));
        }
        n["prechecks"] = checks;
        n["gates"] = crate::gatewait::recent(&repo.project, from)?;
        if let Some(m) = n["gates"]["memory_mb_max"].as_f64() {
            text.push_str(&format!("  gates used up to {m:.0} MB of free commit\n"));
        }
        let steps = crate::gate_trend::of(&repo.project, now_i64())?;
        for s in steps["steps"].as_array().into_iter().flatten() {
            if s["slower"] == true {
                text.push_str(&format!(
                    "  the gate's step {} got slower: {:.0} min, {:.0} min the week before\n",
                    s["step"].as_str().unwrap_or("?"),
                    s["now"].as_f64().unwrap_or(0.0) / 60.0,
                    s["before"].as_f64().unwrap_or(0.0) / 60.0
                ));
            }
        }
        n["gate_steps"] = steps;
        let spend: Vec<String> = n["tokens_by_spend"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| match v["per_publish"].as_i64() {
                Some(p) => format!("{k} {p}"),
                None => format!("{k} {} (nothing published)", v["tokens"]),
            })
            .collect();
        if !spend.is_empty() {
            text.push_str(&format!(
                "  tokens per publish by spend: {}; {}% of all tokens were cache reads\n",
                spend.join(", "),
                n["cache_read_pct"].as_f64().map_or(0.0, f64::round)
            ));
        }
        let attempts: Vec<String> = n["build_tokens_by_attempt"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                let name = if a["attempt"] == 1 {
                    "first build".to_string()
                } else {
                    format!(
                        "attempt {}",
                        a["attempt"]
                            .as_str()
                            .map_or_else(|| a["attempt"].to_string(), str::to_string)
                    )
                };
                format!(
                    "{name} {} median ({} jobs, {} in all)",
                    a["median"], a["jobs"], a["tokens"]
                )
            })
            .collect();
        if !attempts.is_empty() {
            text.push_str(&format!(
                "  build tokens per attempt: {}\n",
                attempts.join("; ")
            ));
        }
        rows.push(n);
    }
    Ok(Output::new(
        json!({"since_ms": from, "projects": rows}),
        text,
    ))
}
