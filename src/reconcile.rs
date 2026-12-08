//! What git already says about an issue: its `Issue-ID` merge on main, its
//! merge waiting in the publish queue, whether the task tip is still the
//! submitted commit; and the last step of an integration (ait done and the
//! cleanup), which a later tick repeats if it stopped half-way.

use crate::ait::{self, Ait};
use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::{events, git, proof, queue};
use serde_json::{Value, json};
use std::path::Path;

pub fn task_branch(cfg: &Config, id: &str) -> String {
    cfg.get("task_branch", "task/{id}").replace("{id}", id)
}

/// The sha of `id`'s merge on main's first-parent history, if any.
pub fn merged_on_main(repo: &Repo, cfg: &Config, id: &str) -> Result<Option<String>> {
    let grep = format!("--grep=Issue-ID: {id}");
    let r = git::run(
        &repo.root,
        &[
            "log",
            &repo.main_ref(cfg),
            "--first-parent",
            "--merges",
            "-F",
            &grep,
            "-z",
            "--format=%H%n%B",
        ],
    )?;
    if !r.ok {
        return Err(AiqError::git(format!("git log failed: {}", r.stderr)));
    }
    for rec in git::split_z(&r.stdout) {
        if let Some((sha, msg)) = rec.split_once('\n')
            && proof::issue_id(msg).as_deref() == Some(id)
        {
            return Ok(Some(sha.trim().to_string()));
        }
    }
    Ok(None)
}

/// The issue ids whose merges wait in the publish queue: each entry is a
/// chain of one merge per issue on main's first-parent line (a batch is
/// queued as its last merge).
pub fn queued_ids(repo: &Repo, cfg: &Config) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let main = repo.main_ref(cfg);
    for e in queue::list(repo)? {
        let range = format!("{main}..{}", e.sha);
        let r = git::run(
            &repo.root,
            &["log", "--first-parent", "-z", "--format=%B", &range],
        )?;
        if !r.ok {
            return Err(AiqError::git(format!("git log failed: {}", r.stderr)));
        }
        for msg in git::split_z(&r.stdout) {
            if let Some(id) = proof::issue_id(&msg) {
                out.push(id);
            }
        }
    }
    Ok(out)
}

/// True when `tip` is the submitted commit `sub`, or `sub` with only clean
/// merges of main on top (the commit reviewed is the commit merged).
pub fn submitted_tip(root: &Path, main_ref: &str, sub: &str, tip: &str) -> Result<bool> {
    let mut c = tip.to_string();
    for _ in 0..1000 {
        if c == sub {
            return Ok(true);
        }
        let line = git::ok(root, &["rev-list", "--parents", "-n", "1", &c])?;
        let p: Vec<&str> = line.split_whitespace().skip(1).collect();
        if p.len() != 2 || !git::is_ancestor(root, p[1], main_ref)? {
            return Ok(false);
        }
        let r = git::run(root, &["merge-tree", "--write-tree", p[0], p[1]])?;
        let tree = r.out().lines().next().unwrap_or("").to_string();
        let own = git::ok(root, &["rev-parse", &format!("{c}^{{tree}}")])?;
        if !r.ok || tree != own {
            return Ok(false);
        }
        c = p[0].to_string();
    }
    Ok(false)
}

/// main's sha now, refusing if main went backwards from any sha read
/// before in this integration (`seen`, which it extends).
pub fn read_main(repo: &Repo, cfg: &Config, seen: &mut Vec<String>) -> Result<String> {
    let m = crate::publish::main_sha(repo, cfg)?;
    for s in seen.iter() {
        if *s != m && !git::is_ancestor(&repo.root, s, &m)? {
            return Err(AiqError::new(
                "REFUSED",
                format!(
                    "main was rewound during the integration (it is now {}, which lacks {}); nothing published",
                    short(&m),
                    short(s)
                ),
            ));
        }
    }
    if !seen.contains(&m) {
        seen.push(m.clone());
    }
    Ok(m)
}

pub fn short(s: &str) -> &str {
    s.get(..10).unwrap_or(s)
}

/// The done reviews of an issue with the session that closed each.
pub fn done_reviews(ait: &Ait, id: &str) -> Result<Vec<(Value, String)>> {
    let mut out = Vec::new();
    for r in ait.reviews(id)? {
        if ait::finished(&r) {
            let by = ait
                .closed_by(r["id"].as_str().unwrap_or(""))?
                .unwrap_or_default();
            out.push((r, by));
        }
    }
    Ok(out)
}

/// Once main has `merge`: `ait done` with the proof (unless the issue is
/// done already), then the task worktree and branch are removed.
pub fn complete(ait: &Ait, repo: &Repo, cfg: &Config, id: &str, merge: &str) -> Result<Value> {
    let show = ait.show(id)?;
    let mut row = json!({"issue": id, "state": "done", "merge": merge});
    if !ait::finished(&show["issue"]) {
        let criteria = show["criteria"].as_array().cloned().unwrap_or_default();
        let summary = proof::proof(&criteria, &done_reviews(ait, id)?);
        ait.done(id, &summary).map_err(|e| {
            AiqError::new(
                "AIT",
                format!(
                    "{id} is merged on main as {}, but closing it failed: {}",
                    short(merge),
                    e.message
                ),
            )
            .next("fix that; the next aiq tick only closes it and cleans up")
        })?;
        events::append(repo, Some(id), "done", "done", json!({"merge": merge}))?;
        crate::repairs::record(repo, &show, merge)?;
    }
    row["cleanup"] = json!(cleanup(repo, cfg, id));
    Ok(row)
}

/// Removes the task worktree and branch; returns what it could not remove.
fn cleanup(repo: &Repo, cfg: &Config, id: &str) -> Vec<String> {
    let branch = task_branch(cfg, id);
    let full = format!("refs/heads/{branch}");
    let mut kept = Vec::new();
    // Once the work is on main, what the build left in the folder (its
    // output, a large project's assets) is not worth keeping it for.
    let merged = match git::commit(&repo.root, &full) {
        Ok(Some(tip)) => git::is_ancestor(&repo.root, &tip, &repo.main_ref(cfg)).unwrap_or(false),
        Ok(None) => true,
        Err(_) => false,
    };
    if let Ok(wts) = git::worktrees(&repo.root) {
        let dir = std::fs::canonicalize(repo.worktrees_dir(cfg).join(format!("task-{id}"))).ok();
        for w in wts.iter().filter(|w| {
            w.branch.as_deref() == Some(full.as_str())
                || (dir.is_some() && std::fs::canonicalize(&w.path).ok() == dir)
        }) {
            let p = w.path.to_string_lossy().to_string();
            let mut args = vec!["worktree", "remove"];
            if merged {
                args.push("--force");
            }
            args.push(&p);
            match git::run(&repo.root, &args) {
                Ok(r) if r.ok => {}
                Ok(r) => kept.push(format!("worktree {p} kept: {}", r.stderr)),
                Err(e) => kept.push(format!("worktree {p} kept: {}", e.message)),
            }
        }
    }
    let main_ref = repo.main_ref(cfg);
    match git::commit(&repo.root, &full) {
        Ok(Some(tip)) => match git::is_ancestor(&repo.root, &tip, &main_ref) {
            Ok(true) => {
                if let Ok(r) = git::run(&repo.root, &["branch", "-q", "-D", &branch])
                    && !r.ok
                {
                    kept.push(format!("branch {branch} kept: {}", r.stderr));
                }
            }
            _ => kept.push(format!("branch {branch} kept: it has commits main lacks")),
        },
        Ok(None) => {}
        Err(e) => kept.push(e.message),
    }
    kept
}

/// Task worktrees left behind by earlier publishes (APP-7-05's was kept:
/// "Filename too long"): each tick removes the folder and branch of an
/// issue aiq closed since its last build. Rows only for what it touched.
pub fn sweep_worktrees(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let base = std::fs::canonicalize(repo.worktrees_dir(cfg)).ok();
    let Some(base) = base else {
        return Ok(Vec::new());
    };
    let c = crate::db::open()?;
    let mut rows = Vec::new();
    for w in git::worktrees(&repo.root)? {
        let Some(id) = w
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("task-"))
            .map(str::to_string)
        else {
            continue;
        };
        if std::fs::canonicalize(&w.path)
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            != Some(base.clone())
        {
            continue;
        }
        let tried = format!("sweep_kept:{id}");
        if !closed_since_last_build(&c, &repo.project, &id)?
            || crate::db::kv_get(&c, &repo.project, &tried)?.is_some()
        {
            continue;
        }
        let kept = cleanup(repo, cfg, &id);
        let at = w.path.to_string_lossy().to_string();
        if kept.is_empty() {
            events::append(
                repo,
                Some(&id),
                "cleanup",
                "removed",
                json!({"worktree": at}),
            )?;
            rows.push(json!({"issue": id, "state": "cleaned", "worktree": at}));
        } else {
            // Said once; it is not tried again every tick.
            crate::db::kv_set(&c, &repo.project, &tried, "1")?;
            events::append(
                repo,
                Some(&id),
                "cleanup",
                "kept",
                json!({"worktree": at, "kept": kept}),
            )?;
        }
    }
    Ok(rows)
}

/// aiq closed `id` (its `done` event) after its last build started, and no
/// build of it is open.
fn closed_since_last_build(c: &rusqlite::Connection, project: &str, id: &str) -> Result<bool> {
    use crate::db::Db;
    let done: Option<i64> = c
        .query_row(
            "SELECT MAX(at_ms) FROM events WHERE project = ?1 AND issue = ?2
             AND kind = 'done' AND to_state = 'done'",
            rusqlite::params![project, id],
            |r| r.get(0),
        )
        .db()?;
    let Some(done) = done else {
        return Ok(false);
    };
    let later: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND issue = ?2 AND kind = 'build'
             AND (started > ?3 OR state IN ('starting', 'running', 'paused'))",
            rusqlite::params![project, id, done],
            |r| r.get(0),
        )
        .db()?;
    Ok(later == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_closed_issue_with_no_later_build_is_swept() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE jobs (id INTEGER PRIMARY KEY, project TEXT, kind TEXT, issue TEXT,
               state TEXT, started INTEGER);
             CREATE TABLE events (project TEXT, issue TEXT, kind TEXT, to_state TEXT, at_ms INTEGER);
             INSERT INTO jobs(project, kind, issue, state, started) VALUES
               ('p', 'build', 'A-1', 'ok', 100), ('p', 'build', 'B-1', 'ok', 100),
               ('p', 'build', 'B-1', 'running', 300), ('p', 'build', 'C-1', 'running', 100);
             INSERT INTO events VALUES ('p', 'A-1', 'done', 'done', 200),
               ('p', 'B-1', 'done', 'done', 200);",
        )
        .unwrap();
        assert!(closed_since_last_build(&c, "p", "A-1").unwrap());
        // Reopened and building again.
        assert!(!closed_since_last_build(&c, "p", "B-1").unwrap());
        // Never closed.
        assert!(!closed_since_last_build(&c, "p", "C-1").unwrap());
    }
}
