//! The diff a review brief shows. Whole files only, in diff order, while
//! they fit in `review_diff_lines`: a file is never cut in the middle. A
//! changed file that does not fit is listed for the reviewer to read with
//! git, and the verdict is refused until the reviewer has read each one.
//! Files the project marks as not worth reading (`review_skip` globs, or
//! `linguist-generated` in its `.gitattributes`) are left out and listed
//! as skipped, so one lockfile or generated file never fills a review.

use crate::config::Config;
use crate::error::{AiqError, Result};
use crate::{git, glob};
use std::path::Path;

/// A review's diff, split for its brief.
#[derive(Debug, PartialEq)]
pub struct Split {
    /// The diff's whole length in lines.
    pub lines: usize,
    /// How many files it changes.
    pub files: usize,
    /// The diff lines the brief shows.
    pub shown: String,
    /// Changed files that did not fit: the reviewer must read each.
    pub unshown: Vec<String>,
    /// Changed files the project says need no reading.
    pub skipped: Vec<String>,
}

/// The split of `git diff base tip`. `dir` is a checkout of `tip`, where
/// the `.gitattributes` that mark generated files are read.
pub fn split(root: &Path, dir: &Path, cfg: &Config, base: &str, tip: &str) -> Result<Split> {
    let diff = git::ok(root, &["diff", base, tip])?;
    let r = git::run(root, &["diff", "--name-only", "-z", base, tip])?;
    if !r.ok {
        return Err(AiqError::git(format!("git diff failed: {}", r.stderr)));
    }
    let names = git::split_z(&r.stdout);
    let globs = skip_globs(cfg);
    let generated = generated(dir, &names);
    let max = cfg.number("review_diff_lines", 800)? as usize;
    Ok(fit(&diff, &names, max, |n| {
        generated.iter().any(|g| g == n) || globs.iter().any(|g| glob::matches(g, n))
    }))
}

/// `review_skip`: comma-separated globs of files a review need not read.
fn skip_globs(cfg: &Config) -> Vec<String> {
    cfg.get("review_skip", "")
        .split(',')
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(str::to_string)
        .collect()
}

/// The changed files `.gitattributes` marks `linguist-generated` in `dir`.
/// Best effort: a git that cannot say marks none.
fn generated(dir: &Path, names: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for chunk in names.chunks(50) {
        let mut args = vec!["check-attr", "-z", "linguist-generated", "--"];
        args.extend(chunk.iter().map(String::as_str));
        let Ok(r) = git::run(dir, &args) else {
            continue;
        };
        if !r.ok {
            continue;
        }
        // `-z` output: path, attribute, value, each ended by NUL.
        let parts: Vec<String> = git::split_z(&r.stdout);
        for t in parts.chunks(3) {
            if let [path, _, value] = t
                && matches!(value.as_str(), "set" | "true")
            {
                out.push(path.clone());
            }
        }
    }
    out
}

/// Splits `diff` into whole files that fit in `max` lines, files that do
/// not, and files `skip` leaves out. `names` are the changed paths in the
/// diff's order (`git diff --name-only`). If the two do not line up, the
/// first `max` lines are shown and, when that is not the whole diff,
/// every file not skipped is listed to read.
pub fn fit(diff: &str, names: &[String], max: usize, skip: impl Fn(&str) -> bool) -> Split {
    let mut chunks: Vec<Vec<&str>> = Vec::new();
    for l in diff.lines() {
        match chunks.last_mut() {
            Some(c) if !l.starts_with("diff --git ") => c.push(l),
            _ => chunks.push(vec![l]),
        }
    }
    let lines = diff.lines().count();
    let (skipped, rest): (Vec<&String>, Vec<&String>) = names.iter().partition(|n| skip(n));
    let skipped: Vec<String> = skipped.into_iter().cloned().collect();
    if chunks.len() != names.len() {
        let cut = lines > max;
        return Split {
            lines,
            files: names.len(),
            shown: diff.lines().take(max).collect::<Vec<_>>().join("\n"),
            unshown: if cut {
                rest.into_iter().cloned().collect()
            } else {
                Vec::new()
            },
            skipped,
        };
    }
    let mut shown: Vec<&str> = Vec::new();
    let mut unshown = Vec::new();
    for (c, name) in chunks.into_iter().zip(names) {
        if skipped.contains(name) {
            continue;
        }
        if shown.len() + c.len() <= max {
            shown.extend(c);
        } else {
            unshown.push(name.clone());
        }
    }
    Split {
        lines,
        files: names.len(),
        shown: shown.join("\n"),
        unshown,
        skipped,
    }
}

/// The brief's text about the files it does not show: the ones to read,
/// each with the command that shows it, and the ones skipped.
pub fn section(s: &Split, base: &str, tip: &str) -> String {
    let mut t = String::new();
    if !s.unshown.is_empty() {
        t.push_str(&format!(
            "\n## Files not shown above\n\n\
             The diff is {} lines, more than this brief holds, so {} of its {} changed files are \
             not shown above. You have not seen the change until you have read each of them. \
             Read every one with the command beside it before you reach a verdict:\n\n",
            s.lines,
            s.unshown.len(),
            s.files
        ));
        for f in &s.unshown {
            t.push_str(&format!("- `{f}`: `git diff {base} {tip} -- \"{f}\"`\n"));
        }
        t.push_str(
            "\nEvery changed file must be read before a pass or a fail. aiq checks your session's \
             tool calls for each file of this list, refuses a verdict that leaves one unread and \
             runs the review again. Also name each on its own `read: <path>` line in your verdict.\n",
        );
    }
    if !s.skipped.is_empty() {
        t.push_str(
            "\n## Files left out\n\n\
             The project marks these changed files as generated or not worth reviewing \
             (`review_skip`, or `linguist-generated` in `.gitattributes`). They are not shown \
             and you need not read them:\n\n",
        );
        for f in &s.skipped {
            t.push_str(&format!("- `{f}`\n"));
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::fit;

    const DIFF: &str = concat!(
        "diff --git a/a.txt b/a.txt\n+a1\n+a2\n",
        "diff --git a/b.txt b/b.txt\n+b1\n+b2\n+b3\n+b4\n",
        "diff --git a/c.txt b/c.txt\n+c1\n",
    );

    fn names() -> Vec<String> {
        ["a.txt", "b.txt", "c.txt"].map(String::from).to_vec()
    }

    #[test]
    fn a_small_diff_is_shown_whole() {
        let s = fit(DIFF, &names(), 800, |_| false);
        assert_eq!(s.shown, DIFF.trim_end());
        assert!(s.unshown.is_empty() && s.skipped.is_empty());
        assert_eq!((s.lines, s.files), (10, 3));
    }

    #[test]
    fn a_large_diff_shows_whole_files_and_lists_the_rest() {
        // a (3 lines) fits, b (5) does not, c (2) still fits after a.
        let s = fit(DIFF, &names(), 6, |_| false);
        assert_eq!(
            s.shown,
            "diff --git a/a.txt b/a.txt\n+a1\n+a2\ndiff --git a/c.txt b/c.txt\n+c1"
        );
        assert_eq!(s.unshown, ["b.txt"]);
    }

    #[test]
    fn a_skipped_file_is_neither_shown_nor_to_read() {
        let s = fit(DIFF, &names(), 6, |n| n == "b.txt");
        assert!(!s.shown.contains("+b1"));
        assert!(s.unshown.is_empty());
        assert_eq!(s.skipped, ["b.txt"]);
    }

    #[test]
    fn a_diff_that_does_not_match_its_names_lists_every_file_when_cut() {
        let s = fit(DIFF, &names()[..2], 4, |_| false);
        assert_eq!(s.shown.lines().count(), 4);
        assert_eq!(s.unshown, ["a.txt", "b.txt"]);
        assert!(fit(DIFF, &names()[..2], 800, |_| false).unshown.is_empty());
    }
}
