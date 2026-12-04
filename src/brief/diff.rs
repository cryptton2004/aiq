//! The diff a review brief shows inline, cut at whole files.

/// Splits a diff into the lines a review brief shows and the files it
/// leaves out: whole files, in diff order, while they fit in `max` lines;
/// a file is never cut in the middle. `names` are the changed paths in the
/// same order (`git diff --name-only`). If the two do not line up, the
/// first `max` lines are shown and, when that is not the whole diff, every
/// file is listed as one to read.
pub(super) fn split<'a>(
    diff: &'a str,
    names: &[String],
    max: usize,
) -> (Vec<&'a str>, Vec<String>) {
    let mut chunks: Vec<Vec<&str>> = Vec::new();
    for l in diff.lines() {
        match chunks.last_mut() {
            Some(c) if !l.starts_with("diff --git ") => c.push(l),
            _ => chunks.push(vec![l]),
        }
    }
    if chunks.len() != names.len() {
        let lines: Vec<&str> = diff.lines().collect();
        let cut = lines.len() > max;
        return (
            lines.into_iter().take(max).collect(),
            if cut { names.to_vec() } else { Vec::new() },
        );
    }
    let mut shown = Vec::new();
    let mut unshown = Vec::new();
    for (c, name) in chunks.into_iter().zip(names) {
        if shown.len() + c.len() <= max {
            shown.extend(c);
        } else {
            unshown.push(name.clone());
        }
    }
    (shown, unshown)
}

#[cfg(test)]
mod tests {
    use super::split;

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
        let (shown, unshown) = split(DIFF, &names(), 800);
        assert_eq!(shown.len(), 10);
        assert!(unshown.is_empty());
    }

    #[test]
    fn a_large_diff_shows_whole_files_and_lists_the_rest() {
        // a (3 lines) fits, b (5) does not, c (2) still fits after a.
        let (shown, unshown) = split(DIFF, &names(), 6);
        assert_eq!(
            shown.join("\n"),
            "diff --git a/a.txt b/a.txt\n+a1\n+a2\ndiff --git a/c.txt b/c.txt\n+c1"
        );
        assert_eq!(unshown, ["b.txt"]);
    }

    #[test]
    fn a_diff_that_does_not_match_its_names_lists_every_file_when_cut() {
        let (shown, unshown) = split(DIFF, &names()[..2], 4);
        assert_eq!(shown.len(), 4);
        assert_eq!(unshown, ["a.txt", "b.txt"]);
        let (_, unshown) = split(DIFF, &names()[..2], 800);
        assert!(unshown.is_empty());
    }
}
