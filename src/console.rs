//! The one place that prints aiq's text for people. A line's colour says
//! what it means; it never carries over from another program.
//!
//! The programs aiq starts share its console window, and on Windows any of
//! them can change the window's current colour. So on a terminal every line
//! starts with a reset, in the same write as its text.

use std::io::{IsTerminal, Write};

/// What a line means to the owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Plain,
    /// Published: green.
    Good,
    /// Waits for the owner: yellow.
    Waits,
    /// Something failed: red.
    Bad,
}

pub type Line = (Tone, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Paint {
    /// Not a terminal: the text exactly as it is.
    None,
    /// A terminal whose user wants no colours: resets only.
    Reset,
    Colour,
}

const RESET: &str = "\u{1b}[0m";

impl Tone {
    fn code(self) -> &'static str {
        match self {
            Tone::Plain => "",
            Tone::Good => "\u{1b}[32m",
            Tone::Waits => "\u{1b}[33m",
            Tone::Bad => "\u{1b}[31m",
        }
    }
}

/// `text` with one tone for all of its lines.
pub fn lines(tone: Tone, text: &str) -> Vec<Line> {
    text.lines().map(|l| (tone, l.to_string())).collect()
}

pub fn out(lines: &[Line]) {
    let mut s = std::io::stdout().lock();
    let terminal = s.is_terminal() && escapes(false);
    let _ = s.write_all(render(paint(terminal), lines).as_bytes());
    let _ = s.flush();
}

pub fn err(lines: &[Line]) {
    let mut s = std::io::stderr().lock();
    let terminal = s.is_terminal() && escapes(true);
    let _ = s.write_all(render(paint(terminal), lines).as_bytes());
}

/// One message on stderr.
pub fn say(tone: Tone, text: &str) {
    err(&lines(tone, text));
}

/// Whether the terminal takes escape codes. On Windows they are turned on
/// before every write, because a program aiq started may have turned them off.
fn escapes(stderr: bool) -> bool {
    #[cfg(windows)]
    return crate::win::console_escapes(stderr);
    #[cfg(not(windows))]
    {
        let _ = stderr;
        std::env::var_os("TERM").is_none_or(|t| t != "dumb")
    }
}

fn paint(terminal: bool) -> Paint {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    choose(
        terminal,
        set("NO_COLOR").is_some(),
        set("CLICOLOR_FORCE").is_some_and(|v| v != "0"),
    )
}

fn choose(terminal: bool, no_color: bool, force: bool) -> Paint {
    match (terminal, no_color) {
        (true, true) => Paint::Reset,
        (false, true) => Paint::None,
        (true, false) => Paint::Colour,
        (false, false) if force => Paint::Colour,
        (false, false) => Paint::None,
    }
}

fn render(paint: Paint, lines: &[Line]) -> String {
    let mut s = String::new();
    for (tone, text) in lines {
        if paint == Paint::None {
            s.push_str(text);
        } else {
            s.push_str(RESET);
            if paint == Paint::Colour {
                s.push_str(tone.code());
            }
            // Text from git, ait or a worker must not steer the terminal.
            s.extend(text.chars().filter(|c| *c == '\t' || !c.is_control()));
            s.push_str(RESET);
        }
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_only_on_a_terminal_unless_forced() {
        assert_eq!(choose(true, false, false), Paint::Colour);
        assert_eq!(choose(true, true, true), Paint::Reset);
        assert_eq!(choose(false, false, false), Paint::None);
        assert_eq!(choose(false, false, true), Paint::Colour);
        assert_eq!(choose(false, true, true), Paint::None);
    }

    #[test]
    fn every_terminal_line_starts_from_a_reset() {
        let l = [
            (Tone::Bad, "a\u{1b}[34mb".to_string()),
            (Tone::Plain, "c".to_string()),
        ];
        assert_eq!(
            render(Paint::Colour, &l),
            "\u{1b}[0m\u{1b}[31ma[34mb\u{1b}[0m\n\u{1b}[0mc\u{1b}[0m\n"
        );
        assert_eq!(
            render(Paint::Reset, &l),
            "\u{1b}[0ma[34mb\u{1b}[0m\n\u{1b}[0mc\u{1b}[0m\n"
        );
        assert_eq!(render(Paint::None, &l), "a\u{1b}[34mb\nc\n");
    }
}
