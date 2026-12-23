//! One picture of the tracker for the dashboard: `ait overview --json`
//! when this ait lists the `overview` feature (one call, one snapshot),
//! else the same shape built from the older calls (a list per state, a
//! show per issue whose notes matter, a review list per issue in review,
//! the activity of each idea). Every view reads only this shape.

use crate::ait::Ait;
use crate::config::Config;
use crate::error::Result;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

/// The note prefixes the views look for.
const NOTES: [&str; 4] = ["question:", "answer:", "finish ", "submitted "];
/// Issues per state.
const LIMIT: &str = "100";
const STATES: [&str; 6] = [
    "blocked",
    "decision",
    "in_review",
    "ready",
    "idea",
    "planned",
];

/// The features `ait version --json` lists, asked once per ait command.
pub fn has(ait: &Ait, feature: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    let key = format!("{:?}", ait.words());
    let seen = SEEN.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(m) = seen.lock()
        && let Some(f) = m.get(&key)
    {
        return f.iter().any(|x| x == feature);
    }
    let Ok(v) = ait.call(&["version"]) else {
        return false; // not remembered: ait may be back next time
    };
    let f: Vec<String> = v["features"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    let yes = f.iter().any(|x| x == feature);
    if let Ok(mut m) = seen.lock() {
        m.insert(key, f);
    }
    yes
}

/// The arguments of the one overview call (also the cache's head check).
pub fn args() -> Vec<&'static str> {
    vec![
        "overview",
        "--limit",
        LIMIT,
        "--notes-match",
        "question:,answer:,finish ,submitted ",
    ]
}

pub fn get(ait: &Ait) -> Result<Value> {
    if has(ait, "overview") {
        return ait.call(&args());
    }
    fallback(ait)
}

/// Every open issue with its newest notes that begin with `prefixes`, by id,
/// from one call; `None` when this ait has no overview.
pub fn noted(ait: &Ait, prefixes: &str) -> Result<Option<HashMap<String, Value>>> {
    if !has(ait, "overview") {
        return Ok(None);
    }
    let most = crate::ait_snap::MOST.to_string();
    let ov = ait.call(&["overview", "--limit", &most, "--notes-match", prefixes])?;
    let rows = ov["issues"].as_array().cloned().unwrap_or_default();
    Ok(Some(
        rows.into_iter()
            .filter_map(|i| Some((i["id"].as_str()?.to_string(), i)))
            .collect(),
    ))
}

/// The issues with a child that is not dropped, from one call; `None` when
/// the list is full and may leave one out.
pub fn parents(ait: &Ait) -> Result<Option<HashSet<String>>> {
    let most = crate::ait_snap::MOST;
    let all = ait.call(&["list", "--all", "--limit", &most.to_string()])?["issues"].take();
    let all = all.as_array().cloned().unwrap_or_default();
    Ok((all.len() < most).then(|| all.iter().filter_map(parent).collect()))
}

fn parent(k: &Value) -> Option<String> {
    let live = k["state"] != "dropped";
    live.then(|| k["parent"].as_str().map(str::to_string))?
}

/// Whether `id` is one of `parents`, asked of ait when those are unknown.
pub fn is_parent(ait: &Ait, parents: Option<&HashSet<String>>, id: &str) -> Result<bool> {
    if let Some(p) = parents {
        return Ok(p.contains(id));
    }
    Ok(ait.call(&["list", "--parent", id, "--all"])?["issues"]
        .as_array()
        .is_some_and(|a| a.iter().any(|k| parent(k).is_some())))
}

/// Whether the issue may have an open question. Notes of the same second
/// have no order here, so a tie says yes and the reader looks at the notes.
pub fn may_ask(i: &Value) -> bool {
    let at = |k: &str| i["notes"][k]["at"].as_str().map(str::to_string);
    match (at("question:"), at("answer:")) {
        (None, _) => false,
        (_, None) => true,
        (Some(q), Some(a)) => a <= q,
    }
}

/// The issues of the overview in `state`, in ait's order.
pub fn issues<'a>(ov: &'a Value, state: &'a str) -> impl Iterator<Item = &'a Value> {
    ov["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(move |i| i["state"] == state)
}

/// The open question on an issue: its newest `question:` note with no
/// `answer:` note since.
pub fn open_question(i: &Value) -> Option<String> {
    let q = &i["notes"]["question:"];
    let body = q["body"].as_str()?;
    let a = &i["notes"]["answer:"];
    let answered = a["at"]
        .as_str()
        .is_some_and(|at| at >= q["at"].as_str().unwrap_or(""));
    (!answered).then(|| body.to_string())
}

/// The protected-path hold on an issue in review, from its newest
/// `finish ` note.
pub fn protected_hold(i: &Value) -> Option<String> {
    let b = i["notes"]["finish "]["body"].as_str()?;
    (b.starts_with("finish held: ") && b.contains("protected path"))
        .then(|| b.trim_start_matches("finish held: ").to_string())
}

/// An idea an agent session filed that the owner has not moved yet.
pub fn unpromoted(cfg: &Config, i: &Value) -> Option<String> {
    if cfg.on("auto_promote") {
        return None;
    }
    let by = i["added_by"].as_str().unwrap_or("");
    if !crate::guard::is_agent(cfg, by) {
        return None;
    }
    let owner_moved = i["state_moved_by"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|s| !crate::guard::is_agent(cfg, s.as_str().unwrap_or("")));
    (!owner_moved).then(|| format!("{by} filed it: the owner promotes agent ideas"))
}

/// The overview's shape from older ait calls.
fn fallback(ait: &Ait) -> Result<Value> {
    let mut out = Vec::new();
    let mut counts = Map::new();
    for state in STATES {
        let list = ait.list(state)?;
        counts.insert(state.into(), json!(list.len()));
        for (n, i) in list.into_iter().enumerate() {
            let mut x = i.clone();
            let id = i["id"].as_str().unwrap_or("").to_string();
            let review = i["type"] == "review";
            let wants_notes = state == "in_review" || (state == "ready" && !review && n < 30);
            if wants_notes {
                x["notes"] = newest_notes(&ait.show(&id)?);
            }
            if state == "in_review" {
                x["reviews"] =
                    json!(ait.call(&["list", "--parent", &id, "--type", "review", "--all"])?
                    ["issues"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default());
            }
            if (state == "idea" || state == "planned") && n < 30 {
                let v = ait.call(&["activity", "--issue", &id, "--limit", "500"])?;
                let evs = v["events"].as_array().cloned().unwrap_or_default();
                x["added_by"] = evs
                    .iter()
                    .find(|e| e["action"] == "add")
                    .map_or(Value::Null, |e| e["session"].clone());
                x["state_moved_by"] = json!(
                    evs.iter()
                        .filter(|e| e["action"] == "state")
                        .map(|e| e["session"].clone())
                        .collect::<Vec<_>>()
                );
            }
            out.push(x);
        }
    }
    let claimed = ait.call(&["list", "--claimed", "--limit", "500"])?;
    for i in claimed["issues"].as_array().into_iter().flatten() {
        if !out.iter().any(|o| o["id"] == i["id"]) {
            out.push(i.clone());
        }
    }
    Ok(json!({"counts": counts, "next": ait.next(None)?, "issues": out}))
}

/// The newest note of each prefix on a `show` answer.
fn newest_notes(show: &Value) -> Value {
    let mut m = Map::new();
    for p in NOTES {
        let n = show["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .rfind(|n| n["body"].as_str().is_some_and(|b| b.starts_with(p)));
        m.insert(
            p.into(),
            n.map_or(Value::Null, |n| {
                json!({"body": n["body"], "at": n["at"].as_str().or(n["created_at"].as_str()), "session": n["session"]})
            }),
        );
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_closes_the_question_before_it() {
        let i = |q: &str, a: Option<&str>| {
            json!({"notes": {"question:": {"body": "question: which?", "at": q},
                "answer:": a.map(|a| json!({"body": "answer: this", "at": a}))}})
        };
        assert!(open_question(&i("2026-12-01T10:00:00Z", None)).is_some());
        assert!(open_question(&i("2026-12-01T10:00:00Z", Some("2026-12-01T09:00:00Z"))).is_some());
        assert!(open_question(&i("2026-12-01T10:00:00Z", Some("2026-12-01T10:05:00Z"))).is_none());
        assert!(open_question(&json!({"notes": {}})).is_none());
        // Asked again in the second of the last answer: looked at, not lost.
        let same = "2026-12-01T10:00:00Z";
        assert!(may_ask(&i(same, Some(same))) && may_ask(&i(same, None)));
        assert!(!may_ask(&i(same, Some("2026-12-01T10:05:00Z"))));
        assert!(!may_ask(&json!({"notes": {}})));
    }
}
