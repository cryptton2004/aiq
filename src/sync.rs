//! Commits between the host and an agent, as git bundles over the LAN link
//! (no shared remote is needed). Each side says which commits it already
//! has, so a bundle holds only what is new.

use crate::error::{AiqError, Result};
use crate::git;
use std::path::Path;

/// At most this many "have" commits are sent.
const MAX_HAVES: usize = 64;

fn is_sha(s: &str) -> bool {
    (40..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The commits a clone already has: the tips of its branches and of what
/// it took from the host before.
pub fn haves(root: &Path) -> Result<Vec<String>> {
    let out = git::ok(
        root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(objectname)",
            "refs/heads",
            "refs/aiq/host",
        ],
    )?;
    let mut v: Vec<String> = Vec::new();
    for l in out.lines().map(str::trim).filter(|l| is_sha(l)) {
        if !v.iter().any(|x| x == l) {
            v.push(l.to_string());
        }
        if v.len() >= MAX_HAVES {
            break;
        }
    }
    Ok(v)
}

/// The `haves` this repository also knows, as `^<sha>` exclusions.
fn known(root: &Path, haves: &[String]) -> Result<Vec<String>> {
    let mut v = Vec::new();
    for h in haves.iter().filter(|h| is_sha(h)).take(MAX_HAVES) {
        if git::run(root, &["cat-file", "-e", &format!("{h}^{{commit}}")])?.ok {
            v.push(format!("^{h}"));
        }
    }
    Ok(v)
}

/// Writes a bundle of `tip` (under the name `refs/aiq/out/<name>`) without
/// what `haves` already hold. `false` when the other side has it already.
pub fn bundle_commit(
    root: &Path,
    tip: &str,
    name: &str,
    haves: &[String],
    out: &Path,
) -> Result<bool> {
    let not = known(root, haves)?;
    for h in &not {
        if git::is_ancestor(root, tip, &h[1..])? {
            return Ok(false);
        }
    }
    let r = format!("refs/aiq/out/{name}");
    git::ok(root, &["update-ref", &r, tip])?;
    let o = out.to_string_lossy().to_string();
    let mut args = vec!["bundle", "create", "-q", o.as_str(), r.as_str()];
    args.extend(not.iter().map(String::as_str));
    let made = git::ok(root, &args);
    let _ = git::run(root, &["update-ref", "-d", &r]);
    made.map(|_| true)
}

/// Writes a bundle of every branch, without what `haves` hold (the git half
/// of handing the host role over). `false` when there is nothing new.
pub fn bundle_branches(root: &Path, haves: &[String], out: &Path) -> Result<bool> {
    let not = known(root, haves)?;
    let o = out.to_string_lossy().to_string();
    let mut args = vec!["bundle", "create", "-q", o.as_str(), "--branches"];
    args.extend(not.iter().map(String::as_str));
    let r = git::run(root, &args)?;
    if r.ok {
        return Ok(true);
    }
    if r.stderr.contains("empty bundle") {
        return Ok(false);
    }
    Err(AiqError::git(format!(
        "git bundle create failed: {}",
        r.stderr
    )))
}

/// Takes the one ref of a bundle into `root` as `into`; returns its sha.
pub fn fetch_one(root: &Path, bundle: &Path, into: &str) -> Result<String> {
    let b = bundle.to_string_lossy().to_string();
    let heads = git::ok(root, &["bundle", "list-heads", &b])?;
    let (sha, name) = heads
        .lines()
        .find_map(|l| l.split_once(' '))
        .ok_or_else(|| AiqError::git("the bundle names no commit"))?;
    git::ok(
        root,
        &["fetch", "-q", "--no-tags", &b, &format!("+{name}:{into}")],
    )?;
    Ok(sha.to_string())
}

/// Takes every branch of a bundle into `root` under `refs/aiq/host/`.
pub fn fetch_branches(root: &Path, bundle: &Path) -> Result<()> {
    let b = bundle.to_string_lossy().to_string();
    git::ok(
        root,
        &[
            "fetch",
            "-q",
            "--no-tags",
            &b,
            "+refs/heads/*:refs/aiq/host/*",
        ],
    )?;
    Ok(())
}

/// Every branch and its commit.
pub fn heads(root: &Path) -> Result<Vec<(String, String)>> {
    let out = git::ok(
        root,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname:short)",
            "refs/heads",
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(s, n)| is_sha(s) && !n.is_empty() && !n.contains("..") && !n.contains(' '))
        .map(|(s, n)| (n.to_string(), s.to_string()))
        .collect())
}

/// Puts the commits an agent made (a bundle of `branch`) on the host's
/// worktree `dir`, which has that branch checked out.
pub fn take_back(root: &Path, dir: &Path, branch: &str, bundle: &Path, job: i64) -> Result<String> {
    let into = format!("refs/aiq/in/{job}");
    let b = bundle.to_string_lossy().to_string();
    git::ok(
        root,
        &[
            "fetch",
            "-q",
            "--no-tags",
            &b,
            &format!("+refs/heads/{branch}:{into}"),
        ],
    )?;
    let ff = git::run(dir, &["merge", "--ff-only", "-q", &into])?;
    if !ff.ok {
        // The agent rewrote the branch (an amend): its result stands.
        git::ok(dir, &["reset", "--keep", "-q", &into])?;
    }
    let tip = git::ok(dir, &["rev-parse", "HEAD"])?;
    let _ = git::run(root, &["update-ref", "-d", &into]);
    Ok(tip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_full_shas_count_as_haves() {
        assert!(is_sha(&"a".repeat(40)));
        assert!(!is_sha("abc"));
        assert!(!is_sha(&format!("{}; rm", "a".repeat(40))));
    }
}
