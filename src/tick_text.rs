//! How a tick's pass reads as text, and whether it has anything to say.

use crate::console::{self, Line, Tone};
use crate::output::line;
use serde_json::{Value, json};
use std::io::Write;

/// The tone of a row, by its state alone, never by words in its text.
/// Only what the owner must act on is `Waits`: a row that waits for a
/// slot, a reset or another issue is plain.
fn tone(r: &Value) -> Tone {
    // Its green merge waits behind the owner's own uncommitted files.
    if r["held"]["state"] == "held" && r["held"]["paths"].is_array() {
        return Tone::Waits;
    }
    match r["state"].as_str().unwrap_or("") {
        "published" => Tone::Good,
        "blocked" | "parked" | "owner" | "proposed" | "waits on you" => Tone::Waits,
        // Held by the owner's own uncommitted files, not by a full lane.
        "held" if r["paths"].is_array() => Tone::Waits,
        "error" | "refused" | "conflict" | "failed" | "lost" | "unfit" | "not_filed"
        | "wake_error" => Tone::Bad,
        _ => Tone::Plain,
    }
}

/// What a pass did, one line per row (and per path or cleanup of a row).
pub fn lines(p: &Value) -> Vec<Line> {
    let mut t = Vec::new();
    let s = |v: &Value, max: usize| line(v.as_str().unwrap_or(""), max);
    let rows = |k: &str| p[k].as_array().into_iter().flatten();
    for r in rows("results") {
        // A publish aiq gave up on; a dropped worker row is only a note.
        let tone = if r["state"] == "dropped" {
            Tone::Bad
        } else {
            tone(r)
        };
        let sha: String = r["sha"].as_str().unwrap_or("").chars().take(10).collect();
        let mut l = format!("{} {sha} {}", s(&r["state"], 40), s(&r["subject"], 60));
        if let Some(reason) = r["reason"].as_str() {
            l.push_str(&format!(": {reason}"));
        }
        t.extend(console::lines(tone, &l));
        for path in r["paths"].as_array().into_iter().flatten() {
            t.push((tone, format!("  path: {}", s(path, 200))));
        }
    }
    for r in rows("issues") {
        let mut l = format!("{} {}", s(&r["state"], 40), s(&r["issue"], 40));
        if r["reason"].is_string() {
            l.push_str(&format!(": {}", s(&r["reason"], 400)));
        }
        if let Some(m) = r["merge"].as_str() {
            let short: String = m.chars().take(10).collect();
            l.push_str(&format!(" (merge {short})"));
        }
        t.push((tone(r), l));
        for c in r["cleanup"].as_array().into_iter().flatten() {
            t.push((Tone::Plain, format!("  {}", s(c, 300))));
        }
    }
    for w in rows("workers") {
        let mut l = format!("worker {} {}", s(&w["state"], 40), s(&w["issue"], 40));
        if w["reason"].is_string() {
            l.push_str(&format!(": {}", s(&w["reason"], 300)));
        }
        t.push((tone(w), l));
    }
    if p["canary"].is_object() {
        t.push(match p["canary"]["reason"].as_str() {
            Some(r) => (Tone::Bad, format!("CANARY ALARM: {}", line(r, 300))),
            None => (
                Tone::Plain,
                "canary: the gate failed the known-bad commit, as it should".into(),
            ),
        });
    }
    t
}

/// Prints one half of `aiq run`'s tick `n`, unless it had nothing to say.
pub fn print(project: &str, n: u64, row: &Value, json_mode: bool) {
    if json_mode {
        let j = json!({"tick": n, "project": project, "pass": row});
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{j}");
        let _ = out.flush();
    } else if let Some(e) = row.get("error") {
        let why = e["message"].as_str().unwrap_or("");
        let l = format!("tick {n} {project}: error: {why}");
        console::out(&console::lines(Tone::Bad, &l));
    } else if !empty(row) {
        let mut t = vec![(Tone::Plain, format!("tick {n} {project}:"))];
        t.extend(lines(row));
        console::out(&t);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rows_state_picks_its_tone() {
        let of = |v: Value| tone(&v);
        assert_eq!(of(json!({"state": "published"})), Tone::Good);
        assert_eq!(of(json!({"state": "parked"})), Tone::Waits);
        assert_eq!(of(json!({"state": "refused"})), Tone::Bad);
        assert_eq!(of(json!({"state": "waits on you"})), Tone::Waits);
        assert_eq!(of(json!({"state": "not_filed"})), Tone::Bad);
        assert_eq!(of(json!({"state": "wake_error"})), Tone::Bad);
        let held = json!({"state": "queued", "held": {"state": "held", "paths": ["a.txt"]}});
        assert_eq!(of(held), Tone::Waits);
        // Held by a dirty path waits for the owner; by a full lane it does not.
        assert_eq!(
            of(json!({"state": "held", "paths": ["a.txt"]})),
            Tone::Waits
        );
        assert_eq!(of(json!({"state": "held", "job": 4})), Tone::Plain);
        // Words in the text never pick the colour.
        assert_eq!(
            of(json!({"state": "waiting", "reason": "error: refused"})),
            Tone::Plain
        );
    }

    #[test]
    fn only_a_dropped_publish_is_a_failure() {
        let p = json!({"results": [{"state": "dropped", "sha": "abc"}],
            "workers": [{"state": "dropped", "issue": "APP-1-01"}]});
        let tones: Vec<Tone> = lines(&p).iter().map(|l| l.0).collect();
        assert_eq!(tones, [Tone::Bad, Tone::Plain]);
    }
}
