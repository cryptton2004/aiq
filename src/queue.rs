//! The publish queue and one integration pass (`tick`).
//!
//! S1 keeps the queue in git itself, as refs under `refs/aiq/queue/`, named
//! `<millis>-<sha12>` so they sort in arrival order. A tick derives
//! everything else (ready, held, behind, stale) from git each time, so a
//! crash leaves nothing to repair: the queue entry is removed only after
//! main has the commit.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::git;
use crate::publish::{self, Verdict};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PREFIX: &str = "refs/aiq/queue/";

#[derive(Debug, Clone)]
pub struct Entry {
    pub refname: String,
    pub sha: String,
}

pub fn list(repo: &Repo) -> Result<Vec<Entry>> {
    let out = git::ok(
        &repo.root,
        &[
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname) %(objectname)",
            PREFIX,
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(r, s)| Entry {
            refname: r.to_string(),
            sha: s.to_string(),
        })
        .collect())
}

/// Adds `sha` to the end of the queue (or returns its existing entry).
pub fn add(repo: &Repo, sha: &str) -> Result<(Entry, bool)> {
    if let Some(e) = list(repo)?.into_iter().find(|e| e.sha == sha) {
        return Ok((e, false));
    }
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let short = sha.get(..12).unwrap_or(sha);
    let refname = format!("{PREFIX}{ms:020}-{short}");
    // The empty old value makes this create-only.
    git::ok(&repo.root, &["update-ref", &refname, sha, ""])?;
    Ok((
        Entry {
            refname,
            sha: sha.to_string(),
        },
        true,
    ))
}

pub fn remove(repo: &Repo, e: &Entry) -> Result<()> {
    git::ok(&repo.root, &["update-ref", "-d", &e.refname, &e.sha])?;
    Ok(())
}

/// The publish lock: an OS-held lock on `<git-common-dir>/aiq/publish.lock`.
/// It is released when the process ends, even by a crash.
pub struct Lock {
    _file: File,
}

pub fn lock(repo: &Repo) -> Result<Lock> {
    file_lock(
        repo,
        "publish.lock",
        "another aiq is publishing in this repository",
    )
}

/// An OS-held lock on `<git-common-dir>/aiq/<name>`; BUSY (retryable) when
/// another process holds it.
pub fn file_lock(repo: &Repo, name: &str, busy: &str) -> Result<Lock> {
    lock_at(&repo.state_dir()?.join(name), busy)
}

/// An OS-held lock on the file `path`.
pub fn lock_at(path: &std::path::Path, busy: &str) -> Result<Lock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Lock { _file: file }),
        Err(TryLockError::WouldBlock) => Err(AiqError::new("BUSY", busy)
            .retryable()
            .next("wait a few seconds and run the command again")),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

pub fn verdict_json(v: &Verdict) -> Value {
    match v {
        Verdict::Ready => json!({"state": "ready"}),
        Verdict::Held { paths, reason } => {
            json!({"state": "held", "paths": paths, "reason": reason})
        }
        Verdict::Stale { reason } => json!({"state": "stale", "reason": reason}),
        Verdict::Done => json!({"state": "done"}),
    }
}

/// One pass over the queue, oldest first. Main is linear, so a held entry
/// holds every entry behind it.
pub fn tick(repo: &Repo, cfg: &Config) -> Result<Value> {
    let _lock = lock(repo)?;
    let mut results = Vec::new();
    let mut blocked_by: Option<String> = None;
    for e in list(repo)? {
        let subject = git::subject(&repo.root, &e.sha).unwrap_or_default();
        let mut row = json!({"sha": e.sha, "subject": subject, "ref": e.refname});
        if let Some(b) = &blocked_by {
            row["state"] = json!("behind");
            row["behind"] = json!(b);
            results.push(row);
            continue;
        }
        match publish::publish(repo, cfg, &e.sha)? {
            Ok(p) => {
                remove(repo, &e)?;
                row["state"] = json!("published");
                row["from"] = json!(p.from);
                row["to"] = json!(p.to);
                row["how"] = json!(p.how);
                if !p.missing.is_empty() {
                    row["missing"] = json!(p.missing);
                }
            }
            Err(Verdict::Done) => {
                remove(repo, &e)?;
                row["state"] = json!("done");
            }
            Err(v @ Verdict::Stale { .. }) => {
                remove(repo, &e)?;
                merge(&mut row, verdict_json(&v));
                row["state"] = json!("dropped");
            }
            Err(v) => {
                merge(&mut row, verdict_json(&v));
                blocked_by = Some(e.sha.clone());
            }
        }
        results.push(row);
    }
    Ok(json!({ "main": publish::main_sha(repo, cfg)?, "results": results }))
}

pub fn merge(into: &mut Value, from: Value) {
    if let (Some(a), Value::Object(b)) = (into.as_object_mut(), from) {
        for (k, v) in b {
            a.insert(k, v);
        }
    }
}
