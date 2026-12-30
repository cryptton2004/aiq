//! Structured errors: every failure has a stable `code`, a human `message`,
//! a `retryable` hint and a process exit code (the same codes as ait).

use std::io::Write;

#[derive(Debug)]
pub struct AiqError {
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
    /// What to run next, printed as the last line of a text refusal.
    pub next: Option<String>,
    pub details: Option<serde_json::Value>,
}

pub type Result<T> = std::result::Result<T, AiqError>;

impl AiqError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        AiqError {
            code,
            message: message.into(),
            retryable: false,
            next: None,
            details: None,
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        AiqError::new("USAGE", message)
    }

    pub fn config(message: impl Into<String>) -> Self {
        AiqError::new("CONFIG", message)
    }

    pub fn git(message: impl Into<String>) -> Self {
        AiqError::new("GIT", message)
    }

    pub fn retryable(mut self) -> Self {
        self.retryable = true;
        self
    }

    pub fn next(mut self, next: impl Into<String>) -> Self {
        self.next = Some(next.into());
        self
    }

    /// Exit codes (docs/COMMANDS.md): 0 ok, 1 error, 2 usage/config,
    /// 3 not found, 4 refused, 5 busy, 6 nothing to do, 7 check failed.
    pub fn exit_code(&self) -> i32 {
        match self.code {
            "USAGE" | "CONFIG" => 2,
            "NOT_FOUND" => 3,
            "REFUSED" | "NOT_FAST_FORWARD" => 4,
            "BUSY" | "UNREACHABLE" | "AGENT_LOST" => 5,
            "NOTHING_TO_DO" => 6,
            "CHECK_FAILED" => 7,
            _ => 1,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        let mut e = serde_json::json!({
            "code": self.code,
            "message": self.message,
            "retryable": self.retryable,
        });
        if let Some(o) = e.as_object_mut() {
            if let Some(n) = &self.next {
                o.insert("next".to_string(), serde_json::json!(n));
            }
            if let Some(d) = &self.details {
                o.insert("details".to_string(), d.clone());
            }
        }
        serde_json::json!({ "error": e })
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        let l: Vec<String> = self.lines().into_iter().map(|(_, l)| l).collect();
        l.join("\n")
    }

    /// The text as terminal lines: red, but for what to run next and a
    /// queue with nothing to do, which is no failure.
    fn lines(&self) -> Vec<crate::console::Line> {
        use crate::console::{Tone, lines};
        let tone = if self.code == "NOTHING_TO_DO" {
            Tone::Plain
        } else {
            Tone::Bad
        };
        let hint = if self.retryable { " (retryable)" } else { "" };
        let head = format!("aiq: error [{}]: {}{hint}", self.code, self.message);
        let mut t = lines(tone, &head);
        if let Some(n) = &self.next {
            t.extend(lines(Tone::Plain, &format!("NEXT: {n}")));
        }
        t
    }

    /// JSON mode prints the error object on stdout; text mode prints on stderr.
    pub fn print(&self, json: bool) {
        if json {
            let _ = writeln!(std::io::stdout().lock(), "{}", self.to_json());
        } else {
            crate::console::err(&self.lines());
        }
    }
}

impl From<std::io::Error> for AiqError {
    fn from(e: std::io::Error) -> Self {
        AiqError::new("IO_ERROR", format!("i/o error: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_follow_ait() {
        assert_eq!(AiqError::usage("x").exit_code(), 2);
        assert_eq!(AiqError::new("REFUSED", "x").exit_code(), 4);
        assert_eq!(AiqError::new("BUSY", "x").exit_code(), 5);
        assert_eq!(AiqError::new("NOTHING_TO_DO", "x").exit_code(), 6);
        assert_eq!(AiqError::git("x").exit_code(), 1);
    }

    #[test]
    fn text_ends_with_next() {
        let e = AiqError::new("REFUSED", "no").next("aiq status");
        assert!(e.text().ends_with("NEXT: aiq status"));
        assert_eq!(e.to_json()["error"]["next"], "aiq status");
    }
}
