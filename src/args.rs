//! Minimal hand-written argument parser (no third-party crate).
//!
//! `--name value`, `--name=value`, boolean `--flag`, positionals, and `--`
//! to end option parsing.

use crate::error::{AiqError, Result};

/// Options that never take a value.
const BOOL_FLAGS: &[&str] = &[
    "json", "help", "now", "line", "digest", "check", "rollback", "lan", "cancel", "off",
];

/// Options accepted by every command.
const GLOBAL: &[&str] = &["json", "help", "repo", "config", "project"];

#[derive(Debug, Default)]
pub struct Args {
    pub command: String,
    pos: Vec<String>,
    opts: Vec<(String, Option<String>)>,
}

impl Args {
    pub fn parse(raw: &[String]) -> Result<Args> {
        let mut a = Args::default();
        let mut it = raw.iter();
        let mut rest_positional = false;
        while let Some(x) = it.next() {
            if rest_positional {
                a.pos.push(x.clone());
                continue;
            }
            if x == "--" {
                rest_positional = true;
                continue;
            }
            if let Some(name) = x.strip_prefix("--") {
                if name.is_empty() {
                    return Err(AiqError::usage("empty option name"));
                }
                if let Some((k, v)) = name.split_once('=') {
                    a.opts.push((k.to_string(), Some(v.to_string())));
                } else if BOOL_FLAGS.contains(&name) {
                    a.opts.push((name.to_string(), None));
                } else {
                    match it.next() {
                        Some(v) => a.opts.push((name.to_string(), Some(v.clone()))),
                        None => return Err(AiqError::usage(format!("--{name} needs a value"))),
                    }
                }
                continue;
            }
            if a.command.is_empty() {
                a.command = x.clone();
            } else {
                a.pos.push(x.clone());
            }
        }
        Ok(a)
    }

    /// Refuses options the command does not know (typos must not pass).
    pub fn allow(&self, extra: &[&str]) -> Result<()> {
        for (k, _) in &self.opts {
            if !GLOBAL.contains(&k.as_str()) && !extra.contains(&k.as_str()) {
                return Err(AiqError::usage(format!(
                    "unknown option --{k} for '{}'",
                    self.command
                )));
            }
        }
        Ok(())
    }

    pub fn flag(&self, name: &str) -> bool {
        self.opts.iter().any(|(k, _)| k == name)
    }

    pub fn opt(&self, name: &str) -> Option<&str> {
        self.opts
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.as_deref())
    }

    /// Whether the command line asks for JSON (`--json`, before any `--`).
    pub fn wants_json(raw: &[String]) -> bool {
        raw.iter().take_while(|a| *a != "--").any(|a| a == "--json")
    }

    #[cfg(test)]
    pub fn positionals(&self) -> &[String] {
        &self.pos
    }

    /// At least `n` positionals, or a usage error naming `what`.
    pub fn exactly_at_least(&self, n: usize, what: &str) -> Result<&[String]> {
        if self.pos.len() < n {
            return Err(AiqError::usage(format!("'{}' takes {what}", self.command)));
        }
        Ok(&self.pos)
    }

    /// At most `n` positionals, or a usage error naming `what`.
    pub fn exactly_at_most(&self, n: usize, what: &str) -> Result<&[String]> {
        if self.pos.len() > n {
            return Err(AiqError::usage(format!("'{}' takes {what}", self.command)));
        }
        Ok(&self.pos)
    }

    /// Exactly `n` positionals, or a usage error naming `what`.
    pub fn exactly(&self, n: usize, what: &str) -> Result<&[String]> {
        if self.pos.len() != n {
            return Err(AiqError::usage(format!("'{}' takes {what}", self.command)));
        }
        Ok(&self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Args {
        let raw: Vec<String> = v.iter().map(|s| s.to_string()).collect();
        Args::parse(&raw).unwrap()
    }

    #[test]
    fn parses_command_flags_and_values() {
        let a = p(&["land", "abc", "--json", "--repo", "x", "--config=y"]);
        assert_eq!(a.command, "land");
        assert_eq!(a.positionals(), ["abc".to_string()]);
        assert!(a.flag("json"));
        assert_eq!(a.opt("repo"), Some("x"));
        assert_eq!(a.opt("config"), Some("y"));
    }

    #[test]
    fn refuses_unknown_options() {
        let a = p(&["status", "--bogus", "1"]);
        assert_eq!(a.allow(&[]).unwrap_err().code, "USAGE");
    }

    #[test]
    fn double_dash_ends_options() {
        let a = p(&["land", "--", "--weird-ref"]);
        assert_eq!(a.positionals(), ["--weird-ref".to_string()]);
    }

    #[test]
    fn missing_value_is_usage_error() {
        let raw = vec!["status".to_string(), "--repo".to_string()];
        assert_eq!(Args::parse(&raw).unwrap_err().code, "USAGE");
    }
}
