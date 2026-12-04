//! A reviewer's verdict file, read back: `verdict:`, `summary:`,
//! `finding:`, `scope:` and `read:` lines, or a refutation's `upheld:` and
//! `refuted:` lines.

use serde_json::Value;

/// A reviewer's verdict.
#[derive(Debug, PartialEq)]
pub(super) struct Verdict {
    pub(super) pass: bool,
    pub(super) summary: String,
    pub(super) findings: Vec<String>,
    /// The files named on `read:` lines.
    pub(super) read: Vec<String>,
}

pub(super) fn parse(text: &str) -> std::result::Result<Verdict, String> {
    let mut pass = None;
    let mut summary = String::new();
    let mut findings = Vec::new();
    let mut read = Vec::new();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim().to_lowercase().as_str() {
            "read" if !v.is_empty() => read.push(path(v)),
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
        read,
    })
}

/// A path as a reviewer may write it: quoted or in backticks, with `\`
/// or a leading `./`.
fn path(p: &str) -> String {
    let p = p.trim().trim_matches(|c| c == '`' || c == '"' || c == '\'');
    p.replace('\\', "/").trim_start_matches("./").to_string()
}

/// Refuses a verdict that does not name, on its `read:` lines, every file
/// the brief could not show inline (`unshown`, from the job's data): a
/// pass or a fail on a diff the reviewer did not finish reading.
pub(super) fn unread(v: Verdict, unshown: &Value) -> std::result::Result<Verdict, String> {
    let missing: Vec<&str> = unshown
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|f| !v.read.contains(&path(f)))
        .collect();
    if missing.is_empty() {
        return Ok(v);
    }
    let more = match missing.len() {
        n if n > 5 => format!(" and {} more", n - 5),
        _ => String::new(),
    };
    Err(format!(
        "its verdict names no `read:` line for {} of the files the brief did not show: {}{more}",
        missing.len(),
        missing[..missing.len().min(5)].join(", ")
    ))
}

/// The verdict after a refutation pass: the findings it upheld (all of
/// them when it wrote nothing usable) fail the change; none, it passes.
pub(super) fn refuted(text: &str, findings: &Value) -> Verdict {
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
        read: Vec::new(),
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

    #[test]
    fn a_verdict_must_name_every_file_the_brief_did_not_show() {
        let unshown = json!(["src/b.rs", "c d.txt"]);
        let v = parse("verdict: pass\nread: `src\\b.rs`\n").unwrap();
        let e = unread(v, &unshown).unwrap_err();
        assert!(e.contains("1 of the files") && e.contains("c d.txt"), "{e}");
        let v = parse("verdict: pass\nread: ./src/b.rs\nread: \"c d.txt\"\n").unwrap();
        assert!(unread(v, &unshown).is_ok());
        let v = parse("verdict: pass\n").unwrap();
        assert!(unread(v, &json!(null)).is_ok());
    }
}
