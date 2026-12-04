//! A reviewer's verdict file, and the verdict after a refutation pass
//! (moved out of `review.rs`, which reached its size limit).

use serde_json::Value;

/// A reviewer's verdict.
#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub pass: bool,
    pub summary: String,
    pub findings: Vec<String>,
}

pub fn parse(text: &str) -> std::result::Result<Verdict, String> {
    let mut pass = None;
    let mut summary = String::new();
    let mut findings = Vec::new();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim().to_lowercase().as_str() {
            "verdict" => pass = Some(v.eq_ignore_ascii_case("pass")),
            "summary" => summary = v.to_string(),
            "finding" if !v.is_empty() => findings.push(v.to_string()),
            "scope" if !v.is_empty() && !v.eq_ignore_ascii_case("none") => {
                findings.push(format!("scope | | {v}"))
            }
            _ => {}
        }
    }
    let Some(pass) = pass else {
        return Err("it wrote no `verdict:` line".to_string());
    };
    if !pass && findings.is_empty() {
        return Err("it failed the change without naming a finding".to_string());
    }
    Ok(Verdict {
        pass,
        summary,
        findings,
    })
}

/// The verdict after a refutation pass: the findings it upheld (all of
/// them when it wrote nothing usable) fail the change; none, it passes.
pub fn refuted(text: &str, findings: &Value) -> Verdict {
    let all: Vec<String> = findings
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f.as_str().map(str::to_string))
        .collect();
    let mut upheld = Vec::new();
    let mut refuted = Vec::new();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let n: Option<usize> = v.split('|').next().and_then(|n| n.trim().parse().ok());
        match (k.trim().to_lowercase().as_str(), n) {
            ("upheld", Some(n)) => upheld.push(n),
            ("refuted", Some(n)) => refuted.push(n),
            _ => {}
        }
    }
    let kept: Vec<String> = all
        .iter()
        .enumerate()
        .filter(|(i, _)| upheld.contains(&(i + 1)) || !refuted.contains(&(i + 1)))
        .map(|(_, f)| f.clone())
        .collect();
    Verdict {
        pass: kept.is_empty(),
        summary: if kept.is_empty() {
            "every finding was refuted".to_string()
        } else {
            format!("{} of {} findings upheld", kept.len(), all.len())
        },
        findings: kept,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verdicts() {
        let v = parse("verdict: pass\nsummary: fine\nscope: none\n").unwrap();
        assert!(v.pass && v.findings.is_empty());
        let v = parse("Verdict: fail\nfinding: tests | a.rs:3 | asserts nothing\n").unwrap();
        assert!(!v.pass);
        assert_eq!(v.findings, ["tests | a.rs:3 | asserts nothing"]);
        assert!(parse("verdict: fail\nscope: none\n").is_err());
        assert!(parse("looks good to me").is_err());
        let f = json!(["a", "b"]);
        assert!(refuted("refuted: 1 | no\nrefuted: 2 | no\n", &f).pass);
        assert_eq!(refuted("refuted: 1 | no\n", &f).findings, ["b"]);
        assert_eq!(refuted("", &f).findings, ["a", "b"]);
        let v = parse("verdict: pass\nscope: also renames the API\n").unwrap();
        assert_eq!(v.findings, ["scope | | also renames the API"]);
    }
}
