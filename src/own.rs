//! What a branch itself changes on main. A branch that merged main and a
//! sibling can have several equally good common ancestors with main, and
//! `main...tip` silently takes one of them: work main already has then
//! looks like the branch's. Two answers are right: what landing it would
//! change ([`landing`]), and the commit its own work started from
//! ([`base`]), which does not move with main between review rounds.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::gate::{Candidate, candidate};
use crate::git;
use serde_json::Value;
use std::path::Path;

const REFS: &str = "refs/aiq/base/";

/// The two sides of `git diff` that show what landing `tip` on `main`
/// changes. On a conflict there is no merged result: the change since a
/// common ancestor (the conflict is refused later).
pub fn landing(root: &Path, main: &str, tip: &str) -> Result<[String; 2]> {
    if let Candidate::Tree(tree) = candidate(root, main, tip)? {
        return Ok([main.to_string(), tree]);
    }
    since(root, main, tip)
}

/// The change of `tip` since one common ancestor with `main`.
pub fn since(root: &Path, main: &str, tip: &str) -> Result<[String; 2]> {
    let base = git::ok(root, &["merge-base", main, tip])?;
    Ok([base, tip.to_string()])
}

/// The commit whose diff to `tip` is the work of `id` alone. Where several
/// ancestors are equally good it is all of them merged, a commit aiq makes
/// (always the same one for the same ancestors) and keeps from git's
/// cleaning by a ref. `false`: they conflict, so it is one of them, and the
/// diff may show work main already has.
pub fn base(root: &Path, id: &str, main: &str, tip: &str) -> Result<(String, bool)> {
    let all = git::ok(root, &["merge-base", "--all", main, tip])?;
    let mut all: Vec<&str> = all.lines().map(str::trim).collect();
    all.sort_unstable();
    let Some((first, rest)) = all.split_first() else {
        return Ok((git::ok(root, &["merge-base", main, tip])?, true));
    };
    if rest.is_empty() {
        return Ok((first.to_string(), true));
    }
    let mut at = first.to_string();
    for next in rest {
        let Candidate::Tree(tree) = candidate(root, &at, next)? else {
            return Ok((git::ok(root, &["merge-base", main, tip])?, false));
        };
        let msg = "Common ancestors of a branch and main, merged by aiq";
        at = git::ok_env(
            root,
            &["commit-tree", &tree, "-p", &at, "-p", next, "-m", msg],
            &FIXED,
        )?;
    }
    git::ok(root, &["update-ref", &format!("{REFS}{id}"), &at])?;
    Ok((at, true))
}

/// Who and when, for a commit that must have the same id each time.
const FIXED: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "aiq"),
    ("GIT_AUTHOR_EMAIL", "aiq@localhost"),
    ("GIT_AUTHOR_DATE", "@0 +0000"),
    ("GIT_COMMITTER_NAME", "aiq"),
    ("GIT_COMMITTER_EMAIL", "aiq@localhost"),
    ("GIT_COMMITTER_DATE", "@0 +0000"),
];

/// Lets go of the bases kept for issues that are closed.
pub fn sweep(ait: &Ait, repo: &Repo, _cfg: &Config) -> Result<Vec<Value>> {
    let refs = git::ok(&repo.root, &["for-each-ref", "--format=%(refname)", REFS])?;
    for r in refs.lines() {
        let id = r.trim_start_matches(REFS);
        let state = ait.show(id)?["issue"]["state"].clone();
        if matches!(state.as_str(), Some("done" | "dropped" | "released")) {
            git::ok(&repo.root, &["update-ref", "-d", r])?;
        }
    }
    Ok(Vec::new())
}
