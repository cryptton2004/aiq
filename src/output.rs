//! Command results: a JSON value (for `--json`) plus a short text rendering.

use crate::console::{Line, Tone};
use serde_json::Value;
use std::io::Write;

pub struct Output {
    pub json: Value,
    pub text: String,
    /// What each line of `text` means; a line with no tone is plain.
    pub tones: Vec<Tone>,
    pub exit: i32,
}

impl Output {
    pub fn new(json: Value, text: impl Into<String>) -> Self {
        Output {
            json,
            text: text.into(),
            tones: Vec::new(),
            exit: 0,
        }
    }

    /// The result with its text given as lines that each have a tone.
    pub fn toned(json: Value, lines: Vec<Line>) -> Self {
        let (tones, text): (Vec<_>, Vec<_>) = lines.into_iter().unzip();
        Output {
            tones,
            ..Output::new(json, text.join("\n"))
        }
    }

    pub fn print(&self, json_mode: bool) {
        if json_mode {
            let _ = writeln!(std::io::stdout().lock(), "{}", self.json);
            return;
        }
        let t = self.text.trim_end_matches('\n');
        let tones = self
            .tones
            .iter()
            .copied()
            .chain(std::iter::repeat(Tone::Plain));
        let lines: Vec<Line> = tones.zip(t.lines().map(str::to_string)).collect();
        crate::console::out(&lines);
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
