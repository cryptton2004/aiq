//! The diff a review brief shows. Whole files only, in diff order, while
//! they fit in `review_diff_lines`: a file is never cut in the middle. A
//! changed file that does not fit is listed for the reviewer to read with
//! git, and the verdict is refused until the reviewer has read each one.
//! Files the project marks as not worth reading (`review_skip` globs, or
//! `linguist-generated` in its `.gitattributes`) are left out and listed
//! as skipped, so one lockfile or generated file never fills a review.
//! A deleted file is listed by name only: there is nothing left to read
//! but the fact of the deletion (43 deleted files once failed two passing
//! reviews as "never read", and their diff then overflowed the reviewer's
//! context, 2026-12-15).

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
    /// The diff lines of each unshown file, in the same order (0 when the
    /// diff and its names do not line up).
    pub sizes: Vec<usize>,
    /// Changed files the project says need no reading.
    pub skipped: Vec<String>,
    /// Deleted files: listed by name, never shown, never to read.
    pub deleted: Vec<String>,
    /// Files an earlier round of this review proved read: listed by name,
    /// not required again.
    pub done: Vec<String>,
    /// Supplied files whose whole diff this brief shows: only these count
    /// as read when the review passes.
    pub supplied: Vec<String>,
}

/// What a review's earlier rounds and git say about some changed files.
#[derive(Debug, Default, Clone, Copy)]
pub struct Given<'a> {
    /// Files a first review left unread: always shown whole, first.
    pub supply: &'a [String],
    /// Files an earlier round proved read.
    pub done: &'a [String],
    /// Files the change deletes.
    pub deleted: &'a [String],
}

/// The split of `git diff base tip`. `dir` is a checkout of `tip`, where
/// the `.gitattributes` that mark generated files are read.
/// Files `carry` supplies (an earlier round left them unread) are always
/// shown, ahead of the rest; files it has as done (an earlier round read
/// them) are listed by name only.
pub fn split(
    root: &Path,
    dir: &Path,
    cfg: &Config,
    (base, tip): (&str, &str),
    carry: &crate::review::Carry,
) -> Result<Split> {
    let diff = git::ok(root, &["diff", base, tip])?;
    let names = changed(root, &["--name-only", "-z", base, tip])?;
    let deleted = changed(root, &["--name-only", "--diff-filter=D", "-z", base, tip])?;
    let globs = skip_globs(cfg);
    let generated = generated(dir, &names);
    let max = cfg.num("review_diff_lines")? as usize;
    let given = Given {
        supply: &carry.supply,
        done: &carry.done,
        deleted: &deleted,
    };
    Ok(fit(&diff, &names, max, given, |n| {
        generated.iter().any(|g| g == n) || globs.iter().any(|g| glob::matches(g, n))
    }))
}

/// The paths `git diff <args>` names (NUL-separated output).
fn changed(root: &Path, args: &[&str]) -> Result<Vec<String>> {
    let mut a = vec!["diff"];
    a.extend_from_slice(args);
    let r = git::run(root, &a)?;
    if !r.ok {
        return Err(AiqError::git(format!("git diff failed: {}", r.stderr)));
    }
    Ok(git::split_z(&r.stdout))
}

/// The files `git diff base tip` deletes; none when git cannot say.
pub fn deleted(root: &Path, (base, tip): (&str, &str)) -> Vec<String> {
    changed(root, &["--name-only", "--diff-filter=D", "-z", base, tip]).unwrap_or_default()
}

/// The diff's size in bytes of each of `files` (`None` for one git cannot
/// show, which then never counts as fitting), to tell whether they fit in
/// a brief before it is built.
pub fn bytes(root: &Path, (base, tip): (&str, &str), files: &[String]) -> Vec<Option<u64>> {
    files
        .iter()
        .map(|f| {
            git::run(root, &["--literal-pathspecs", "diff", base, tip, "--", f])
                .ok()
                .filter(|r| r.ok && !r.stdout.is_empty())
                .map(|r| r.stdout.len() as u64)
        })
        .collect()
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
/// diff's order (`git diff --name-only`). If the two do not line up (each
/// chunk's header must end with its own name; a quoted one cannot be told
/// and counts as not lining up), the first `max` lines are shown and, when
/// that is not the whole diff, every file not skipped, deleted or done is
/// listed to read, supplied or not.
/// A deleted file is never supplied: deletion wins.
pub fn fit(
    diff: &str,
    names: &[String],
    max: usize,
    given: Given,
    skip: impl Fn(&str) -> bool,
) -> Split {
    let Given {
        supply,
        done,
        deleted,
    } = given;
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
    let pick = |l: &[String]| -> Vec<String> {
        rest.iter()
            .filter(|n| l.contains(n))
            .map(|n| (*n).clone())
            .collect()
    };
    let deleted = pick(deleted);
    let done: Vec<String> = pick(done)
        .into_iter()
        .filter(|n| !supply.contains(n))
        .collect();
    let listed = |n: &String| deleted.contains(n) || done.contains(n);
    let aligned = chunks.len() == names.len()
        && chunks
            .iter()
            .zip(names)
            .all(|(c, n)| c.first().is_some_and(|h| h.ends_with(&format!(" b/{n}"))));
    if !aligned {
        let cut = lines > max;
        let unshown: Vec<String> = if cut {
            rest.into_iter().filter(|n| !listed(n)).cloned().collect()
        } else {
            Vec::new()
        };
        return Split {
            lines,
            files: names.len(),
            shown: diff.lines().take(max).collect::<Vec<_>>().join("\n"),
            sizes: vec![0; unshown.len()],
            unshown,
            skipped,
            deleted,
            done,
            supplied: Vec::new(),
        };
    }
    let mut shown: Vec<&str> = Vec::new();
    let mut unshown = Vec::new();
    let mut sizes = Vec::new();
    let mut supplied = Vec::new();
    let mut used = 0;
    let (first, rest): (Vec<_>, Vec<_>) = chunks
        .into_iter()
        .zip(names)
        .partition(|(_, n)| supply.contains(n));
    for (c, name) in first.into_iter().chain(rest) {
        if skipped.contains(name) || listed(name) {
            continue;
        }
        // Supplied files do not use up the brief's lines.
        if supply.contains(name) {
            shown.extend(c);
            supplied.push(name.clone());
        } else if used + c.len() <= max {
            used += c.len();
            shown.extend(c);
        } else {
            unshown.push(name.clone());
            sizes.push(c.len());
        }
    }
    Split {
        lines,
        files: names.len(),
        shown: shown.join("\n"),
        unshown,
        sizes,
        skipped,
        deleted,
        done,
        supplied,
    }
}

/// Diff lines one read command should print at most, so its output fits
/// in one tool result.
const BATCH_LINES: usize = 600;
/// Characters one read command may hold.
const BATCH_CHARS: usize = 1800;

/// `f` quoted for the shell a reviewer's commands run in: single quotes
/// keep spaces, `$` and backticks literal (in bash and PowerShell alike).
fn quote(f: &str) -> String {
    format!("'{}'", f.replace('\'', "'\\''"))
}

/// The commands that show the unshown files: one per folder, split so that
/// each prints at most [`BATCH_LINES`] diff lines and stays under
/// [`BATCH_CHARS`] characters. Every file is named literally.
pub fn batches(s: &Split, base: &str, tip: &str) -> Vec<String> {
    let mut groups: Vec<(String, Vec<(&str, usize)>)> = Vec::new();
    for (f, n) in s.unshown.iter().zip(&s.sizes) {
        let dir = f.rsplit_once('/').map_or("", |(d, _)| d).to_string();
        match groups.iter_mut().find(|(d, _)| *d == dir) {
            Some((_, g)) => g.push((f, *n)),
            None => groups.push((dir, vec![(f, *n)])),
        }
    }
    let head = format!("git diff {base} {tip} --");
    let mut out = Vec::new();
    for (_, g) in groups {
        let (mut cmd, mut lines, mut count) = (head.clone(), 0, 0);
        for (f, n) in g {
            let q = quote(f);
            if count > 0 && (lines + n > BATCH_LINES || cmd.len() + 1 + q.len() > BATCH_CHARS) {
                out.push(std::mem::replace(&mut cmd, head.clone()));
                (lines, count) = (0, 0);
            }
            cmd.push(' ');
            cmd.push_str(&q);
            lines += n;
            count += 1;
        }
        if count > 0 {
            out.push(cmd);
        }
    }
    out
}

/// The brief's text about the files it does not show: the ones to read,
/// the batched commands that show them, and the ones skipped.
pub fn section(s: &Split, base: &str, tip: &str) -> String {
    let mut t = String::new();
    if !s.unshown.is_empty() {
        t.push_str(&format!(
            "\n## Files not shown above\n\n\
             The diff is {} lines, more than this brief holds, so {} of its {} changed files are \
             not shown above. You have not seen the change until you have read each of them:\n\n",
            s.lines,
            s.unshown.len(),
            s.files
        ));
        for f in &s.unshown {
            t.push_str(&format!("- `{f}`\n"));
        }
        t.push_str("\nThese commands show them all, a folder at a time; run each before you reach a verdict:\n\n");
        for c in batches(s, base, tip) {
            t.push_str(&format!("- `{c}`\n"));
        }
        t.push_str(
            "\nEvery changed file must be read before a pass. aiq checks what your session's \
             commands printed: a file counts as read when its `diff --git` header and its change \
             appear in a command's output, or you read the file itself. A pass that leaves one \
             unread is refused and the review runs again; a fail is acted on only when a finding \
             names a file and line you read. Also name each on its own `read: <path>` line in \
             your verdict.\n",
        );
    }
    if !s.deleted.is_empty() {
        t.push_str(&format!(
            "\n## Files deleted\n\n\
             The change deletes these files. Their old content is not shown and you need not \
             read it; judge the deletion itself (for example, a test removed to pass). \
             `git show {base}:<path>` shows one if you must:\n\n"
        ));
        for f in &s.deleted {
            t.push_str(&format!("- `{f}`\n"));
        }
    }
    if !s.done.is_empty() {
        t.push_str(
            "\n## Files read in an earlier round\n\n\
             An earlier round of this review read these changed files and passed them. They \
             are not shown and you need not read them again:\n\n",
        );
        for f in &s.done {
            t.push_str(&format!("- `{f}`\n"));
        }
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
    use super::{Given, fit};

    fn sup(s: &[String]) -> Given<'_> {
        Given {
            supply: s,
            ..Given::default()
        }
    }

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
        let s = fit(DIFF, &names(), 800, Given::default(), |_| false);
        assert_eq!(s.shown, DIFF.trim_end());
        assert!(s.unshown.is_empty() && s.skipped.is_empty());
        assert_eq!((s.lines, s.files), (10, 3));
    }

    #[test]
    fn a_large_diff_shows_whole_files_and_lists_the_rest() {
        // a (3 lines) fits, b (5) does not, c (2) still fits after a.
        let s = fit(DIFF, &names(), 6, Given::default(), |_| false);
        assert_eq!(
            s.shown,
            "diff --git a/a.txt b/a.txt\n+a1\n+a2\ndiff --git a/c.txt b/c.txt\n+c1"
        );
        assert_eq!(s.unshown, ["b.txt"]);
    }

    #[test]
    fn a_file_a_first_review_left_unread_is_shown_first_whatever_its_size() {
        // b (5 lines) is shown first and whole; a (3) and c (2) still get
        // the brief's own lines.
        let s = fit(DIFF, &names(), 5, sup(&["b.txt".to_string()]), |_| false);
        assert!(
            s.shown.starts_with("diff --git a/b.txt b/b.txt\n+b1"),
            "{}",
            s.shown
        );
        assert!(s.unshown.is_empty(), "{:?}", s.unshown);
        let s = fit(DIFF, &names(), 3, sup(&["b.txt".to_string()]), |_| false);
        assert_eq!(s.unshown, ["c.txt"]);
    }

    #[test]
    fn a_skipped_file_is_neither_shown_nor_to_read() {
        let s = fit(DIFF, &names(), 6, Given::default(), |n| n == "b.txt");
        assert!(!s.shown.contains("+b1"));
        assert!(s.unshown.is_empty());
        assert_eq!(s.skipped, ["b.txt"]);
    }

    #[test]
    fn unshown_files_are_read_in_batches_by_folder_with_literal_quoted_paths() {
        let s = super::Split {
            lines: 0,
            files: 4,
            shown: String::new(),
            unshown: ["a/x.rs", "b/y z.rs", "a/$w`.rs", "a/it's.rs"]
                .map(String::from)
                .to_vec(),
            sizes: vec![300, 10, 200, 200],
            skipped: Vec::new(),
            deleted: Vec::new(),
            done: Vec::new(),
            supplied: Vec::new(),
        };
        let b = super::batches(&s, "B", "T");
        assert_eq!(
            b,
            [
                "git diff B T -- 'a/x.rs' 'a/$w`.rs'",
                "git diff B T -- 'a/it'\\''s.rs'",
                "git diff B T -- 'b/y z.rs'",
            ]
        );
        let text = super::section(&s, "B", "T");
        assert!(text.contains("- `b/y z.rs`\n"), "{text}");
        assert!(text.contains("`diff --git` header"), "{text}");
    }

    #[test]
    fn a_diff_that_does_not_match_its_names_lists_every_file_when_cut() {
        let s = fit(DIFF, &names()[..2], 4, Given::default(), |_| false);
        assert_eq!(s.shown.lines().count(), 4);
        assert_eq!(s.unshown, ["a.txt", "b.txt"]);
        assert!(
            fit(DIFF, &names()[..2], 800, Given::default(), |_| false)
                .unshown
                .is_empty()
        );
    }

    #[test]
    fn a_deleted_file_is_listed_by_name_never_shown_nor_to_read() {
        // b.txt is deleted, c.txt was read in an earlier round: with room
        // for one small file only, a is shown and nothing is left to read.
        let deleted = ["b.txt".to_string()];
        let done = ["c.txt".to_string()];
        let given = Given {
            supply: &[],
            done: &done,
            deleted: &deleted,
        };
        let s = fit(DIFF, &names(), 3, given, |_| false);
        assert_eq!(s.shown, "diff --git a/a.txt b/a.txt\n+a1\n+a2");
        assert!(s.unshown.is_empty(), "{:?}", s.unshown);
        assert_eq!(
            (s.deleted.as_slice(), s.done.as_slice()),
            (&deleted[..], &done[..])
        );
        let text = super::section(&s, "B", "T");
        assert!(text.contains("## Files deleted"), "{text}");
        assert!(text.contains("- `b.txt`\n"), "{text}");
        assert!(text.contains("`git show B:<path>`"), "{text}");
        assert!(text.contains("## Files read in an earlier round"), "{text}");
        assert!(!text.contains("## Files not shown above"), "{text}");
        // Even when the diff and its names do not line up.
        let s = fit(DIFF, &names()[..2], 1, given, |_| false);
        assert_eq!(s.unshown, ["a.txt"]);
    }

    #[test]
    fn only_a_whole_supplied_diff_counts_and_deletion_wins_over_supply() {
        let asked = ["b.txt".to_string(), "c.txt".to_string()];
        let deleted = ["c.txt".to_string()];
        let given = Given {
            supply: &asked,
            done: &[],
            deleted: &deleted,
        };
        let s = fit(DIFF, &names(), 3, given, |_| false);
        assert_eq!(s.supplied, ["b.txt"]);
        assert_eq!(s.deleted, ["c.txt"]);
        // Names that do not match their chunks: nothing counts as supplied,
        // and every live file stays to read.
        let wrong = ["a.txt", "c.txt", "b.txt"].map(String::from).to_vec();
        let s = fit(DIFF, &wrong, 3, sup(&asked[..1]), |_| false);
        assert!(s.supplied.is_empty());
        assert_eq!(s.unshown, ["a.txt", "c.txt", "b.txt"]);
    }
}
