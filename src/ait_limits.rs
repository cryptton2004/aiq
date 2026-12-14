//! ait's limits on what it is given, applied before every call.
//!
//! ait refuses a title over 300 characters and evidence, a criterion or a
//! `--ran` text over 500 (`INVALID_INPUT`, not retryable). Much of what
//! aiq writes there comes from workers (an evidence job's lines, a
//! planner's child titles) or grows with the work (a main-red bug's title
//! lists its failing tests), so a refusal used to come back on every tick
//! for the same text (2026-12-14: one evidence line over 500 characters
//! stopped the whole factory for hours). Every text is fitted here once,
//! for every caller:
//!
//! - **Evidence** keeps its proof keys (`test:...`, `commit:...`) whole and
//!   in order and drops the prose around them first; only when the keys
//!   alone are too long is the text cut (a key lost that way leaves its
//!   criterion unproven, which the usual proof checks then send back).
//! - **Anything else** is cut at a word boundary, ending in `…`.
//!
//! Counted in characters, as ait counts them.

/// ait's longest title.
pub const TITLE_MAX: usize = 300;
/// ait's longest evidence, criterion and `--ran` text.
pub const TEXT_MAX: usize = 500;

/// `args` with every text ait limits fitted to its limit.
pub fn fit_args(args: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    // `ait add <prefix> <title> ...`: the title is the second word.
    if args.first() == Some(&"add") && args.len() > 2 && !args[2].starts_with("--") {
        out[2] = cut(args[2], TITLE_MAX);
    }
    for i in 1..args.len() {
        let v = args[i];
        out[i] = match args[i - 1] {
            "--title" => cut(v, TITLE_MAX),
            "--evidence" => fit_evidence(v, TEXT_MAX),
            "--ran" | "--add" => cut(v, TEXT_MAX),
            "--criteria" => v
                .lines()
                .map(|l| cut(l, TEXT_MAX))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => continue,
        };
    }
    out
}

fn len(s: &str) -> usize {
    s.chars().count()
}

/// `s` cut to at most `max` characters at a word boundary, ending in `…`.
pub fn cut(s: &str, max: usize) -> String {
    if len(s) <= max {
        return s.to_string();
    }
    let room = max.saturating_sub(1);
    let head: String = s.chars().take(room).collect();
    // Back to the last space when that keeps at least half the room.
    let head = match head.rfind(char::is_whitespace) {
        Some(at) if len(&head[..at]) >= room / 2 => head[..at].trim_end().to_string(),
        _ => head,
    };
    format!("{head}…")
}

/// A proof key: `<kind>:<value>`, the kind a word, the value not empty.
fn is_key(token: &str) -> bool {
    token.split_once(':').is_some_and(|(k, v)| {
        !k.is_empty()
            && !v.is_empty()
            && k.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && k.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

/// Evidence fitted to `max` characters with its proof keys kept whole.
pub fn fit_evidence(s: &str, max: usize) -> String {
    if len(s) <= max {
        return s.to_string();
    }
    let keys: Vec<&str> = crate::proof::tokens(s).filter(|t| is_key(t)).collect();
    let keys = keys.join(" ");
    let marked = format!("{keys} (aiq cut the rest: over ait's {max} characters)");
    if !keys.is_empty() && len(&marked) <= max {
        marked
    } else if !keys.is_empty() && len(&keys) <= max {
        keys
    } else {
        cut(s, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_texts_are_left_alone() {
        let args = [
            "criteria",
            "APP-1-01",
            "--check",
            "1",
            "--evidence",
            "test:A.B",
        ];
        assert_eq!(fit_args(&args), args.map(String::from).to_vec());
    }

    #[test]
    fn long_evidence_keeps_its_keys_and_drops_the_prose() {
        let prose = "because the totals now add tax, which the case covers ".repeat(12);
        let ev = format!("test:CartTotalsTests.AddsTax; {prose} commit:abc1234");
        let fit = fit_evidence(&ev, TEXT_MAX);
        assert!(len(&fit) <= TEXT_MAX);
        assert!(fit.starts_with("test:CartTotalsTests.AddsTax commit:abc1234"));
        assert_eq!(
            crate::proof::keys(&fit, "test"),
            ["CartTotalsTests.AddsTax"]
        );
    }

    #[test]
    fn evidence_with_no_keys_is_cut_at_a_word() {
        let ev = "word ".repeat(200);
        let fit = fit_evidence(&ev, TEXT_MAX);
        assert!(len(&fit) <= TEXT_MAX && fit.ends_with("word…"));
    }

    #[test]
    fn titles_criteria_and_ran_are_cut_to_their_limits() {
        let t = "é".repeat(400);
        let c = format!("short\n{}", "x".repeat(600));
        let a = fit_args(&["add", "APP", &t, "--criteria", &c, "--ran", &t]);
        assert_eq!(len(&a[2]), TITLE_MAX);
        let lines: Vec<&str> = a[4].lines().collect();
        assert_eq!(lines[0], "short");
        assert_eq!(len(lines[1]), TEXT_MAX);
        assert_eq!(a[6], t);
        let long = "y".repeat(501);
        assert_eq!(len(&fit_args(&["x", "--ran", &long])[2]), TEXT_MAX);
    }
}
