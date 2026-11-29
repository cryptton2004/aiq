//! Command results: a JSON value (for `--json`) plus a short text rendering.

use serde_json::Value;
use std::io::Write;

pub struct Output {
    pub json: Value,
    pub text: String,
    pub exit: i32,
}

impl Output {
    pub fn new(json: Value, text: impl Into<String>) -> Self {
        Output {
            json,
            text: text.into(),
            exit: 0,
        }
    }

    pub fn print(&self, json_mode: bool) {
        let mut out = std::io::stdout().lock();
        if json_mode {
            let _ = writeln!(out, "{}", self.json);
        } else {
            let t = self.text.trim_end_matches('\n');
            if !t.is_empty() {
                let _ = writeln!(out, "{t}");
            }
        }
    }
}

/// One line of untrusted text (a commit subject, a path): control
/// characters removed, cut to `max` characters.
pub fn line(s: &str, max: usize) -> String {
    let one: String = s
        .chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    if one.chars().count() > max {
        let cut: String = one.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        one
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_escape_sequences() {
        assert_eq!(line("a\u{1b}[31mb\nc", 20), "a[31mb c");
        assert_eq!(line("abcdef", 4), "abc…");
    }
}
