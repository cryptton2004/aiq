//! What happens to a conflict a refine job resolved: the merge is committed,
//! the project's quick check runs on it as on a finished build, and only
//! then is it the submitted commit. The commit is kept in the job's data
//! (`merged`), so a restart goes on from there.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::recheck::prequeue;
use crate::{events, git, integrate, reconcile, submission};

use super::broken;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub enum Done {
    /// Its outcome is written.
    Row(Value),
    /// The quick check is not over.
    Checking(Value),
    /// The issue left the submission it resolved the conflict of.
    Superseded(String),
    /// The conflict is not resolved.
    Failed(String),
}

/// Whether aiq still checks a conflict it resolved for `id`: neither a gate
/// nor `aiq land-now` takes it meanwhile.
pub fn open(repo: &Repo, id: &str) -> Result<bool> {
    db::open()?
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM jobs WHERE project = ?1 AND kind = 'refine'
             AND issue = ?2 AND state = 'exited' AND json_extract(data, '$.merged') IS NOT NULL)",
            params![repo.project, id],
            |r| r.get(0),
        )
        .db()
}

fn keep(job: i64, key: &str, v: &Value) -> Result<()> {
    db::open()?
        .execute(
            "UPDATE jobs SET state = 'exited', data = json_set(data, ?1, json(?2)) WHERE id = ?3",
            params![format!("$.{key}"), v.to_string(), job],
        )
        .db()?;
    Ok(())
}

/// Takes the resolved conflict of job `job` (data `d`) as far as it goes now.
pub fn finish(ait: &Ait, repo: &Repo, cfg: &Config, id: &str, job: i64, d: &Value) -> Result<Done> {
    let dir = PathBuf::from(d["dir"].as_str().unwrap_or(""));
    let show = ait.fresh(&["show", id, "--notes", "1000"])?;
    let now = integrate::submitted(repo, &show)?;
    // The same commit submitted again is another submission. A job started
    // before that was kept has only the commit to go by.
    let anew = now
        .as_ref()
        .is_some_and(|s| d["sub_note"].is_string() && d["sub_note"] != submission::note(s));
    let now = now.map(|s| s.sha);
    let known = d["merged"].as_str();
    let same = now.as_deref() == d["sub"].as_str() || (known.is_some() && now.as_deref() == known);
    if !same || anew || show["issue"]["state"] != "in_review" {
        if known.is_none() {
            let _ = git::run(&dir, &["merge", "--abort"]);
        }
        return Ok(Done::Superseded(
            "the issue was submitted again or left review meanwhile".to_string(),
        ));
    }
    let merged = match known {
        Some(m) => m.to_string(),
        None => match commit(cfg, id, job, d, &dir)? {
            Ok(m) => {
                crate::jobs::fault("after_refine_commit");
                keep(job, "merged", &json!(m))?;
                m
            }
            Err(why) => return Ok(Done::Failed(why)),
        },
    };
    let (tip, main) = (
        d["tip"].as_str().unwrap_or(""),
        d["main"].as_str().unwrap_or(""),
    );
    let paths: Vec<String> = serde_json::from_value(d["paths"].clone()).unwrap_or_default();
    let branch = reconcile::task_branch(cfg, id);
    let result = d["engine_result"]["result"].as_str().unwrap_or("");
    // A file, not a folder (an empty path is the root folder).
    let in_a_tree = |file: &str| {
        [merged.as_str(), tip, main].iter().any(|c| {
            git::ok(&repo.root, &["cat-file", "-t", &format!("{c}:{file}")])
                .is_ok_and(|t| t.trim() == "blob")
        })
    };
    // The refine job may have named the file and its error: no check or
    // gate is needed to learn that. The merge stays on the branch.
    let bad = match broken::proven(result, in_a_tree) {
        Some(said) => Some(format!("the merged result does not build: {said}")),
        None => {
            if let Some(mut r) = prequeue::hold(repo, cfg, job, id, d, &merged, &show)? {
                r["kind"] = json!("refine");
                return Ok(Done::Checking(r));
            }
            // The check may have ended just now.
            let d = &data(job)?;
            if again(job, d)? {
                let why = "its check stopped without a result and is run once more";
                return Ok(Done::Checking(
                    json!({"issue": id, "kind": "refine", "job": job,
                    "state": "held", "sha": merged, "reason": why}),
                ));
            }
            prequeue::refusal(cfg, d, &merged)
        }
    };
    crate::isolate::writing(job)?;
    if let Some(said) = bad {
        events::append(
            repo,
            Some(id),
            "refine",
            "broken",
            json!({"job": job, "sha": merged, "reason": said}),
        )?;
        let msg = format!(
            "main is merged into {branch} ({}), but {said}; fix it on the branch, re-verify, \
             submit again",
            reconcile::short(&merged)
        );
        let mut r = integrate::rework(ait, repo, cfg, id, "broken-merge", &msg, false)?;
        r["kind"] = json!("refine");
        r["job"] = json!(job);
        return Ok(Done::Row(r));
    }
    let wider = outside(&dir, d["marked"].as_str().unwrap_or(""), &merged, &paths)?;
    // The builder's claim is released once it submits, so aiq records the
    // merge as the submitted commit's successor (integrate::submitted).
    crate::submission::refined(repo, id, &show, &merged, wider.is_empty())?;
    // Recorded before a restart: the note is there, or is not missed.
    if now.as_deref() != known {
        ait.note(
            id,
            &format!(
                "refine job {job} merged main into {branch} ({}){}",
                paths.join(", "),
                if wider.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; it changed more than the conflict ({}), so it is reviewed again",
                        wider.join(", ")
                    )
                }
            ),
        )?;
    }
    let review = if wider.is_empty() {
        Value::Null
    } else {
        crate::submission::review(ait, repo, cfg, id, false)?.0["issue"]["id"].clone()
    };
    events::append(
        repo,
        Some(id),
        "refine",
        "resolved",
        json!({"job": job, "sha": merged, "paths": paths, "outside": wider,
            "unproven": broken::lines(result).next().map(|l| crate::output::line(l, 300))}),
    )?;
    Ok(Done::Row(
        json!({"issue": id, "kind": "refine", "job": job, "state": "refined",
        "sha": merged, "outside": wider, "review": review}),
    ))
}

/// Commits the merge the job left in progress, or finds the one committed
/// before a restart; `Err(why)` when the conflict is not resolved.
fn commit(
    cfg: &Config,
    id: &str,
    job: i64,
    d: &Value,
    dir: &Path,
) -> Result<std::result::Result<String, String>> {
    let (tip, main) = (
        d["tip"].as_str().unwrap_or(""),
        d["main"].as_str().unwrap_or(""),
    );
    let paths: Vec<String> = serde_json::from_value(d["paths"].clone()).unwrap_or_default();
    let head = git::ok(dir, &["rev-parse", "HEAD"])?.trim().to_string();
    if joins(dir, &head, tip, main)? {
        return Ok(Ok(head));
    }
    if git::run(dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?
        .out()
        .trim()
        != main
    {
        return Ok(Err("the merge is no longer in progress".to_string()));
    }
    for p in &paths {
        let text = std::fs::read_to_string(dir.join(p)).unwrap_or_default();
        if text
            .lines()
            .any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> "))
        {
            return Ok(Err(format!("conflict markers remain in {p}")));
        }
    }
    git::ok(dir, &["add", "-A"])?;
    let branch = reconcile::task_branch(cfg, id);
    let msg = format!(
        "Merge {} into {branch} (aiq refine job {job})",
        cfg.main_branch
    );
    let r = git::run(
        dir,
        &["commit", "-q", "--no-verify", "--no-edit", "-m", &msg],
    )?;
    if !r.ok {
        return Ok(Err(format!(
            "the merge could not be committed: {}",
            r.stderr.trim()
        )));
    }
    let merged = git::ok(dir, &["rev-parse", "HEAD"])?.trim().to_string();
    if !joins(dir, &merged, tip, main)? {
        return Ok(Err(
            "the merge commit does not join the tip and main".to_string()
        ));
    }
    Ok(Ok(merged))
}

fn joins(dir: &Path, commit: &str, tip: &str, main: &str) -> Result<bool> {
    let parents = git::ok(dir, &["rev-list", "--parents", "-n", "1", commit])?;
    Ok(parents.split_whitespace().skip(1).eq([tip, main]))
}

fn data(job: i64) -> Result<Value> {
    let d: String = db::open()?
        .query_row("SELECT data FROM jobs WHERE id = ?1", params![job], |r| {
            r.get(0)
        })
        .db()?;
    Ok(serde_json::from_str(&d).unwrap_or(Value::Null))
}

/// Whether the check of `d` was lost and is asked for once more.
fn again(job: i64, d: &Value) -> Result<bool> {
    let lost = d["precheck"]["why"].as_str() == Some(prequeue::LOST);
    if !lost || d["checked_again"] == true {
        return Ok(false);
    }
    // Both in one write: a crash between them would lose the second run.
    db::open()?
        .execute(
            "UPDATE jobs SET data = json_set(data, '$.checked_again', json('true'),
             '$.precheck', json('null')) WHERE id = ?1",
            params![job],
        )
        .db()?;
    Ok(true)
}

/// Does `resolved` keep every line of `marked` outside its conflict
/// regions, in order, changing only what lay between the markers?
fn keeps_outside(marked: &str, resolved: &str) -> bool {
    if !marked.lines().any(|l| l.starts_with("<<<<<<< ")) {
        return marked == resolved;
    }
    let mut fixed: Vec<String> = vec![String::new()];
    let mut inside = false;
    for l in marked.split_inclusive('\n') {
        if !inside && l.starts_with("<<<<<<< ") {
            inside = true;
        } else if inside && l.starts_with(">>>>>>> ") {
            inside = false;
            fixed.push(String::new());
        } else if !inside && let Some(f) = fixed.last_mut() {
            f.push_str(l);
        }
    }
    let n = fixed.len();
    let mut at = 0;
    for (i, f) in fixed.iter().enumerate() {
        let found = if i == 0 {
            resolved.starts_with(f.as_str()).then_some(0)
        } else if i == n - 1 {
            (resolved.len() >= at + f.len() && resolved.ends_with(f.as_str()))
                .then(|| resolved.len() - f.len())
        } else {
            resolved[at..].find(f.as_str()).map(|p| p + at)
        };
        match found {
            Some(p) => at = p + f.len(),
            None => return false,
        }
    }
    true
}

/// Paths the resolution `merged` changed outside the conflicted hunks.
fn outside(dir: &Path, marked: &str, merged: &str, paths: &[String]) -> Result<Vec<String>> {
    let diff = git::ok(dir, &["diff", "--name-only", marked, merged])?;
    let mut out = Vec::new();
    for p in diff.lines().filter(|p| !p.is_empty()) {
        let ok = paths.iter().any(|c| c == p) && {
            let a = git::run(dir, &["show", &format!("{marked}:{p}")])?;
            let b = git::run(dir, &["show", &format!("{merged}:{p}")])?;
            a.ok && b.ok && keeps_outside(&a.out(), &b.out())
        };
        if !ok {
            out.push(p.to_string());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::keeps_outside;

    #[test]
    fn only_the_conflict_may_change() {
        let marked = "a\n<<<<<<< main\nx\n=======\ny\n>>>>>>> tip\nb\n";
        assert!(keeps_outside(marked, "a\nxy\nb\n"));
        assert!(keeps_outside(marked, "a\nb\n"));
        assert!(!keeps_outside(marked, "A\nxy\nb\n"));
        assert!(!keeps_outside(marked, "a\nxy\nb\nc\n"));
        assert!(keeps_outside(
            "<<<<<<< m\nx\n=======\ny\n>>>>>>> t\n",
            "z\n"
        ));
    }
}
