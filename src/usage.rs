//! Tokens of a stream-json log, each request counted once. The engine
//! writes a message once per content block, each time with the usage so
//! far: per message id the largest value of each counter is what counts.

use serde_json::Value;
use std::collections::HashMap;

/// Fresh input, cache writes, cache reads, output.
pub type Counts = [i64; 4];

pub const KEYS: [&str; 4] = [
    "input_tokens",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
    "output_tokens",
];

pub fn read_in(n: &Counts) -> i64 {
    n[0] + n[1] + n[2]
}

/// The requests seen so far.
#[derive(Default)]
pub struct Requests {
    by_id: HashMap<String, Counts>,
}

impl Requests {
    /// What this assistant line adds to the total: `None` when it is no
    /// request, zeros when it repeats what was counted.
    pub fn add(&mut self, line: &Value) -> Option<Counts> {
        if line["type"] != "assistant" || line["message"]["model"] == "<synthetic>" {
            return None;
        }
        let u = if line["message"]["usage"].is_object() {
            &line["message"]["usage"]
        } else {
            &line["usage"]
        };
        if !u.is_object() {
            return None;
        }
        let now = KEYS.map(|k| u[k].as_i64().unwrap_or(0).max(0));
        let id = line["message"]["id"].as_str().unwrap_or("");
        if id.is_empty() {
            return Some(now);
        }
        let had = self.by_id.entry(id.to_string()).or_default();
        let mut more = [0; 4];
        for ((h, n), m) in had.iter_mut().zip(now).zip(more.iter_mut()) {
            *m = (n - *h).max(0);
            *h = (*h).max(n);
        }
        Some(more)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_repeated_message_counts_its_largest_value() {
        let mut r = Requests::default();
        let line = |id: &str, out: i64| {
            json!({"type": "assistant", "message": {"id": id,
                "usage": {"input_tokens": 3, "output_tokens": out}}})
        };
        let mut sum = [0; 4];
        for (id, out) in [
            ("a", 10),
            ("a", 10),
            ("b", 1),
            ("a", 15),
            ("a", 12),
            ("a", 20),
        ] {
            let n = r.add(&line(id, out)).unwrap();
            for (s, n) in sum.iter_mut().zip(n) {
                *s += n;
            }
        }
        assert_eq!(sum, [6, 0, 0, 21]);
        // No id: nothing to match it with, so each is a request.
        assert_eq!(r.add(&line("", 5)), Some([3, 0, 0, 5]));
        assert_eq!(r.add(&line("", 5)), Some([3, 0, 0, 5]));
        assert_eq!(r.add(&json!({"type": "user"})), None);
    }
}
