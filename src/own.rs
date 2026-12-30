//! What a branch itself changes on main. A branch that merged main and a
//! sibling can have several equally good common ancestors with main, and
//! `main...tip` silently takes one of them: work main already has then
//! looks like the branch's. Two answers are right: what landing it would
//! change ([`landing`]), and the commit its own work started from
//! ([`base`]), which does not move with main between review rounds. Both
//! leave out the unlanded work of issues it is built on ([`crate::stack`]).

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::gate::{Candidate, candidate};
use crate::git;
use serde_json::Value;
use std::path::Path;

const REFS: &str = "refs/aiq/base/";

/// The two sides of `git diff` that show what landing `tip` changes on
/// `main` with the unlanded commits `below` it is built on. On a conflict
/// there is no merged result: the change since a common ancestor (the
/// conflict is refused later).
pub fn landing(root: &Path, main: &str, below: &[String], tip: &str) -> Result<[String; 2]> {
    let mut on = vec![main.to_string()];
    on.extend_from_slice(below);
    if let Some(from) = merged(root, &on)?
        && let Candidate::Tree(tree) = candidate(root, &from, tip)?
    {
        return Ok([from, tree]);
    }
    since(root, main, tip)
}

/// All of `commits` merged one after another (always the same commit for
/// the same ones); `None` when they conflict or there are none.
pub fn merged(root: &Path, commits: &[String]) -> Result<Option<String>> {
    let Some((first, rest)) = commits.split_first() else {
        return Ok(None);
    };
    let mut at = first.clone();
    for next in rest {
        let Candidate::Tree(tree) = candidate(root, &at, next)? else {
            return Ok(None);
        };
        let msg = "What a branch is built on, merged by aiq";
        at = git::ok_env(
            root,
            &["commit-tree", &tree, "-p", &at, "-p", next, "-m", msg],
            &FIXED,
        )?;
    }
    Ok(Some(at))
}

/// The change of `tip` since one common ancestor with `main`.
pub fn since(root: &Path, main: &str, tip: &str) -> Result<[String; 2]> {
    let base = git::ok(root, &["merge-base", main, tip])?;
    Ok([base, tip.to_string()])
}

/// The commit whose diff to `tip` is the work of `id` alone, without the
/// unlanded commits `below` it is built on. Where several ancestors are
/// equally good it is all of them merged, a commit aiq keeps from git's
/// cleaning by a ref. `false`: they conflict, so it is a common ancestor
/// with main, and the diff may show work that is not the branch's.
pub fn base(
    root: &Path,
    id: &str,
    main: &str,
    below: &[String],
    tip: &str,
) -> Result<(String, bool)> {
    let all = git::ok(root, &["merge-base", "--all", main, tip])?;
    let mut all: Vec<String> = all.lines().map(|l| l.trim().to_string()).collect();
    if !below.is_empty() {
        let mut args = vec!["merge-base", "--independent"];
        args.extend(all.iter().chain(below).map(String::as_str));
        all = git::ok(root, &args)?
            .lines()
            .map(|l| l.trim().to_string())
            .collect();
    }
    all.sort_unstable();
    if let [one] = &all[..] {
        return Ok((one.clone(), true));
    }
    let Some(at) = merged(root, &all)? else {
        return Ok((git::ok(root, &["merge-base", main, tip])?, false));
    };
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
