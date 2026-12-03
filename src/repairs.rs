//! Verified-repair memory (design §16, item 25; slice S6). When an issue
//! that was refused lands (its gate green, its merge on main), aiq records
//! the cause, the refusal and the files the landed change touched, from
//! the notes and git; never a worker's own summary. A rework brief for the
//! same cause gets the three most relevant records (most files in common
//! with the branch being reworked, then the most recent), each as one
//! short line: the issue and its title, why it was refused, and the commit
//! it landed in, which the worker can `git show` when it needs more.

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

/// The most precedents a rework brief lists.
const PRECEDENTS: usize = 3;
/// The most characters of a precedent's refusal a brief quotes.
const REFUSAL_CHARS: usize = 160;

/// One precedent as a brief lists it: no file list (those ran to
/// kilobytes of paths per issue), the landing commit instead.
fn line(id: &str, v: &Value) -> String {
    let refusal = v["refusal"].as_str().unwrap_or("");
    // The cause is the same as the rework's own: keep only what follows it.
    let refusal = refusal
        .strip_prefix("finish refused [")
        .and_then(|r| r.split_once("]: ").map(|(_, t)| t))
        .unwrap_or(refusal);
    let first = refusal.lines().next().unwrap_or("").trim();
    let mut why: String = first.chars().take(REFUSAL_CHARS).collect();
    if first.chars().count() > REFUSAL_CHARS {
        why.push_str("...");
    }
    let merge = v["merge"].as_str().unwrap_or("");
    let short: String = merge.chars().take(10).collect();
    let landed = if short.is_empty() {
        "it later landed".to_string()
    } else {
        format!("it landed in {short} (`git show --stat {short}`)")
    };
    format!(
        "- {id} ({}): refused for {why}; {landed}",
        v["title"].as_str().unwrap_or("")
    )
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
    Ok(rank(rows, files, PRECEDENTS)
        .into_iter()
        .map(|(id, v)| line(&id, &v))
        .collect())
}

/// The "no progress" rule for rework (design §16, item 19): when a build
/// that follows a refusal changed none of the files (or, for a red gate,
/// none of the tests) the refusal named, why. `None` when there was no
/// refusal, it named nothing aiq can check, the rework touched it, or the
/// owner answered after the refusal.
pub fn no_progress(repo: &Repo, show: &Value, tip: &str) -> Result<Option<String>> {
    let notes: Vec<&str> = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
        .collect();
    let Some(r) = notes
        .iter()
        .rposition(|b| b.starts_with("finish refused ["))
    else {
        return Ok(None);
    };
    let Some(prev) = notes[..r]
        .iter()
        .rev()
        .find_map(|b| b.strip_prefix("submitted ").map(str::trim))
    else {
        return Ok(None);
    };
    let refusal = notes[r];
    // The owner answered after the refusal: their answer settles it, and
    // the rework may follow it anywhere.
    if notes[r + 1..]
        .iter()
        .any(|b| b.starts_with("answer:") || b.starts_with("owner:"))
    {
        return Ok(None);
    }
    let cause = proof::refusal_cause(refusal).unwrap_or_default();
    // A send-back over test key names asks for new evidence, not new code.
    if cause == "evidence-keys" {
        return Ok(None);
    }
    let exists = |rev: &str, p: &str| -> Result<bool> {
        Ok(git::run(&repo.root, &["cat-file", "-e", &format!("{rev}:{p}")])?.ok)
    };
    let mut paths = Vec::new();
    let mut tests = Vec::new();
    for w in refusal.split(|c: char| c.is_whitespace() || ",;()[]\"'`".contains(c)) {
        let w = w.trim_end_matches(['.', ':']);
        let p = match w.rsplit_once(':') {
            Some((p, n)) if n.chars().all(|c| c.is_ascii_digit()) => p,
            _ => w,
        };
        if p.len() < 3 || p.starts_with('-') {
            continue;
        }
        if exists(prev, p)? || exists(tip, p)? {
            paths.push(p.to_string());
        } else if matches!(cause.as_str(), "gate-red") && p.contains('.') && !p.contains('/') {
            tests.push(p.to_string());
        }
    }
    if paths.is_empty() && tests.is_empty() {
        return Ok(None);
    }
    let changed: Vec<String> = git::ok(&repo.root, &["diff", "--name-only", prev, tip])?
        .lines()
        .map(str::to_string)
        .collect();
    let touched = paths.iter().any(|p| changed.contains(p))
        || tests.iter().any(|t| crate::mainred::touches(t, &changed));
    if touched {
        return Ok(None);
    }
    let named: Vec<String> = paths.into_iter().chain(tests).take(5).collect();
    Ok(Some(format!(
        "no progress: the rework after the [{cause}] refusal changed none of what it named ({})",
        named.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_precedent_is_one_short_line_with_its_landing_commit() {
        // As job 236's brief had them: thousands of changed paths and a long
        // refusal. The brief keeps the title, the reason and the commit.
        let files: Vec<String> = (0..400)
            .map(|i| format!("src/Game/Systems/Feature{i}/Handler{i}.cs"))
            .collect();
        let v = json!({"title": "Add the lore index", "files": files,
            "refusal": format!("finish refused [review]: tests do not run the index; findings:\n{}", "x".repeat(250)),
            "merge": "0123456789abcdef0123456789abcdef01234567"});
        let l = line("LOR-3", &v);
        assert_eq!(
            l,
            "- LOR-3 (Add the lore index): refused for tests do not run the index; findings:; \
             it landed in 0123456789 (`git show --stat 0123456789`)"
        );
        // Three precedents stay well under a kilobyte together.
        assert!(3 * line("LOR-3", &v).len() < 1000, "{l}");
        let long = json!({"title": "t", "refusal": "y".repeat(400), "merge": ""});
        let l = line("A-1", &long);
        assert!(l.ends_with("...; it later landed") && l.len() < 220, "{l}");
    }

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
