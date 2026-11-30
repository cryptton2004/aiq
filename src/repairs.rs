//! Verified-repair memory (design §16, item 25; slice S6). When an issue
//! that was refused lands (its gate green, its merge on main), aiq records
//! the cause, the refusal and the files the landed change touched, from
//! the notes and git; never a worker's own summary. A rework brief for the
//! same cause gets the three most relevant records: most files in common
//! with the branch being reworked, then the most recent.

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use crate::{events, git, proof};
use rusqlite::params;
use serde_json::{Value, json};

/// Records each refusal cause `id` overcame, once it is merged as `merge`.
pub fn record(repo: &Repo, show: &Value, merge: &str) -> Result<()> {
    let id = show["issue"]["id"].as_str().unwrap_or("");
    let mut causes: Vec<(String, String)> = Vec::new();
    for b in show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
    {
        if let Some(cause) = proof::refusal_cause(b) {
            causes.retain(|(c, _)| *c != cause);
            causes.push((cause, b.chars().take(300).collect()));
        }
    }
    if causes.is_empty() {
        return Ok(());
    }
    let files: Vec<String> = git::ok(
        &repo.root,
        &["diff", "--name-only", &format!("{merge}^1"), merge],
    )?
    .lines()
    .map(str::to_string)
    .collect();
    for (cause, refusal) in causes {
        events::append(
            repo,
            Some(id),
            "repair",
            &cause,
            json!({"title": show["issue"]["title"], "refusal": refusal, "files": files, "merge": merge}),
        )?;
    }
    Ok(())
}

/// The ranking: most files in common, then the most recent (input order).
fn rank(records: Vec<(String, Value)>, files: &[String], n: usize) -> Vec<(String, Value)> {
    let common = |v: &Value| {
        v["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| files.iter().any(|x| f == &x.as_str()))
            .count()
    };
    let mut r: Vec<(usize, usize, (String, Value))> = records
        .into_iter()
        .enumerate()
        .map(|(i, rec)| (common(&rec.1), i, rec))
        .collect();
    r.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    r.into_iter().take(n).map(|(_, _, rec)| rec).collect()
}

/// Up to three records of `cause` from other issues, for a rework brief.
pub fn relevant(repo: &Repo, cause: &str, not: &str, files: &[String]) -> Result<Vec<String>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT issue, data FROM events WHERE project = ?1 AND kind = 'repair' AND to_state = ?2
             AND issue IS NOT ?3 ORDER BY seq DESC LIMIT 200",
        )
        .db()?;
    let rows: Vec<(String, Value)> = st
        .query_map(params![repo.project, cause, not], |r| {
            let d: String = r.get(1)?;
            Ok((
                r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                serde_json::from_str(&d).unwrap_or(Value::Null),
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rank(rows, files, 3)
        .into_iter()
        .map(|(id, v)| {
            let f: Vec<&str> = v["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            format!(
                "- {id} ({}) was refused ({}) and then landed changing: {}",
                v["title"].as_str().unwrap_or(""),
                v["refusal"].as_str().unwrap_or(""),
                f.join(", ")
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_files_in_common_then_most_recent() {
        let rec = |id: &str, f: &[&str]| (id.to_string(), json!({"files": f}));
        let got = rank(
            vec![
                rec("new", &["x"]),
                rec("mid", &["a", "b"]),
                rec("old", &["a"]),
                rec("older", &["z"]),
            ],
            &["a".to_string(), "b".to_string()],
            3,
        );
        let ids: Vec<&str> = got.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(ids, ["mid", "old", "new"]);
    }
}
