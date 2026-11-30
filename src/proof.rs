//! The rules an integration reads from ait, kept as pure functions so they
//! can be tested without ait: who submitted what, whether the criteria
//! prove the issue, the evidence keys, the merge's proof text, and the
//! rework counting (the same text formats today's scripts write, so their
//! notes still count).

use serde_json::Value;

/// The commit the submitting session recorded (`submitted <sha>`, written
/// by the claim generation that submitted) and that session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submitted {
    pub sha: String,
    pub session: String,
}

/// From `ait show <ID> --notes N`: the last `submitted <sha>` note written
/// under the issue's current claim generation.
pub fn submitted(show: &Value) -> Option<Submitted> {
    let generation = show["claim"]["generation"].as_i64()?;
    show["notes"]
        .as_array()?
        .iter()
        .filter(|n| n["kind"] == "note" && n["generation"].as_i64() == Some(generation))
        .filter_map(|n| {
            let sha = n["body"].as_str()?.strip_prefix("submitted ")?;
            let hex = (40..=64).contains(&sha.len())
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            hex.then(|| Submitted {
                sha: sha.to_string(),
                session: n["session"].as_str().unwrap_or("").to_string(),
            })
        })
        .next_back()
}

fn tokens(evidence: &str) -> impl Iterator<Item = &str> {
    evidence
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|t| !t.is_empty())
}

/// The values of `<kind>:<value>` keys in one evidence text, in order.
pub fn keys<'a>(evidence: &'a str, kind: &str) -> Vec<&'a str> {
    let p = format!("{kind}:");
    tokens(evidence)
        .filter_map(|t| t.strip_prefix(p.as_str()))
        .filter(|v| !v.is_empty())
        .collect()
}

/// Every `test:` key of the criteria, each once, in order.
pub fn cited_tests(criteria: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in criteria {
        for k in keys(c["evidence"].as_str().unwrap_or(""), "test") {
            if !out.iter().any(|x| x == k) {
                out.push(k.to_string());
            }
        }
    }
    out
}

/// Why the criteria do not prove the issue yet, or `None`.
pub fn criteria_refusal(criteria: &[Value]) -> Option<String> {
    if criteria.is_empty() {
        return Some("it has no acceptance criteria".to_string());
    }
    let nums = |f: &dyn Fn(&Value) -> bool| -> Vec<String> {
        criteria
            .iter()
            .filter(|c| f(c))
            .map(|c| c["n"].to_string())
            .collect()
    };
    let open = nums(&|c| c["done"] != true);
    if !open.is_empty() {
        return Some(format!(
            "acceptance criteria not checked: {}",
            open.join(", ")
        ));
    }
    let bare = nums(&|c| c["evidence"].as_str().unwrap_or("").trim().is_empty());
    if !bare.is_empty() {
        return Some(format!(
            "acceptance criteria checked without evidence: {}",
            bare.join(", ")
        ));
    }
    if cited_tests(criteria).is_empty() {
        return Some("no acceptance criterion names a test (evidence test:<name>)".to_string());
    }
    None
}

/// The merge body and the `ait done` summary: each criterion with its
/// evidence, then each done review with who closed it and its summary.
pub fn proof(criteria: &[Value], reviews: &[(Value, String)]) -> String {
    let mut p = vec!["Acceptance criteria:".to_string()];
    for c in criteria {
        p.push(format!(
            "{}. {}: {}",
            c["n"],
            c["text"].as_str().unwrap_or(""),
            c["evidence"].as_str().unwrap_or("")
        ));
    }
    if !reviews.is_empty() {
        p.push(String::new());
        p.push("Reviews:".to_string());
        for (r, by) in reviews {
            p.push(format!(
                "- {} by {} ({}): {}",
                r["id"].as_str().unwrap_or(""),
                by,
                r["ran"].as_str().unwrap_or(""),
                r["summary"].as_str().unwrap_or("")
            ));
        }
    }
    p.join("\n")
}

/// The issue id a merge message names in its last paragraph
/// (`Issue-ID: <ID>`), if any.
pub fn issue_id(message: &str) -> Option<String> {
    let text = message.replace('\r', "");
    let paras: Vec<&str> = text
        .trim()
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if paras.len() < 2 {
        return None;
    }
    paras
        .last()?
        .lines()
        .find_map(|l| l.strip_prefix("Issue-ID: "))
        .map(|s| s.trim().to_string())
}

/// The cause of a note that starts `finish refused`: `conflict`,
/// `gate-red`, `evidence` (an older note, not counted) or `other`.
pub fn refusal_cause(body: &str) -> Option<String> {
    if let Some(rest) = body.strip_prefix("finish refused [")
        && let Some((cause, tail)) = rest.split_once(']')
        && tail.starts_with(": ")
        && !cause.is_empty()
        && cause.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
    {
        return Some(cause.to_string());
    }
    let rest = body.strip_prefix("finish refused: ")?;
    Some(
        if rest.starts_with("gate red") {
            "gate-red"
        } else if rest
            .split_once(' ')
            .is_some_and(|(w, after)| !w.is_empty() && after.starts_with("conflicts with main"))
        {
            "conflict"
        } else if rest.starts_with("the evidence does not hold") {
            "evidence"
        } else {
            "other"
        }
        .to_string(),
    )
}

/// Where a refused issue goes: `blocked` on the `same`-th refusal for the
/// same cause or the `total`-th in all (evidence notes not counted), else
/// `ready`. `notes` are the issue's notes before this refusal.
pub fn rework_state(
    notes: &[Value],
    cause: &str,
    same: usize,
    total: usize,
) -> (&'static str, bool) {
    let before: Vec<String> = notes
        .iter()
        .filter(|n| n["kind"] == "note")
        .filter_map(|n| refusal_cause(n["body"].as_str().unwrap_or("")))
        .filter(|c| c != "evidence")
        .collect();
    let same_before = before.iter().filter(|c| *c == cause).count();
    let is_same = same_before + 1 >= same.max(1);
    let blocked = is_same || before.len() + 1 >= total.max(1);
    (if blocked { "blocked" } else { "ready" }, is_same)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn submitted_needs_the_current_generation() {
        let sha = "a".repeat(40);
        let s = json!({"claim": {"generation": 2}, "notes": [
            {"kind": "note", "generation": 2, "session": "w", "body": format!("submitted {sha}")},
            {"kind": "note", "generation": 1, "session": "x", "body": format!("submitted {}", "b".repeat(40))},
            {"kind": "note", "generation": null, "session": "y", "body": format!("submitted {}", "c".repeat(40))},
        ]});
        assert_eq!(
            submitted(&s),
            Some(Submitted {
                sha,
                session: "w".into()
            })
        );
        assert_eq!(submitted(&json!({"claim": null, "notes": []})), None);
    }

    #[test]
    fn keys_and_criteria() {
        assert_eq!(
            keys("test:A.b, test:C;commit:abc x", "test"),
            vec!["A.b", "C"]
        );
        assert_eq!(keys("pretest:A", "test"), Vec::<&str>::new());
        let c = |done: bool, ev: &str| json!({"n": 1, "text": "t", "done": done, "evidence": ev});
        assert!(criteria_refusal(&[]).is_some());
        assert!(
            criteria_refusal(&[c(false, "")])
                .unwrap()
                .contains("not checked")
        );
        assert!(
            criteria_refusal(&[c(true, " ")])
                .unwrap()
                .contains("without evidence")
        );
        assert!(
            criteria_refusal(&[c(true, "commit:abc")])
                .unwrap()
                .contains("names a test")
        );
        assert_eq!(criteria_refusal(&[c(true, "test:x")]), None);
    }

    #[test]
    fn issue_id_is_read_from_the_last_paragraph() {
        assert_eq!(
            issue_id("Merge A-1: t\n\nbody\n\nIssue-ID: A-1\n").as_deref(),
            Some("A-1")
        );
        assert_eq!(issue_id("Issue-ID: A-1"), None);
        assert_eq!(issue_id("x\n\nIssue-ID: A-1\n\nmore"), None);
    }

    #[test]
    fn refusal_counting() {
        assert_eq!(
            refusal_cause("finish refused [gate-red]: x").as_deref(),
            Some("gate-red")
        );
        assert_eq!(
            refusal_cause("finish refused: gate red (exit 1)").as_deref(),
            Some("gate-red")
        );
        assert_eq!(refusal_cause("finish held: x"), None);
        let n = |b: &str| json!({"kind": "note", "body": b});
        assert_eq!(rework_state(&[], "gate-red", 2, 3), ("ready", false));
        assert_eq!(
            rework_state(&[n("finish refused [gate-red]: x")], "gate-red", 2, 3),
            ("blocked", true)
        );
        assert_eq!(
            rework_state(&[n("finish refused [gate-red]: x")], "conflict", 2, 3),
            ("ready", false)
        );
        let two = [
            n("finish refused [gate-red]: x"),
            n("finish refused [conflict]: y"),
        ];
        assert_eq!(rework_state(&two, "other", 2, 3), ("blocked", false));
        let ev = [
            n("finish refused: the evidence does not hold"),
            n("finish refused [conflict]: y"),
        ];
        assert_eq!(rework_state(&ev, "gate-red", 2, 3), ("ready", false));
    }
}
