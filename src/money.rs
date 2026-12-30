//! What aiq knows about money: how much, whether that is all of it, and
//! who said so (the owner's prices or the engine). Every sum on every page
//! is made here, so one missing part always shows as "at least".

use crate::measures::Job;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The owner's prices (`aiq price`).
    Prices,
    /// The figure the engine reported for the run.
    Engine,
}

impl Source {
    pub fn word(self) -> &'static str {
        match self {
            Source::Prices => "prices",
            Source::Engine => "engine",
        }
    }
}

/// What one job cost.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Cost {
    /// What is known of it; `None`: nothing.
    pub known: Option<f64>,
    /// Whether `known` is the whole cost.
    pub complete: bool,
    pub source: Option<Source>,
}

impl Cost {
    pub fn of(known: f64, complete: bool, source: Source) -> Cost {
        Cost {
            known: Some(known),
            complete,
            source: Some(source),
        }
    }
}

/// The money of several jobs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sum {
    known: f64,
    any: bool,
    /// Jobs that used tokens and whose cost is not, or not all, known.
    pub unpriced: i64,
    prices: i64,
    engine: i64,
}

impl Sum {
    pub fn add(&mut self, c: &Cost, j: &Job) {
        if let Some(m) = c.known {
            self.known += m;
            self.any = true;
        }
        match c.source {
            Some(Source::Prices) => self.prices += 1,
            Some(Source::Engine) => self.engine += 1,
            None => {}
        }
        self.unpriced += i64::from(!c.complete && j.tokens > 0);
    }

    /// What is known; `None` when nothing is, never zero.
    pub fn amount(&self) -> Option<f64> {
        self.any.then_some(self.known)
    }

    pub fn complete(&self) -> bool {
        self.unpriced == 0
    }

    /// Jobs by who said what they cost.
    pub fn sources(&self) -> Value {
        json!({"prices": self.prices, "engine": self.engine})
    }

    /// Who said it, for a card's note.
    pub fn source_words(&self) -> String {
        let mut parts = Vec::new();
        for (n, what) in [
            (self.prices, "by your prices"),
            (self.engine, "as the engine reported"),
            (self.unpriced, "with a cost not fully known"),
        ] {
            if n > 0 {
                parts.push(format!("{n} jobs {what}"));
            }
        }
        if parts.is_empty() {
            "no job with a cost".to_string()
        } else {
            parts.join(", ")
        }
    }
}

/// An amount as a page or a line of text shows it.
pub fn words(known: Option<f64>, complete: bool) -> String {
    match (known, complete) {
        (Some(m), true) => format!("{m:.2}"),
        (Some(m), false) => format!("at least {m:.2}"),
        (None, true) => "-".to_string(),
        (None, false) => "unknown".to_string(),
    }
}

/// [`words`] of an object with `money` and `money_complete`.
pub fn shown(v: &Value) -> String {
    words(v["money"].as_f64(), v["money_complete"] != false)
}

/// The same for the money per publish.
pub fn per_publish(n: &Value) -> String {
    words(
        n["money_per_publish"].as_f64(),
        n["money_complete"] != false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_part_is_never_nothing() {
        assert_eq!(words(Some(1.5), true), "1.50");
        assert_eq!(words(Some(1.5), false), "at least 1.50");
        assert_eq!(words(None, false), "unknown");
        assert_eq!(words(None, true), "-");
    }
}
