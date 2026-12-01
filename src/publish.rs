//! Publishing to main (design §2).
//!
//! main stays checked out in the owner's checkout. A publish fast-forwards
//! that checkout and lets git's own overlap rule decide: a local change on a
//! path the publish does not touch never blocks it; a local change on a path
//! it does touch holds it, and aiq names the paths. aiq adds one check git
//! does not make: a file on disk where the publish adds a tracked path (git
//! overwrites ignored files silently). When no checkout has main, the branch
//! is moved with a compare-and-swap `update-ref`.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::git;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Publishing now would fast-forward main.
    Ready,
    /// A local change (or an operation in progress) in the owner's checkout
    /// is in the way. `paths` names the overlapping paths, if any.
    Held { paths: Vec<String>, reason: String },
    /// The candidate is not a fast-forward of main.
    Stale { reason: String },
    /// The candidate is already on main.
    Done,
}

#[derive(Debug)]
pub struct Check {
    pub main: String,
    pub verdict: Verdict,
    /// The worktree that has main checked out, if any.
    pub checkout: Option<PathBuf>,
    /// Untracked or ignored files in the way whose content is exactly what
    /// the publish brings: not held; replaced by the same bytes.
    pub same: Vec<String>,
}

/// The current main sha.
pub fn main_sha(repo: &Repo, cfg: &Config) -> Result<String> {
    let r = repo.main_ref(cfg);
    git::commit(&repo.root, &r)?
        .ok_or_else(|| AiqError::config(format!("branch '{}' does not exist", cfg.main_branch)))
}

/// The worktree whose checked-out branch is main.
pub fn main_checkout(repo: &Repo, cfg: &Config) -> Result<Option<PathBuf>> {
    let want = repo.main_ref(cfg);
    Ok(git::worktrees(&repo.root)?
        .into_iter()
        .find(|w| !w.bare && w.branch.as_deref() == Some(want.as_str()))
        .map(|w| w.path))
}

/// Decides what publishing `cand` would do right now, without writing.
pub fn check(repo: &Repo, cfg: &Config, cand: &str) -> Result<Check> {
    let main = main_sha(repo, cfg)?;
    let checkout = main_checkout(repo, cfg)?;
    let (verdict, same) = verdict(repo, &main, cand, checkout.as_deref())?;
    Ok(Check {
        main,
        verdict,
        checkout,
        same,
    })
}

fn verdict(
    repo: &Repo,
    main: &str,
    cand: &str,
    checkout: Option<&Path>,
) -> Result<(Verdict, Vec<String>)> {
    if git::is_ancestor(&repo.root, cand, main)? {
        return Ok((Verdict::Done, Vec::new()));
    }
    if !git::is_ancestor(&repo.root, main, cand)? {
        return Ok((
            Verdict::Stale {
                reason: "not a fast-forward of main (main has commits it does not have)"
                    .to_string(),
            },
            Vec::new(),
        ));
    }
    let Some(dir) = checkout else {
        return Ok((Verdict::Ready, Vec::new()));
    };
    if let Some(op) = operation_in_progress(dir)? {
        return Ok((
            Verdict::Held {
                paths: Vec::new(),
                reason: format!("{op} in progress in {}", dir.display()),
            },
            Vec::new(),
        ));
    }
    let changes = changed(&repo.root, main, cand)?;
    let dirty = dirty_paths(dir)?;
    let mut paths: Vec<String> = Vec::new();
    let mut alike: Vec<String> = Vec::new();
    // A file not in main that is already exactly what the publish adds
    // (the owner copied it in by hand) is not in the way.
    let added_as_is = |p: &str, untracked: bool| {
        untracked
            && changes.iter().any(|(st, c)| *st == 'A' && same(c, p))
            && identical(dir, cand, p)
    };
    for (code, d) in &dirty {
        if changes.iter().any(|(_, c)| overlaps(d, c)) {
            if added_as_is(d, code == "??") {
                alike.push(d.clone());
            } else {
                paths.push(d.clone());
            }
        }
    }
    for p in in_the_way(dir, &changes) {
        if paths.iter().any(|x| same(x, &p)) || alike.iter().any(|x| same(x, &p)) {
            continue;
        }
        if added_as_is(&p, true) {
            alike.push(p);
        } else {
            paths.push(p);
        }
    }
    if paths.is_empty() {
        return Ok((Verdict::Ready, alike));
    }
    paths.sort();
    Ok((
        Verdict::Held {
            reason: format!(
                "local changes in {} on paths this publish changes",
                dir.display()
            ),
            paths,
        },
        Vec::new(),
    ))
}

/// The file at `path` in the checkout has exactly the bytes `cand` has
/// there (after the repository's own clean filters, as git would add it).
fn identical(dir: &Path, cand: &str, path: &str) -> bool {
    let want = git::run(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{cand}:{path}"),
        ],
    );
    let have = git::run(dir, &["hash-object", "--path", path, "--", path]);
    match (want, have) {
        (Ok(w), Ok(h)) => w.ok && h.ok && !w.out().is_empty() && w.out() == h.out(),
        _ => false,
    }
}

/// The outcome of one publish attempt.
#[derive(Debug)]
pub struct Published {
    pub from: String,
    pub to: String,
    /// `ff` (the owner's checkout was fast-forwarded) or `ref` (only the
    /// branch moved, because no checkout has it).
    pub how: &'static str,
    /// Paths the publish changed that are still missing from the owner's
    /// checkout afterwards (aiq restores them once; these did not come back).
    pub missing: Vec<String>,
}

/// Publishes `cand` if [`check`] says Ready; otherwise returns the verdict.
/// The caller holds the publish lock.
pub fn publish(
    repo: &Repo,
    cfg: &Config,
    cand: &str,
) -> Result<std::result::Result<Published, Verdict>> {
    let c = check(repo, cfg, cand)?;
    if c.verdict != Verdict::Ready {
        return Ok(Err(c.verdict));
    }
    let main_ref = repo.main_ref(cfg);
    let mut missing = Vec::new();
    let how = match &c.checkout {
        Some(dir) => {
            // Compare-and-swap: the checkout must still be on main at the
            // value just read. Otherwise nothing is written.
            let head_ref = git::run(dir, &["symbolic-ref", "-q", "HEAD"])?.out();
            let head = git::commit(dir, "HEAD")?;
            if head_ref != main_ref || head.as_deref() != Some(c.main.as_str()) {
                return Err(AiqError::new("BUSY", "main moved while publishing").retryable());
            }
            // Copies identical to what is published make way for it.
            let mut moved: Vec<&String> = Vec::new();
            for p in &c.same {
                if identical(dir, cand, p) && std::fs::remove_file(dir.join(p)).is_ok() {
                    moved.push(p);
                }
            }
            let r = git::run(dir, &["merge", "--ff-only", "--no-stat", "--quiet", cand])?;
            if !r.ok {
                for p in moved {
                    let blob = git::run(dir, &["cat-file", "blob", &format!("{cand}:{p}")])?;
                    std::fs::write(dir.join(p), &blob.stdout)?;
                }
                // git refused (its overlap rule found something aiq's check
                // did not). Nothing was written: report it as held.
                return Ok(Err(Verdict::Held {
                    paths: Vec::new(),
                    reason: format!("git refused the fast-forward: {}", first_lines(&r.stderr)),
                }));
            }
            missing = restore_missing(dir, &repo.root, &c.main, cand)?;
            "ff"
        }
        None => {
            git::ok(
                &repo.root,
                &["update-ref", "-m", "aiq: publish", &main_ref, cand, &c.main],
            )?;
            "ref"
        }
    };
    let now = main_sha(repo, cfg)?;
    if now != cand {
        return Err(AiqError::git(format!(
            "after publishing, main is {now}, expected {cand}"
        )));
    }
    Ok(Ok(Published {
        from: c.main,
        to: cand.to_string(),
        how,
        missing,
    }))
}

/// Files the publish brought that are not on disk after the fast-forward
/// (something removed them as git wrote them): checked out again from main,
/// once. Returns those still missing.
fn restore_missing(dir: &Path, root: &Path, main: &str, cand: &str) -> Result<Vec<String>> {
    let gone = |all: &[String]| -> Vec<String> {
        all.iter()
            .filter(|p| std::fs::symlink_metadata(dir.join(p)).is_err())
            .cloned()
            .collect()
    };
    let brought: Vec<String> = changed(root, main, cand)?
        .into_iter()
        .filter(|(st, _)| *st != 'D')
        .map(|(_, p)| p)
        .collect();
    let first = gone(&brought);
    if first.is_empty() {
        return Ok(first);
    }
    let mut args = vec!["checkout", "--"];
    args.extend(first.iter().map(String::as_str));
    git::run(dir, &args)?;
    Ok(gone(&first))
}

fn first_lines(s: &str) -> String {
    s.lines().take(6).collect::<Vec<_>>().join(" / ")
}

/// Changed paths between main and the candidate, with git's status letter.
fn changed(root: &Path, main: &str, cand: &str) -> Result<Vec<(char, String)>> {
    let r = git::run(
        root,
        &[
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            main,
            cand,
            "--",
        ],
    )?;
    if !r.ok {
        return Err(AiqError::git(format!("git diff failed: {}", r.stderr)));
    }
    let fields = git::split_z(&r.stdout);
    let mut out = Vec::new();
    let mut it = fields.into_iter();
    while let (Some(st), Some(p)) = (it.next(), it.next()) {
        out.push((st.chars().next().unwrap_or('M'), p));
    }
    Ok(out)
}

/// Every path with a staged, unstaged or untracked (not ignored) change.
fn dirty_paths(dir: &Path) -> Result<Vec<(String, String)>> {
    let r = git::run(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=none",
        ],
    )?;
    if !r.ok {
        return Err(AiqError::git(format!(
            "git status failed in {}: {}",
            dir.display(),
            r.stderr
        )));
    }
    Ok(git::split_z(&r.stdout)
        .into_iter()
        .filter_map(|e| Some((e.get(..2)?.to_string(), e.get(3..)?.to_string())))
        .collect())
}

/// Files on disk where the publish adds a tracked path, or where a folder it
/// adds into would go. Tracked files at those paths cannot exist, so these
/// are untracked or ignored files git might refuse or silently overwrite.
fn in_the_way(dir: &Path, changes: &[(char, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (st, p) in changes {
        if *st != 'A' {
            continue;
        }
        if std::fs::symlink_metadata(dir.join(p)).is_ok() {
            out.push(p.clone());
        }
        let mut prefix = String::new();
        let parts: Vec<&str> = p.split('/').collect();
        for part in &parts[..parts.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            if let Ok(m) = std::fs::symlink_metadata(dir.join(&prefix))
                && !m.is_dir()
            {
                out.push(prefix.clone());
            }
        }
    }
    out
}

/// Git operations that leave the checkout half-done.
fn operation_in_progress(dir: &Path) -> Result<Option<&'static str>> {
    for (name, label) in [
        ("MERGE_HEAD", "a merge"),
        ("rebase-merge", "a rebase"),
        ("rebase-apply", "a rebase or am"),
        ("CHERRY_PICK_HEAD", "a cherry-pick"),
        ("REVERT_HEAD", "a revert"),
        ("BISECT_LOG", "a bisect"),
    ] {
        let p = git::ok(
            dir,
            &["rev-parse", "--path-format=absolute", "--git-path", name],
        )?;
        if Path::new(&p).exists() {
            return Ok(Some(label));
        }
    }
    Ok(None)
}

/// Path equality, ignoring case on Windows (its file system does).
fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn under(child: &str, parent: &str) -> bool {
    child.len() > parent.len()
        && child.as_bytes().get(parent.len()) == Some(&b'/')
        && child.get(..parent.len()).is_some_and(|p| same(p, parent))
}

/// Two repository paths overlap when they are the same or one is a folder
/// that contains the other.
pub fn overlaps(a: &str, b: &str) -> bool {
    let a = a.trim_end_matches('/');
    let b = b.trim_end_matches('/');
    same(a, b) || under(a, b) || under(b, a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_rule() {
        assert!(overlaps("a/b.txt", "a/b.txt"));
        assert!(overlaps("a/", "a/b.txt"));
        assert!(overlaps("a/b.txt", "a"));
        assert!(!overlaps("a/b.txt", "a/bc.txt"));
        assert!(!overlaps("ab", "a"));
        assert!(!overlaps("src/x.rs", "docs/x.rs"));
    }
}
