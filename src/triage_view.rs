//! What triage did, for Waits on me: "Decided for you" (rulings it applied
//! in the last 3 days, each with Overrule), its word on stops it left with
//! the owner, and decisions-file lines suggested from the owner's answers.
//! None of these counts toward the badge or `needs_you_max`.

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::waits_text::fact;
use rusqlite::params;
use serde_json::{Value, json};

const DAYS: i64 = 3 * 24 * 3_600_000;

fn events(repo: &Repo, to: &str) -> Result<Vec<(i64, String, Value)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT at_ms, COALESCE(issue, ''), data FROM events WHERE project = ?1
             AND kind = ?2 AND to_state = ?3 AND at_ms >= ?4 ORDER BY seq DESC LIMIT 200",
        )
        .db()?;
    let kind = if to == "answered" { "owner" } else { "triage" };
    st.query_map(params![repo.project, kind, to, now_i64() - DAYS], |r| {
        let d: String = r.get(2)?;
        Ok((
            r.get(0)?,
            r.get(1)?,
            serde_json::from_str(&d).unwrap_or(Value::Null),
        ))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// Rulings triage applied that the owner has not overruled, newest first.
pub fn decided(repo: &Repo) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut out = Vec::new();
    for (at, id, d) in events(repo, "applied")? {
        let job = d["job"].as_i64().unwrap_or(0);
        if db::kv_get(&c, &repo.project, &format!("overruled:{job}"))?.is_some() {
            continue;
        }
        let action = d["action"].as_str().unwrap_or("");
        let what = match action {
            "decided" => format!(
                "Decided from your decisions file: {}",
                d["answer"].as_str().unwrap_or("")
            ),
            "regate" => "Gated the same commit again".to_string(),
            "review-again" => "Reviewed it again".to_string(),
            _ => "Started it again".to_string(),
        };
        let stop = d["stop"].as_str().unwrap_or("");
        let mut facts = vec![
            fact("The stop", stop.trim_end().trim_end_matches("wake: owner")),
            fact("Why", d["why"].as_str().unwrap_or("")),
        ];
        if let Some(r) = d["rule"].as_str().filter(|r| !r.is_empty()) {
            facts.push(fact("Your rule it applied", r));
        }
        out.push(json!({"id": id, "job": job, "at_ms": at, "action": action,
            "headline": what, "facts": facts, "to": d["to"],
            "change": "Overrule: it goes back to you with the stop it had; once published, a follow-up issue is filed instead.",
            "options": [{"label": "Overrule", "do": "overrule", "job": job}],
            "cmd": format!("aiq log {job}")}));
    }
    Ok(out)
}

/// Adds triage's word to the owner's items whose stop it looked at.
pub fn annotate(repo: &Repo, items: &mut [Value]) -> Result<()> {
    let said = events(repo, "owner")?;
    for it in items.iter_mut() {
        let id = it["id"].as_str().unwrap_or("").to_string();
        let ask = it["ask"].as_str().unwrap_or("").trim().to_string();
        let Some((_, _, d)) = said.iter().find(|(_, i, d)| {
            *i == id
                && d["stop"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches("wake: owner")
                    .trim()
                    == ask
        }) else {
            continue;
        };
        let mut text = d["why"].as_str().unwrap_or("").to_string();
        if let Some(parts) = d["split"].as_array() {
            let p: Vec<&str> = parts.iter().filter_map(Value::as_str).collect();
            text = format!("Proposes a split into: {}. {text}", p.join("; "));
        }
        if let Some(f) = it["facts"].as_array_mut() {
            f.push(fact("aiq's triage", &text));
        } else {
            it["facts"] = json!([fact("aiq's triage", &text)]);
        }
    }
    Ok(())
}

fn phrase(cause: &str) -> &'static str {
    match cause {
        "fault" => "When aiq loses a worker to its own fault",
        "build" => "When a build stops twice",
        "review" => "When a review stops twice",
        "gate-red" => "When the gate is red twice",
        "finish" => "When finish is refused twice",
        "question" => "When a builder asks this",
        _ => "When this stop comes back",
    }
}

/// A narrow decisions-file line for each answer the owner gave to a stop
/// triage left with them: offered to copy and edit, never written by aiq.
pub fn suggest(repo: &Repo) -> Result<Vec<Value>> {
    let left = events(repo, "owner")?;
    let mut out: Vec<Value> = Vec::new();
    for (at, id, d) in events(repo, "answered")? {
        if out.iter().any(|s| s["id"] == id.as_str()) {
            continue;
        }
        let Some((_, _, t)) = left.iter().find(|(a, i, _)| *i == id && *a <= at) else {
            continue;
        };
        let stop = t["stop"].as_str().unwrap_or("");
        let cause = crate::triage::cause(stop).unwrap_or("");
        let what: String = stop
            .trim_end()
            .trim_end_matches("wake: owner")
            .trim_end()
            .chars()
            .take(100)
            .collect();
        let answer = d["reason"].as_str().unwrap_or("").trim();
        out.push(json!({"id": id, "at_ms": at,
            "line": format!("- {} ({what}): {answer}", phrase(cause)),
            "from": format!("your answer on {id}: {answer}")}));
    }
    Ok(out)
}
