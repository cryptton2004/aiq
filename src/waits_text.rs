//! Lays out a Waits-on-me item's long text for reading: a one-line
//! headline, a short summary, what happened / the likely cause / the next
//! step for alarms, the findings a review left as a list, and the whole
//! text kept for "Full text". Nothing is cut mid-word.

use serde_json::{Value, json};

/// The longest headline, in characters, before it is cut at a word.
const HEADLINE: usize = 140;

/// Adds `headline`, `summary`, `happened`, `cause`, `next`, `findings` and
/// `detail` to one item from its `ask`.
pub fn shape(item: &mut Value) {
    let ask = item["ask"].as_str().unwrap_or("").trim().to_string();
    let (body, findings) = split_findings(&ask);
    let mut happened = String::new();
    let mut cause = String::new();
    let mut next = String::new();
    let mut summary = String::new();
    let headline;
    if let Some((kind, rest)) = refusal(&body) {
        headline = refused_headline(&kind);
        summary = rest;
    } else {
        let (before, after) = match body.split_once("NEXT:") {
            Some((b, a)) => (b.trim().to_string(), a.trim().to_string()),
            None => (body.clone(), String::new()),
        };
        next = after;
        let alarm = !next.is_empty()
            || matches!(
                item["kind"].as_str().unwrap_or(""),
                "Blocked on you" | "Gate canary" | "Start-up cost" | "Config unreadable"
            );
        match split_top(&before).filter(|_| alarm) {
            Some((w, c)) => {
                happened = w;
                cause = c;
            }
            None if alarm && !next.is_empty() => happened = before.clone(),
            None => {}
        }
        let lead = if happened.is_empty() {
            &before
        } else {
            &happened
        };
        headline = match item["kind"].as_str().unwrap_or("") {
            "Start-up cost" => "A fresh build session started over boot_budget".to_string(),
            "Gate canary" => "The gate passed a commit it must fail".to_string(),
            "Config unreadable" => "aiq run cannot read its config".to_string(),
            _ => sentence(lead),
        };
        if happened.is_empty() && headline != before {
            summary = before.clone();
        }
    }
    let headline = capital(&cut(&headline, HEADLINE));
    item["headline"] = json!(headline);
    item["summary"] = json!(trim_end_punct(&summary));
    item["happened"] = json!(capital(&happened));
    item["cause"] = json!(capital(&cause));
    item["next"] = json!(capital(&next));
    item["findings"] = json!(findings);
    item["detail"] = json!(ask);
}

/// `finish refused [cause]: rest` as (cause, rest).
fn refusal(s: &str) -> Option<(String, String)> {
    let cause = crate::proof::refusal_cause(s)?;
    let rest = s.split_once(": ").map_or("", |(_, r)| r).trim();
    Some((cause, rest.to_string()))
}

fn refused_headline(cause: &str) -> String {
    match cause {
        "review" => "The review asked for changes, again".to_string(),
        "gate-red" => "The gate was red, again".to_string(),
        "conflict" => "It conflicts with main, again".to_string(),
        "evidence" => "Its evidence does not hold, again".to_string(),
        c => format!("Refused again ({c})"),
    }
}

/// The text before `findings:` and the findings after it, one per
/// `- kind | file:line | text` line.
fn split_findings(s: &str) -> (String, Vec<Value>) {
    let Some(at) = s.find("findings:") else {
        return (s.to_string(), Vec::new());
    };
    let body = s[..at].trim().trim_end_matches(';').trim().to_string();
    let mut out = Vec::new();
    for raw in s[at + "findings:".len()..].split("\n- ") {
        let f = raw.trim().trim_start_matches("- ").trim();
        if f.is_empty() {
            continue;
        }
        let parts: Vec<&str> = f.splitn(3, " | ").collect();
        let (kind, place, text) = match parts.as_slice() {
            [k, p, t] => (k.trim(), p.trim(), t.trim()),
            [k, t] => (k.trim(), "", t.trim()),
            _ => ("", "", f),
        };
        let (file, line) = match place.rsplit_once(':') {
            Some((f, l)) if !f.is_empty() && l.chars().all(|c| c.is_ascii_digit()) => {
                (f, l.parse::<u64>().ok())
            }
            _ => (place, None),
        };
        out.push(json!({"kind": kind, "file": file, "line": line, "text": text}));
    }
    (body, out)
}

/// Splits at the first `: ` outside brackets: (what, cause).
fn split_top(s: &str) -> Option<(String, String)> {
    let mut depth = 0i32;
    for (i, c) in s.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ':' if depth == 0 && s[i + 1..].starts_with(' ') => {
                let (a, b) = (s[..i].trim(), s[i + 1..].trim());
                if !a.is_empty() && !b.is_empty() {
                    return Some((a.to_string(), trim_end_punct(b)));
                }
            }
            _ => {}
        }
    }
    None
}

/// The first sentence (up to `. ` or `? `), or all of it.
fn sentence(s: &str) -> String {
    let t = s.trim();
    for (i, _) in t.match_indices(['.', '?']) {
        if t[i + 1..].starts_with(' ') {
            return t[..=i].to_string();
        }
    }
    t.to_string()
}

/// At most `max` characters, cut after a whole word with `…`.
pub fn cut(s: &str, max: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        return one;
    }
    let head: String = one.chars().take(max).collect();
    let word = head.rfind(' ').map_or(head.as_str(), |i| &head[..i]);
    format!("{}…", word.trim_end_matches([',', ';', ':']))
}

/// At most `max` characters with its line breaks kept, cut after a whole
/// word with `…` (a review's findings in an issue's reason).
pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    let word = head
        .rfind(char::is_whitespace)
        .map_or(head.as_str(), |i| &head[..i]);
    format!("{}…", word.trim_end())
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

fn trim_end_punct(s: &str) -> String {
    s.trim().trim_end_matches([';', ',']).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shaped(kind: &str, ask: &str) -> Value {
        let mut v = json!({"kind": kind, "ask": ask});
        shape(&mut v);
        v
    }

    #[test]
    fn a_review_refusal_lists_its_findings() {
        let v = shaped(
            "Blocked on you",
            "finish refused [review]: Two gaps.; findings:\n- criteria | src/a.cs:414 | Beat runs: on every command\n- tests | | No test covers it",
        );
        assert_eq!(v["headline"], "The review asked for changes, again");
        assert_eq!(v["summary"], "Two gaps.");
        assert_eq!(v["findings"][0]["kind"], "criteria");
        assert_eq!(v["findings"][0]["file"], "src/a.cs");
        assert_eq!(v["findings"][0]["line"], 414);
        assert_eq!(v["findings"][0]["text"], "Beat runs: on every command");
        assert_eq!(v["findings"][1]["file"], "");
        assert!(v["findings"][1]["line"].is_null());
    }

    #[test]
    fn an_alarm_splits_into_what_cause_and_next() {
        let v = shaped(
            "Start-up cost",
            "job 45 (FW-1) started with 38062 tokens, over boot_budget 35000 (brief: 2486): \
             something the engine loads grew. NEXT: run aiq boot-cost",
        );
        assert_eq!(
            v["happened"],
            "Job 45 (FW-1) started with 38062 tokens, over boot_budget 35000 (brief: 2486)"
        );
        assert_eq!(v["cause"], "Something the engine loads grew.");
        assert_eq!(v["next"], "Run aiq boot-cost");
        assert_eq!(
            v["headline"],
            "A fresh build session started over boot_budget"
        );
    }

    #[test]
    fn a_question_stays_whole_and_long_text_is_cut_at_a_word() {
        let v = shaped("Open question", "which colour: red or blue?");
        assert_eq!(v["headline"], "Which colour: red or blue?");
        assert_eq!(v["happened"], "");
        assert_eq!(cut("alpha beta gamma", 12), "alpha beta…");
        assert_eq!(clip("a b\n- c dee", 9), "a b\n- c…");
    }
}
