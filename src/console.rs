//! The one place that prints aiq's text for people. A line's colour says
//! what it means.
//!
//! The programs aiq starts share its console window, and on Windows any of
//! them can leave its colour behind. So on a terminal every line starts
//! with a reset, in the same write as its text.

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
    Raw,
    /// A terminal that takes no escape codes: text only.
    Clean,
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
    let terminal = s.is_terminal();
    write(&mut s, terminal, false, lines);
    let _ = s.flush();
}

pub fn err(lines: &[Line]) {
    let mut s = std::io::stderr().lock();
    let terminal = s.is_terminal();
    write(&mut s, terminal, true, lines);
}

/// One write per line, each asking for escape codes again: a program aiq
/// started may change the console between two lines.
fn write(s: &mut impl Write, terminal: bool, stderr: bool, lines: &[Line]) {
    for l in lines {
        let paint = paint(terminal, terminal && escapes(stderr));
        let _ = s.write_all(render(paint, l).as_bytes());
    }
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

fn paint(terminal: bool, escapes: bool) -> Paint {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A program reads what `--json` prints, stderr included.
    let force =
        set("CLICOLOR_FORCE").is_some_and(|v| v != "0") && !crate::args::Args::wants_json(&args);
    choose(terminal, escapes, set("NO_COLOR").is_some(), force)
}

fn choose(terminal: bool, escapes: bool, no_color: bool, force: bool) -> Paint {
    match (terminal, escapes) {
        (true, false) => Paint::Clean,
        (true, true) if no_color => Paint::Reset,
        (true, true) => Paint::Colour,
        (false, _) if force && !no_color => Paint::Colour,
        (false, _) => Paint::Raw,
    }
}

fn render(paint: Paint, (tone, text): &Line) -> String {
    // Text from git, ait or a worker must not steer the terminal.
    let clean = || -> String {
        text.chars()
            .filter(|c| *c == '\t' || !c.is_control())
            .collect()
    };
    match paint {
        Paint::Raw => format!("{text}\n"),
        Paint::Clean => format!("{}\n", clean()),
        Paint::Reset => format!("{RESET}{}{RESET}\n", clean()),
        Paint::Colour => format!("{RESET}{}{}{RESET}\n", tone.code(), clean()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_only_on_a_terminal_unless_forced() {
        assert_eq!(choose(true, true, false, false), Paint::Colour);
        assert_eq!(choose(true, true, true, true), Paint::Reset);
        assert_eq!(choose(false, false, false, false), Paint::Raw);
        assert_eq!(choose(false, false, false, true), Paint::Colour);
        assert_eq!(choose(false, false, true, true), Paint::Raw);
        // Forcing colours never sends codes to a console that shows them raw.
        assert_eq!(choose(true, false, false, true), Paint::Clean);
    }

    #[test]
    fn a_terminal_line_starts_from_a_reset_and_steers_nothing() {
        let l = (Tone::Bad, "a\u{1b}[34mb".to_string());
        assert_eq!(
            render(Paint::Colour, &l),
            "\u{1b}[0m\u{1b}[31ma[34mb\u{1b}[0m\n"
        );
        assert_eq!(render(Paint::Reset, &l), "\u{1b}[0ma[34mb\u{1b}[0m\n");
        assert_eq!(render(Paint::Clean, &l), "a[34mb\n");
        assert_eq!(render(Paint::Raw, &l), "a\u{1b}[34mb\n");
    }
}
