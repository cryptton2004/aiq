//! A reviewer's verdict file, read back (`verdict:`, `summary:`,
//! `finding:`, `bug:`, `gap:`, `tidy:`, `followup:`, `scope:` and `read:` lines, or a refutation's `upheld:` and
//! `refuted:` lines and a re-review's `earlier:` lines), and whether a
//! fail names a concrete finding.

use super::read::path;
use crate::points::{BUG, GAP, Remark, TIDY};
use serde_json::Value;

/// A reviewer's verdict.
#[derive(Debug, PartialEq)]
pub(super) struct Verdict {
    pub(super) pass: bool,
    pub(super) summary: String,
    pub(super) findings: Vec<String>,
    /// The files named on `read:` lines.
    pub(super) read: Vec<String>,
    /// A re-review's word on each earlier finding (`earlier: R1.2 |
    /// holds`): its id and `holds`, `fixed` or `withdrawn`.
    pub(super) earlier: Vec<(String, String)>,
    /// The remarks (`bug:`, `gap:`, `tidy:`, `followup:` lines), which
    /// never fail it.
    pub(super) followups: Vec<String>,
}

/// A line that says there is nothing to say.
fn nothing(v: &str) -> bool {
    let v = v.trim().trim_end_matches('.').to_lowercase();
    matches!(v.as_str(), "" | "none" | "n/a" | "-")
}

/// The remarks of a verdict file, readable as a verdict or not. In doubt a
/// remark is a bug, which reaches the owner: a `followup:`, a `finding:` of
/// a pass, and a `gap:` with a part missing.
pub(super) fn remarks(text: &str) -> Vec<Remark> {
    let lines = || {
        text.lines()
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_lowercase(), v.trim()))
    };
    let pass = lines().any(|(k, v)| k == "verdict" && v.eq_ignore_ascii_case("pass"));
    lines()
        .filter(|(_, v)| !nothing(v))
        .filter_map(|(k, v)| {
            let class = match k.as_str() {
                "bug" | "followup" => BUG,
                "gap" if v.split('|').filter(|p| !nothing(p)).count() >= 3 => GAP,
                "gap" => BUG,
                "tidy" => TIDY,
                "finding" if pass => BUG,
                _ => return None,
            };
            Some(Remark {
                class,
                text: v.to_string(),
            })
        })
        .collect()
}

pub(super) fn parse(text: &str) -> std::result::Result<Verdict, String> {
    let mut pass = None;
    let mut summary = String::new();
    let mut findings = Vec::new();
    let mut read = Vec::new();
    let mut earlier = Vec::new();
    let mut followups = Vec::new();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim().to_lowercase().as_str() {
            "verdict" => {
                pass = match v.to_lowercase().as_str() {
                    "pass" => Some(true),
                    "fail" => Some(false),
                    _ => return Err(format!("its verdict is `{v}`, not pass or fail")),
                }
            }
            "summary" => summary = v.to_string(),
            "finding" if !nothing(v) => findings.push(v.to_string()),
            "bug" | "gap" | "tidy" | "followup" if !nothing(v) => followups.push(v.to_string()),
            "scope" if !v.is_empty() && !v.eq_ignore_ascii_case("none") => {
                findings.push(format!("scope | | {v}"))
            }
            "read" if !v.is_empty() => read.push(path(v)),
            "earlier" => {
                if let Some((id, d)) = v.split_once('|') {
                    earlier.push((id.trim().to_uppercase(), d.trim().to_lowercase()));
                }
            }
            _ => {}
        }
    }
    let Some(pass) = pass else {
        return Err("it wrote no `verdict:` line".to_string());
    };
    // Points for later never fail a change, but a fail that names only
    // them is no verdict, never read as a pass: it may hide an earlier
    // finding that still holds. The review runs again.
    if !pass && findings.is_empty() {
        return Err("it failed the change without naming a finding".to_string());
    }
    Ok(Verdict {
        pass,
        summary,
        findings,
        read,
        earlier,
        followups,
    })
}

/// Whether a failing verdict names at least one concrete, checkable
/// blocking finding: a `<lens> | <file>:<line> | <what>` finding (not a
/// `scope:` line) whose file exists in the change (`exists`) and is not one
/// the reviewer left unread. Such a fail goes back to the builder even when
/// the reviewer did not read every file (a real defect was held back four
/// hours while five fails naming it were refused, 2026-12-04).
pub(super) fn concrete(
    findings: &[String],
    unread: &[String],
    exists: impl Fn(&str) -> bool,
) -> bool {
    findings.iter().any(|f| {
        let mut parts = f.split('|').map(str::trim);
        let lens = parts.next().unwrap_or("").to_lowercase();
        let at = parts.next().unwrap_or("");
        let what = parts.next().unwrap_or("");
        if lens.is_empty() || lens == "scope" || what.is_empty() {
            return false;
        }
        let Some((file, line)) = at.rsplit_once(':') else {
            return false;
        };
        let file = path(file);
        let line = line.split(['-', ',']).next().unwrap_or("");
        !file.is_empty()
            && !line.is_empty()
            && line.bytes().all(|b| b.is_ascii_digit())
            && !unread.iter().any(|u| u == &file)
            && exists(&file)
    })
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
        pass: kept.is_empty(),
        summary: if kept.is_empty() {
            "every finding was refuted".to_string()
        } else {
            format!("{} of {} findings upheld", kept.len(), all.len())
        },
        findings: kept,
        read: Vec::new(),
        earlier: Vec::new(),
        followups: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_remark_in_doubt_reaches_the_owner() {
        let kinds = |t: &str| remarks(t).iter().map(|r| r.class).collect::<Vec<_>>();
        assert_eq!(kinds("gap: a.rs:1 | adds tax | no tax\n"), [GAP]);
        assert_eq!(kinds("gap: a.rs:1 | no tax\nbug: wrong\n"), [BUG, BUG]);
        assert_eq!(kinds("followup: a.rs:1 | rename\n"), [BUG]);
        assert_eq!(
            kinds("finding: tests | a.rs:1 | weak\nverdict: pass\n"),
            [BUG]
        );
        assert!(kinds("finding: tests | a.rs:1 | weak\nverdict: fail\n").is_empty());
        assert!(kinds("tidy: none.\nbug: N/A\ngap: -\nfollowup:\n").is_empty());
    }

    #[test]
    fn verdicts() {
        let v = parse("verdict: pass\nsummary: fine\nscope: none\n").unwrap();
        assert!(v.pass && v.findings.is_empty());
        let v = parse("Verdict: fail\nfinding: tests | a.rs:3 | asserts nothing\n").unwrap();
        assert!(!v.pass);
        assert_eq!(v.findings, ["tests | a.rs:3 | asserts nothing"]);
        assert!(parse("verdict: fail\nscope: none\n").is_err());
        // A fail with only points for later is no verdict, never a pass.
        assert!(parse("verdict: fail\nfollowup: a.rs:3 | name it x\n").is_err());
        let v = parse("verdict: pass\nfollowup: a.rs:3 | name it x\n").unwrap();
        assert!(v.pass && v.findings.is_empty());
        assert_eq!(v.followups, ["a.rs:3 | name it x"]);
        let v =
            parse("verdict: fail\nfinding: tests | a.rs:3 | x\nfollowup: b.rs:1 | y\n").unwrap();
        assert!(!v.pass);
        assert_eq!(v.followups, ["b.rs:1 | y"]);
        assert!(parse("looks good to me").is_err());
        let f = json!(["a", "b"]);
        assert!(refuted("refuted: 1 | no\nrefuted: 2 | no\n", &f).pass);
        assert_eq!(refuted("refuted: 1 | no\n", &f).findings, ["b"]);
        assert_eq!(refuted("", &f).findings, ["a", "b"]);
        let v = parse("verdict: pass\nscope: also renames the API\n").unwrap();
        assert_eq!(v.findings, ["scope | | also renames the API"]);
        // A misspelt verdict is no verdict, never a fail.
        let e = parse("verdict: passed\nfinding: tests | a.rs:3 | x\n").unwrap_err();
        assert!(e.contains("not pass or fail"), "{e}");
        let v = parse("verdict: fail\nfinding: tests | a.rs:3 | x\nearlier: r1.2 | Holds\nearlier: R1.1 | fixed\n")
            .unwrap();
        assert_eq!(
            v.earlier,
            [
                ("R1.2".into(), "holds".into()),
                ("R1.1".into(), "fixed".into())
            ]
        );
    }

    #[test]
    fn only_a_file_and_line_in_the_change_make_a_fail_concrete() {
        let exists = |f: &str| f == "src/a.rs" || f == "b.txt";
        let c = |f: &str| concrete(&[f.to_string()], &["b.txt".to_string()], exists);
        assert!(c("tests | src/a.rs:12 | asserts nothing"));
        assert!(c("wired | `src\\a.rs:3-9` | unreachable"));
        // No line, no file, a file that is not there, a scope line, no text,
        // or a file the reviewer left unread: not concrete.
        assert!(!c("tests | src/a.rs | asserts nothing"));
        assert!(!c("tests | | asserts nothing"));
        assert!(!c("tests | src/zz.rs:4 | asserts nothing"));
        assert!(!c("scope | src/a.rs:1 | also renames"));
        assert!(!c("tests | src/a.rs:1 |"));
        assert!(!c("tests | b.txt:2 | wrong"));
    }
}
