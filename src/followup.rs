//! Review points left for later. A reviewer writes a point that breaks no
//! criterion, test, wiring or rule (style, naming, a could-be-better) on a
//! `followup:` line; it never fails the change. Such points, and the
//! `finding:` lines of a passing review, are filed as one follow-up issue
//! per reviewed issue (state `idea`, discovered from it), so they neither
//! block the merge nor get lost in a note on the closed review. Review
//! after review raised a new nit each round, and one issue was refused four
//! times while every earlier finding was fixed (2026-12-13).
//!
//! Filing never fails the review: a tracker that refuses leaves the points
//! in the review's note and the reason in the event.

use crate::ait::Ait;
use crate::config::Repo;
use crate::db;
use crate::error::Result;
use serde_json::{Value, json};

fn key(issue: &str) -> String {
    format!("followup:{issue}")
}

/// The follow-up issue's body for `issue`'s `points`.
pub fn body(issue: &str, points: &[String]) -> String {
    let list: String = points.iter().map(|p| format!("\n- {p}")).collect();
    format!(
        "The blind review of {issue} left these points for later; they did not block its \
         merge:{list}"
    )
}

/// Files `points` for `issue`: a new follow-up issue the first time, a note
/// on it after. Returns the follow-up's id, or why it could not be filed.
pub fn file(ait: &Ait, repo: &Repo, issue: &str, points: &[String]) -> Result<Value> {
    if points.is_empty() {
        return Ok(Value::Null);
    }
    let c = db::open()?;
    if let Some(id) = db::kv_get(&c, &repo.project, &key(issue))? {
        let list: String = points.iter().map(|p| format!("\n- {p}")).collect();
        return Ok(
            match ait.note(&id, &format!("more review points from {issue}:{list}")) {
                Ok(_) => json!({"followup": id}),
                Err(e) => json!({"followup": id, "error": e.message}),
            },
        );
    }
    let prefix = issue.split('-').next().unwrap_or(issue);
    let title = format!("Follow up on {issue}: review points left for later");
    let text = body(issue, points);
    let mut a = vec![
        "add",
        prefix,
        &title,
        "--body",
        &text,
        "--state",
        "idea",
        "--discovered-from",
        issue,
    ];
    if crate::overview::has(ait, "group-auto") {
        a.extend(["--group", "auto"]);
    }
    Ok(match ait.call(&a) {
        Ok(v) => {
            let id = v["issue"]["id"].as_str().unwrap_or("").to_string();
            if !id.is_empty() {
                db::kv_set(&c, &repo.project, &key(issue), &id)?;
            }
            json!({"followup": id})
        }
        Err(e) => json!({"error": e.message}),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_body_lists_each_point_under_the_issue() {
        let b = super::body(
            "APP-1-01",
            &["a.rs:3 | name it x".into(), "b.rs:9 | y".into()],
        );
        assert!(b.starts_with("The blind review of APP-1-01 left"), "{b}");
        assert!(
            b.ends_with("merge:\n- a.rs:3 | name it x\n- b.rs:9 | y"),
            "{b}"
        );
    }
}
