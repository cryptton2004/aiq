//! A review refusal whose findings are all about comments or docs is a
//! mechanical edit: it gets one more automatic rework round per issue,
//! even past `review_rounds` (four refusals woke the owner for a sentence
//! in a comment, 2026-12-15). A repeat finding or the total refusal limit
//! still blocks. `review_comment_round = off` turns it off.

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::git;

/// Said in a refusal that is comment-only; a second one finds it in the
/// issue's notes and blocks as usual.
pub const MARK: &str = "; the findings are all comments or docs: one more automatic round";

const DOC_EXT: &[&str] = &["md", "txt", "rst", "adoc"];
const DOC_LENSES: &[&str] = &["docs", "doc", "comments", "comment"];
const COMMENT_START: &[&str] = &["//", "#", "/*", "*", "--", "<!--", "'", ";", "%", "\"\"\""];

/// Is this line only a comment (or blank)?
pub fn is_comment(line: &str) -> bool {
    let l = line.trim();
    l.is_empty() || COMMENT_START.iter().any(|c| l.starts_with(c))
}

/// `file:12` or `file:9-10` as the file and its lines.
fn place(w: &str) -> Option<(&str, usize, usize)> {
    let (f, n) = w.trim().rsplit_once(':')?;
    let (a, b) = n.split_once('-').unwrap_or((n, n));
    let (a, b) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (a >= 1 && b >= a).then_some((f.trim(), a, b))
}

/// Is one finding (`lens | where | text`) about comments or docs only?
/// `text_of` reads a file at the reviewed tip.
pub fn finding(f: &str, text_of: &mut dyn FnMut(&str) -> Option<String>) -> bool {
    let mut parts = f.splitn(3, '|').map(str::trim);
    let (lens, at) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if DOC_LENSES.contains(&lens.to_lowercase().as_str()) {
        return true;
    }
    let Some((file, a, b)) = place(at) else {
        return false;
    };
    let ext = file.rsplit_once('.').map(|(_, e)| e.to_lowercase());
    if ext.is_some_and(|e| DOC_EXT.contains(&e.as_str())) {
        return true;
    }
    let Some(text) = text_of(file) else {
        return false;
    };
    let lines: Vec<&str> = text.lines().collect();
    b <= lines.len() && lines[a - 1..b].iter().all(|l| is_comment(l))
}

/// Are all of a fail's `findings` about comments or docs, at `tip`?
pub fn all(repo: &Repo, cfg: &Config, tip: &str, findings: &[String]) -> Result<bool> {
    if cfg.get("review_comment_round", "on") == "off" || findings.is_empty() || tip.is_empty() {
        return Ok(false);
    }
    let mut text_of =
        |f: &str| -> Option<String> { git::ok(&repo.root, &["show", &format!("{tip}:{f}")]).ok() };
    Ok(findings.iter().all(|f| finding(f, &mut text_of)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comment_and_doc_findings_are_mechanical() {
        let src = "fn a() {}\n/// Adds tax.\n// and rounds\nlet x = 1;\n";
        let mut text = |_: &str| Some(src.to_string());
        assert!(finding(
            "tests | src/a.rs:2-3 | say what it returns",
            &mut text
        ));
        assert!(!finding("tests | src/a.rs:3-4 | x is wrong", &mut text));
        assert!(finding("readability | docs/guide.md:9 | typo", &mut text));
        assert!(finding("docs | src/a.rs:4 | explain x", &mut text));
        assert!(!finding("scope | | also renames the API", &mut text));
        assert!(!finding("tests | src/a.rs:9 | past the end", &mut text));
    }
}
