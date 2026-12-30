//! When a refine job's word that the merge does not build counts.

/// A refine job's clear word that the merge does not build: its first
/// `BROKEN: <file>: <error>` line whose file `exists`, with an error after
/// it that does not start by denying one. Anything else proves nothing: the
/// gate builds the merge anyway.
pub fn proven(text: &str, exists: impl Fn(&str) -> bool) -> Option<String> {
    lines(text)
        .find(|l| file_and_error(l).is_some_and(|(file, error)| says_error(error) && exists(&file)))
        .map(|l| crate::output::line(l, 300))
}

/// What follows `BROKEN:` on each line that starts with it.
pub fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("BROKEN:"))
        .map(str::trim)
}

/// Whether the words after the file tell of an error ("no errors found"
/// tells of none).
fn says_error(error: &str) -> bool {
    let first = error
        .split(|c: char| !c.is_alphanumeric())
        .find(|w| !w.is_empty())
        .unwrap_or("")
        .to_lowercase();
    let denies = matches!(
        first.as_str(),
        "" | "no" | "none" | "nothing" | "not" | "ok" | "n" | "unknown"
    );
    let low = error.to_lowercase();
    let fine = ["succe", "zero error", "0 errors"]
        .iter()
        .any(|w| low.contains(w));
    !fine && (!denies || low.contains("no such") || low.contains("not found"))
}

/// `src/F.cs(60,70): error CS1503: ...` as its file (with `/`, without the
/// position) and its error.
fn file_and_error(line: &str) -> Option<(String, &str)> {
    // A position may be followed by the error with no space (`F.cs:12:x`).
    let (at, error) = line.split_once(": ").or_else(|| line.rsplit_once(':'))?;
    let mut file = at.trim_matches('`');
    let position = |c: char| c.is_ascii_digit() || matches!(c, ',' | '-' | ' ');
    if let Some((f, p)) = file.strip_suffix(')').and_then(|f| f.rsplit_once('('))
        && p.chars().all(position)
    {
        file = f;
    }
    while let Some((f, n)) = file.rsplit_once(':')
        && n.chars().all(position)
    {
        file = f;
    }
    let file = file.trim().replace('\\', "/");
    Some((file.trim_start_matches("./").to_string(), error.trim()))
}

#[cfg(test)]
mod tests {
    use super::proven;

    #[test]
    fn only_a_file_and_an_error_prove_a_broken_merge() {
        let there = |f: &str| f == "src/F.cs";
        let heard = |t: &str| proven(t, there);
        for (said, want) in [
            (
                "Done.\nBROKEN: src/F.cs: CS1503 argument 5",
                "src/F.cs: CS1503 argument 5",
            ),
            (
                "BROKEN: src/F.cs(60,70): error CS1503: Argument 3",
                "src/F.cs(60,70): error CS1503: Argument 3",
            ),
            (
                "BROKEN: src/F.cs:12: no such name",
                "src/F.cs:12: no such name",
            ),
            (
                "BROKEN: `src\\F.cs`: no such name",
                "`src\\F.cs`: no such name",
            ),
            ("BROKEN: src/F.cs:12:error X1", "src/F.cs:12:error X1"),
            ("BROKEN: none\nBROKEN: src/F.cs: CS1", "src/F.cs: CS1"),
        ] {
            assert_eq!(heard(said).as_deref(), Some(want), "{said}");
        }
        // What jobs wrote when they saw nothing broken (2026-12-04 to 22):
        // each was refused for its words.
        for said in [
            "BROKEN: none",
            "BROKEN: not determined (build not run; a test may still pass the old parameters)",
            "BROKEN: none found by reading the merged files. I did not check the build.",
            "I found nothing that shows the merge fails to build, so there is no `BROKEN:` line.",
            "The first build failed only on a missing restore; then it succeeded.",
            "BROKEN: src/Gone.cs: CS1503 argument 5",
            "BROKEN: src/F.cs: ",
            "BROKEN: src/F.cs: no errors found",
            "BROKEN: src/F.cs: not determined",
            "BROKEN: src/F.cs: compilation succeeded",
            "BROKEN: src/F.cs: builds successfully, zero errors",
            "BROKEN: : CS1503",
        ] {
            assert_eq!(heard(said), None, "{said}");
        }
    }
}
