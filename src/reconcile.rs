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

/// The sha of `id`'s merge on main's first-parent history, if any that no
/// later revert there took back.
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
    let mut gone = None;
    for rec in git::split_z(&r.stdout) {
        if let Some((sha, msg)) = rec.split_once('\n')
            && proof::issue_id(msg).as_deref() == Some(id)
        {
            let sha = sha.trim().to_string();
            // Asked only for an issue that has a merge: most have none.
            if gone.is_none() {
                gone = Some(crate::revert::undone(repo, cfg)?);
            }
            if !gone.as_ref().is_some_and(|g| g.contains(&sha)) {
                return Ok(Some(sha));
            }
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
        crate::points::gaps::before_close(ait, repo, id)?;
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
    // Git's answer, for anyone who later asks whether it landed (once per
    // merge: a reopened issue that lands again says so again).
    let said = format!("landed on main: yes ({})", short(merge));
    let known = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|n| n["body"] == said.as_str());
    if !known {
        ait.note(id, &said)?;
    }
    let kept = cleanup(repo, cfg, id, true);
    let folders: Vec<&String> = kept.iter().filter(|k| k.starts_with("worktree ")).collect();
    if !folders.is_empty() {
        // Shown in `aiq status` (cleanup), as the tick's sweep does.
        events::append(
            repo,
            Some(id),
            "cleanup",
            "kept",
            json!({"worktree": "", "kept": folders}),
        )?;
    }
    row["cleanup"] = json!(kept);
    Ok(row)
}

/// Main has every commit of `id`'s task branch (or there is none). Once
/// the work is on main, what the build left in the folder (its output, a
/// large project's assets) is not worth keeping it for.
pub fn merged(repo: &Repo, cfg: &Config, id: &str) -> bool {
    crate::memo::fresh(|| merged_now(repo, cfg, id))
}

fn merged_now(repo: &Repo, cfg: &Config, id: &str) -> bool {
    let full = format!("refs/heads/{}", task_branch(cfg, id));
    match git::commit(&repo.root, &full) {
        Ok(Some(tip)) => git::is_ancestor(&repo.root, &tip, &repo.main_ref(cfg)).unwrap_or(false),
        Ok(None) => true,
        Err(_) => false,
    }
}

/// Removes the task worktree and branch; returns what it could not remove.
/// The worktree goes with `--force` once the branch is on main, or when
/// nothing in it differs but line endings (`core.autocrlf` makes files
/// look modified, and a plain remove refuses: issue #50).
pub fn cleanup(repo: &Repo, cfg: &Config, id: &str, landed: bool) -> Vec<String> {
    // It deletes worktrees and branches: what is there now, never a
    // remembered answer (crate::memo).
    crate::memo::fresh(|| cleanup_now(repo, cfg, id, landed))
}

fn cleanup_now(repo: &Repo, cfg: &Config, id: &str, landed: bool) -> Vec<String> {
    let branch = task_branch(cfg, id);
    let full = format!("refs/heads/{branch}");
    let mut kept = Vec::new();
    let merged = landed && merged(repo, cfg, id);
    if let Ok(wts) = git::worktrees(&repo.root) {
        let dir = std::fs::canonicalize(repo.worktrees_dir(cfg).join(format!("task-{id}"))).ok();
        for w in &wts {
            let at = std::fs::canonicalize(&w.path).ok();
            let ours = dir.is_some() && at == dir;
            if !ours && w.branch.as_deref() != Some(full.as_str()) {
                continue;
            }
            let p = w.path.to_string_lossy().to_string();
            // aiq's own folder of a landed issue goes with what the build
            // left in it; any other checkout of the branch (a builder's
            // own folder) only when nothing in it would be lost.
            let clean = crate::leftovers::clean_but_eol(&w.path);
            if !(clean || (ours && merged)) {
                kept.push(format!(
                    "worktree {p} kept: it has changes that are not committed"
                ));
                continue;
            }
            match git::run(&repo.root, &["worktree", "remove", "--force", &p]) {
                Ok(r) if r.ok => {}
                Ok(r) => kept.push(format!("worktree {p} kept: {}", r.stderr.trim())),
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
