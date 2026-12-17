//! How a tick's pass reads as text, and whether it has anything to say.

use crate::output::line;
use serde_json::Value;

pub fn text(p: &Value) -> String {
    let mut t = String::new();
    for r in p["results"].as_array().into_iter().flatten() {
        t.push_str(&format!(
            "{} {} {}",
            r["state"].as_str().unwrap_or(""),
            r["sha"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(10)
                .collect::<String>(),
            line(r["subject"].as_str().unwrap_or(""), 60)
        ));
        if let Some(reason) = r["reason"].as_str() {
            t.push_str(&format!(": {reason}"));
        }
        t.push('\n');
        for p in r["paths"].as_array().into_iter().flatten() {
            t.push_str(&format!(
                "  path: {}\n",
                line(p.as_str().unwrap_or(""), 200)
            ));
        }
    }
    for r in p["issues"].as_array().into_iter().flatten() {
        t.push_str(&format!(
            "{} {}",
            r["state"].as_str().unwrap_or(""),
            line(r["issue"].as_str().unwrap_or(""), 40)
        ));
        if let Some(reason) = r["reason"].as_str() {
            t.push_str(&format!(": {}", line(reason, 400)));
        }
        if let Some(m) = r["merge"].as_str() {
            t.push_str(&format!(
                " (merge {})",
                m.chars().take(10).collect::<String>()
            ));
        }
        t.push('\n');
        for c in r["cleanup"].as_array().into_iter().flatten() {
            t.push_str(&format!("  {}\n", line(c.as_str().unwrap_or(""), 300)));
        }
    }
    for w in p["workers"].as_array().into_iter().flatten() {
        t.push_str(&format!(
            "worker {} {}",
            w["state"].as_str().unwrap_or(""),
            line(w["issue"].as_str().unwrap_or(""), 40)
        ));
        if let Some(r) = w["reason"].as_str() {
            t.push_str(&format!(": {}", line(r, 300)));
        }
        t.push('\n');
    }
    if let Some(c) = p["canary"].as_object() {
        match c.get("reason").and_then(Value::as_str) {
            Some(r) => t.push_str(&format!("CANARY ALARM: {}\n", line(r, 300))),
            None => t.push_str("canary: the gate failed the known-bad commit, as it should\n"),
        }
    }
    t
}

pub fn empty(p: &Value) -> bool {
    let n = |k: &str| p[k].as_array().map(Vec::len).unwrap_or(0);
    let working = p["workers"].as_array().into_iter().flatten().any(|w| {
        !matches!(
            w["state"].as_str(),
            Some("idle" | "skipped" | "dropped" | "note")
        )
    });
    n("results") == 0 && n("issues") == 0 && p["canary"].is_null() && !working
}
