//! ait's limits on what it is given, applied before every call.
//!
//! ait refuses a title over 300 characters, evidence or a criterion over
//! 500 characters, a `--ran` text over 500 bytes and a body over 1,000,000
//! bytes (`INVALID_INPUT`, not retryable). Much of what
//! aiq writes there comes from workers (an evidence job's lines, a
//! planner's child titles) or grows with the work (a main-red bug's title
//! lists its failing tests), so a refusal used to come back on every tick
//! for the same text (2026-12-14: one evidence line over 500 characters
//! stopped the whole factory for hours). Every text is fitted here once,
//! for every caller:
//!
//! - **Evidence** keeps its proof keys (`test:...`, `commit:...`, a bare
//!   `review:`) whole and in order and drops the prose around them first.
//!   Keys are never cut: evidence whose keys alone are too long is left
//!   for its caller to refuse ([`fits`]).
//! - **Anything else** is cut at a word boundary, ending in `…`.

/// ait's longest title (characters).
pub const TITLE_MAX: usize = 300;
/// ait's longest evidence or criterion (characters).
pub const TEXT_MAX: usize = 500;
/// ait's longest `--ran` text (bytes).
pub const RAN_BYTES: usize = 500;
/// ait's longest issue body (bytes).
pub const BODY_BYTES: usize = 1_000_000;

/// `args` with every text ait limits fitted to its limit. Evidence whose
/// keys alone are too long is passed as it is: see [`fit_evidence`].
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
            "--ran" => cut_bytes(v, RAN_BYTES),
            "--body" => cut_bytes(v, BODY_BYTES),
            "--criteria" | "--add" => v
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
    cut_by(s, max, len)
}

/// `s` cut to at most `max` bytes at a word boundary, ending in `…` (three
/// bytes, counted).
pub fn cut_bytes(s: &str, max: usize) -> String {
    cut_by(s, max, str::len)
}

fn cut_by(s: &str, max: usize, size: fn(&str) -> usize) -> String {
    if size(s) <= max {
        return s.to_string();
    }
    let room = max.saturating_sub(size("…"));
    // One pass over the characters, each measured on its own: the longest
    // prefix within `room`, ending on a character boundary.
    let mut used = 0;
    let mut end = 0;
    for (at, c) in s.char_indices() {
        let mut buf = [0u8; 4];
        let w = size(c.encode_utf8(&mut buf));
        if used + w > room {
            break;
        }
        used += w;
        end = at + c.len_utf8();
    }
    let head = &s[..end];
    // Back to the last space when that keeps at least half the room.
    let head = match head.rfind(char::is_whitespace) {
        Some(at) if size(&head[..at]) >= room / 2 => head[..at].trim_end(),
        _ => head,
    };
    format!("{head}…")
}

/// A proof key: `<kind>:<value>`, the kind a word, the value not empty
/// (a bare `review:` is a key too).
fn is_key(token: &str) -> bool {
    token.split_once(':').is_some_and(|(k, v)| {
        (!v.is_empty() || k == "review")
            && k.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && k.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

/// Evidence fitted to `max` characters with every proof key kept whole:
/// the prose goes first. Keys are never cut: when they alone are too long,
/// the text is returned as it is and [`fits`] says so, for the caller to
/// refuse it (a key cut off would leave proof aiq checked unwritten).
pub fn fit_evidence(s: &str, max: usize) -> String {
    if len(s) <= max {
        return s.to_string();
    }
    let keys: Vec<&str> = crate::proof::tokens(s).filter(|t| is_key(t)).collect();
    let keys = keys.join(" ");
    // After `;`, so a last `test:` key never reads as a spaced phrase.
    let marked = format!("{keys}; aiq cut the rest (over ait's {max} characters)");
    if !keys.is_empty() && len(&marked) <= max {
        marked
    } else if !keys.is_empty() && len(&keys) <= max {
        keys
    } else if keys.is_empty() {
        cut(s, max)
    } else {
        s.to_string()
    }
}

/// Whether evidence fits ait once fitted.
pub fn fits(evidence: &str) -> bool {
    len(&fit_evidence(evidence, TEXT_MAX)) <= TEXT_MAX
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
        assert!(fit.starts_with("test:CartTotalsTests.AddsTax commit:abc1234; "));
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
        // `--ran` is counted in bytes: 400 `é` are 800.
        assert!(a[6].len() <= RAN_BYTES && a[6].ends_with('…'));
        let long = "y".repeat(501);
        assert!(fit_args(&["x", "--ran", &long])[2].len() <= RAN_BYTES);
        let two = format!("ok\n{}", "z".repeat(600));
        let add = fit_args(&["criteria", "APP-1-01", "--add", &two]);
        assert_eq!(add[3].lines().next(), Some("ok"));
    }

    #[test]
    fn a_huge_body_is_cut_in_one_pass() {
        let body = "a".repeat(BODY_BYTES + 10);
        let t = std::time::Instant::now();
        let cut = fit_args(&["add", "APP", "t", "--body", &body]);
        assert!(cut[4].len() <= BODY_BYTES && cut[4].ends_with('…'));
        assert!(t.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn keys_are_never_cut_and_a_bare_review_is_kept() {
        let prose = "x ".repeat(300);
        let fit = fit_evidence(&format!("review: {prose} test:A.B"), TEXT_MAX);
        assert!(fit.starts_with("review: test:A.B; "), "{fit}");
        assert!(crate::testkeys::spaced(&fit).is_empty(), "{fit}");
        let many: Vec<String> = (0..60).map(|i| format!("test:Suite.Case{i}")).collect();
        let many = many.join(" ");
        assert_eq!(fit_evidence(&many, TEXT_MAX), many);
        assert!(!fits(&many) && fits("test:A.B"));
    }
}
