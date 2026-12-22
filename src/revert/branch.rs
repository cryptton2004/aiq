//! The task branch of a reverted issue. Its old commits are on main
//! already, so merging them again would bring nothing: the branch gets one
//! commit on top of the revert that holds the whole change again.

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::reconcile;
use crate::{events, git};
use serde_json::{Value, json};

/// Writes the branch unless someone moved it since the merge. Returns what
/// the builder is told about it.
pub fn restore(repo: &Repo, cfg: &Config, id: &str, op: &Value) -> Result<String> {
    let s = |k: &str| op[k].as_str().unwrap_or("");
    let name = reconcile::task_branch(cfg, id);
    let full = format!("refs/heads/{name}");
    let now = git::commit(&repo.root, &full)?;
    let subject = format!("Bring back {id}'s change after its revert");
    if let Some(tip) = &now {
        let top = git::ok(&repo.root, &["log", "-1", "--format=%s", tip])?;
        if top.trim() == subject && git::is_ancestor(&repo.root, s("revert"), tip)? {
            return Ok(words(&name));
        }
    }
    let landed = git::commit(&repo.root, &format!("{}^2", s("merge")))?;
    let used = git::worktrees(&repo.root)?
        .iter()
        .any(|w| w.branch.as_deref() == Some(full.as_str()));
    if now.is_some() && (now != landed || used) {
        let data = json!({"branch": name, "tip": now});
        events::append(repo, Some(id), "main", "branch-kept", data)?;
        return Ok(format!(
            "{name} was left as it is, because someone moved or uses it: revert {} there first, \
             or the change does not come back with it",
            reconcile::short(s("revert"))
        ));
    }
    // Main before the revert is the revert plus this change.
    let tree = format!("{}^{{tree}}", s("main"));
    let tree = git::ok(&repo.root, &["rev-parse", &tree])?;
    let c = git::ok(
        &repo.root,
        &[
            "commit-tree",
            tree.trim(),
            "-p",
            s("revert"),
            "-m",
            &subject,
        ],
    )?;
    let old = now.unwrap_or_else(|| "0".repeat(c.trim().len()));
    git::ok(
        &repo.root,
        &["update-ref", "-m", "aiq: reverted", &full, c.trim(), &old],
    )?;
    Ok(words(&name))
}

fn words(name: &str) -> String {
    format!("{name} holds the whole change again, on top of the revert: fix it there")
}
