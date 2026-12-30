//! How a Waits on me item reads: a one-line headline in plain words, then
//! the details in labelled parts (what happened, likely cause, next step)
//! and, for a review that sent work back, its findings one by one. The
//! full original text stays in the item's `ask`.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Characters the review's refusal keeps in the issue's reason.
const REASON_CAP: usize = 1500;

/// One labelled part of an item's details.
pub fn fact(label: &str, text: &str) -> Value {
    json!({"label": label, "text": text.trim()})
}

/// Adds the keys of `extra` to the item `v`.
pub fn with(mut v: Value, extra: Value) -> Value {
    if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    v
}

/// A message's body and its `NEXT:` step, if it names one.
pub fn split_next(text: &str) -> (String, Option<String>) {
    match text.split_once("NEXT:") {
        Some((a, b)) => (
            a.trim().trim_end_matches(['.', ';', ':']).to_string() + ".",
            Some(sentence(b)),
        ),
        None => (text.trim().to_string(), None),
    }
}

/// `text` as a sentence: trimmed, first letter upper case, a full stop.
fn sentence(text: &str) -> String {
    let t = text.trim();
    let mut c = t.chars();
    let mut s = match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => return String::new(),
    };
    if !s.ends_with(['.', '!', '?', ')']) {
        s.push('.');
    }
    s
}

/// Cuts `text` at its last whole word when it was cut short at `cap`.
fn whole_words(text: &str, cut: bool) -> String {
    if !cut {
        return text.trim().to_string();
    }
    let t = text.trim_end();
    let keep = t.rfind(char::is_whitespace).map_or(t, |i| &t[..i]);
    format!("{}…", keep.trim_end())
}

/// One review finding, `kind | file:line | text`, as its parts; `open` is
/// a link that opens the file at that line in VS Code, from `dir`.
pub fn finding(f: &str, dir: Option<&Path>) -> Value {
    let parts: Vec<&str> = f.splitn(3, '|').map(str::trim).collect();
    let (kind, at, text) = match parts.as_slice() {
        [k, a, t] => (*k, *a, *t),
        [k, t] => (*k, "", *t),
        _ => ("", "", f.trim()),
    };
    let (file, line) = match at.rsplit_once(':') {
        Some((f, l)) if !f.is_empty() && l.parse::<u64>().is_ok() => (f, l.parse::<u64>().ok()),
        _ => (at, None),
    };
    let open = dir.filter(|_| !file.is_empty()).map(|d| {
        let path = d.join(file).to_string_lossy().replace('\\', "/");
        let path = path.trim_start_matches('/');
        match line {
            Some(l) => format!("vscode://file/{path}:{l}"),
            None => format!("vscode://file/{path}"),
        }
    });
    json!({"kind": kind, "file": file, "line": line, "text": text, "open": open})
}

/// The reviewer's summary and findings of the newest review that sent
/// `id` back, from aiq's own event log (never cut short).
fn review_event(repo: &Repo, id: &str) -> Result<Option<(String, Vec<String>)>> {
    let c = db::open()?;
    let data: Option<String> = c
        .query_row(
            "SELECT data FROM events WHERE project = ?1 AND kind = 'verify' AND to_state = 'failed'
             AND json_extract(data, '$.parent') = ?2 ORDER BY seq DESC LIMIT 1",
            params![repo.project, id],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    let Some(d) = data.and_then(|d| serde_json::from_str::<Value>(&d).ok()) else {
        return Ok(None);
    };
    let findings: Vec<String> = d["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    Ok(Some((
        d["summary"].as_str().unwrap_or("").to_string(),
        findings,
    )))
}

/// The summary and findings in a review refusal's text,
/// `<summary>; findings:\n- <finding>\n- ...`, the last one cut at a whole
/// word when the reason was cut short.
pub fn parse_review(msg: &str) -> (String, Vec<String>) {
    let cut = msg.chars().count() >= REASON_CAP;
    let Some((summary, rest)) = msg.split_once("; findings:") else {
        return (whole_words(msg, cut), Vec::new());
    };
    let mut findings: Vec<String> = rest
        .split("\n- ")
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(str::to_string)
        .collect();
    if let Some(last) = findings.last_mut() {
        *last = whole_words(last, cut);
    }
    (summary.trim().to_string(), findings)
}

/// Where the task's files are: its worktree if it still has one, else the
/// owner's checkout.
fn task_dir(repo: &Repo, cfg: &Config, id: &str) -> PathBuf {
    let branch = format!("refs/heads/{}", crate::reconcile::task_branch(cfg, id));
    crate::git::worktrees(&repo.root)
        .ok()
        .and_then(|w| w.into_iter().find(|w| w.branch.as_deref() == Some(&branch)))
        .map_or_else(|| repo.root.clone(), |w| w.path)
}

/// Plural `n thing(s)`.
fn count(n: usize, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// The headline, details and findings of an issue blocked on the owner,
/// from the reason it was blocked with (`ask`, `wake: owner` removed).
pub fn blocked(repo: &Repo, cfg: &Config, id: &str, ask: &str) -> Result<Value> {
    let repeat = "It was sent back more than once, so aiq stopped rebuilding it by itself.";
    if let Some(msg) = ask.strip_prefix("finish refused [review]:") {
        let (summary, findings) = match review_event(repo, id)? {
            Some((s, f)) if !f.is_empty() => {
                let s = if s.is_empty() { parse_review(msg).0 } else { s };
                (s, f)
            }
            _ => parse_review(msg),
        };
        let dir = task_dir(repo, cfg, id);
        let headline = if findings.is_empty() {
            format!("Review sent {id} back")
        } else {
            format!(
                "Review sent {id} back: {}",
                count(findings.len(), "finding")
            )
        };
        return Ok(json!({"headline": headline,
            "facts": [fact("Reviewer's summary", &sentence(&summary)), fact("Why it reached you", repeat)],
            "findings": findings.iter().map(|f| finding(f, Some(&dir))).collect::<Vec<_>>()}));
    }
    let shaped = |headline: String, msg: &str, last: &str| {
        let (body, next) = split_next(msg);
        let mut facts = vec![
            fact("What happened", &sentence(&body)),
            fact("Why it reached you", last),
        ];
        if let Some(n) = next {
            facts.push(fact("Next step", &n));
        }
        json!({"headline": headline, "facts": facts})
    };
    for (prefix, head) in [
        (
            "finish refused [gate-red]:",
            format!("The gate failed {id} again"),
        ),
        (
            "finish refused [conflict]:",
            format!("{id} keeps conflicting with main"),
        ),
        (
            "finish held twice:",
            format!("{id} was held twice before it could land"),
        ),
        (
            "build stopped twice:",
            format!("The build of {id} stopped twice"),
        ),
        (
            "build stopped 4 times:",
            format!("The build of {id} stopped 4 times, for different reasons"),
        ),
        (
            "review stopped twice:",
            format!("The review of {id} stopped twice"),
        ),
        (
            "review ended the same way twice:",
            format!("The review of {id} ended the same way twice"),
        ),
    ] {
        if let Some(msg) = ask.strip_prefix(prefix) {
            return Ok(shaped(head, msg, repeat));
        }
    }
    if let Some((cause, msg)) = ask
        .strip_prefix("finish refused [")
        .and_then(|r| r.split_once("]:"))
    {
        return Ok(shaped(format!("{id} was refused ({cause})"), msg, repeat));
    }
    if ask.starts_with("stopped by the owner") {
        return Ok(shaped(
            format!("You stopped the build of {id}"),
            ask,
            "You stopped it; it waits until you say what happens next.",
        ));
    }
    let one_line = !ask.contains('\n') && ask.chars().count() <= 110;
    if one_line {
        return Ok(json!({"headline": ask, "facts": []}));
    }
    let (body, next) = split_next(ask);
    let mut facts = vec![fact("What is asked", &body)];
    if let Some(n) = next {
        facts.push(fact("Next step", &n));
    }
    Ok(json!({"headline": format!("{id} needs your decision"), "facts": facts}))
}

/// The headline and details of a standing alarm (`canary` or `boot`):
/// what happened, the likely cause and the next step.
pub fn alarm(repo: &Repo, kind: &str, msg: &str) -> Result<Value> {
    if let Some(p) = crate::canary::parts(repo, kind)? {
        let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
        let mut facts = vec![
            fact("What happened", &s("happened")),
            fact("Likely cause", &s("cause")),
            fact("Next step", &s("next")),
        ];
        if !s("log").is_empty() {
            facts.push(fact("Gate log", &s("log")));
        }
        return Ok(json!({"headline": s("headline"), "facts": facts}));
    }
    let (body, next) = split_next(msg);
    let mut facts = vec![fact("What happened", &sentence(&body))];
    if let Some(n) = next {
        facts.push(fact("Next step", &n));
    }
    let headline = match kind {
        "canary" => "The gate canary raised an alarm",
        "config" => "aiq run cannot read its config",
        "account" => "The engine refuses your account, so no job starts",
        "gate" => "The gate keeps failing on the machine, not the change",
        _ => "A job started over its start-up budget",
    };
    Ok(json!({"headline": headline, "facts": facts}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn findings_split_into_kind_file_line_and_text() {
        let f = finding(
            "criteria | src/A/B.cs:414 | AggroBeat runs after every command",
            Some(Path::new("E:\\work\\demo")),
        );
        assert_eq!(f["kind"], "criteria");
        assert_eq!(f["file"], "src/A/B.cs");
        assert_eq!(f["line"], 414);
        assert_eq!(f["text"], "AggroBeat runs after every command");
        assert_eq!(f["open"], "vscode://file/E:/work/demo/src/A/B.cs:414");
        let f = finding("scope | | also renames the API", Some(Path::new("/r")));
        assert_eq!(f["file"], "");
        assert!(f["open"].is_null());
        assert_eq!(f["text"], "also renames the API");
        assert_eq!(finding("plain words", None)["text"], "plain words");
    }

    #[test]
    fn a_review_refusal_parses_and_never_ends_mid_word() {
        let (s, f) = parse_review(
            " Half done; findings:\n- tests | a.rs:3 | none\n- wired | b.rs:9 | missing",
        );
        assert_eq!(s, "Half done");
        assert_eq!(f, ["tests | a.rs:3 | none", "wired | b.rs:9 | missing"]);
        let long = format!("S; findings:\n- tests | a.rs:1 | {}", "word ".repeat(400));
        let cut: String = format!("{long}abcd").chars().take(REASON_CAP).collect();
        let (_, f) = parse_review(&cut);
        assert!(f[0].ends_with("word…"), "{}", f[0]);
    }

    #[test]
    fn next_steps_split_off() {
        let (b, n) = split_next("it grew: the tools. NEXT: run aiq boot-cost");
        assert_eq!(b, "it grew: the tools.");
        assert_eq!(n.as_deref(), Some("Run aiq boot-cost."));
        assert_eq!(split_next("no step").1, None);
    }
}
