//! A reviewer's verdict file, read back (`verdict:`, `summary:`,
//! `finding:`, `scope:` and `read:` lines, or a refutation's `upheld:` and
//! `refuted:` lines), and the check that the reviewer read every changed
//! file its brief could not show.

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
            "verdict" => pass = Some(v.eq_ignore_ascii_case("pass")),
            "summary" => summary = v.to_string(),
            "finding" if !v.is_empty() => findings.push(v.to_string()),
            "scope" if !v.is_empty() && !v.eq_ignore_ascii_case("none") => {
                findings.push(format!("scope | | {v}"))
            }
            "read" if !v.is_empty() => read.push(path(v)),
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

/// A path as a reviewer or a tool call may write it: quoted or in
/// backticks, with `\` or a leading `./`.
fn path(p: &str) -> String {
    let p = p.trim().trim_matches(|c| c == '`' || c == '"' || c == '\'');
    p.replace('\\', "/").trim_start_matches("./").to_string()
}

/// Refuses a verdict given without reading every file the brief did not
/// show (`unshown`, from the job's data). The proof is the reviewer's own
/// tool calls in its engine log (`log`, stream-json): a read of the file,
/// or a command that shows it. Only an engine whose log holds no tool
/// calls at all is taken at its word, from the verdict's `read:` lines.
pub(super) fn unread(v: Verdict, unshown: &Value, log: &str) -> Result<Verdict, String> {
    let files: Vec<&str> = unshown
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if files.is_empty() {
        return Ok(v);
    }
    let calls = tool_calls(log);
    let missing: Vec<&str> = files
        .into_iter()
        .filter(|f| {
            let f = path(f);
            if calls.is_empty() {
                !v.read.contains(&f)
            } else {
                !calls.iter().any(|c| shows(c, &f))
            }
        })
        .collect();
    if missing.is_empty() {
        return Ok(v);
    }
    let more = match missing.len() {
        n if n > 5 => format!(" and {} more", n - 5),
        _ => String::new(),
    };
    let what = if calls.is_empty() {
        "its verdict names no `read:` line for"
    } else {
        "it never read"
    };
    Err(format!(
        "{what} {} of the files the brief did not show: {}{more}",
        missing.len(),
        missing[..missing.len().min(5)].join(", ")
    ))
}

/// One tool call: its name and its file or command, `\` made `/`.
struct Call {
    name: String,
    file: String,
    command: String,
}

/// The tool calls in a stream-json engine log.
fn tool_calls(log: &str) -> Vec<Call> {
    let mut out = Vec::new();
    for l in log.lines() {
        let Ok(v) = serde_json::from_str::<Value>(l.trim()) else {
            continue;
        };
        for t in v["message"]["content"].as_array().into_iter().flatten() {
            if t["type"] != "tool_use" {
                continue;
            }
            let i = &t["input"];
            let s = |k: &str| i[k].as_str().unwrap_or("").replace('\\', "/");
            out.push(Call {
                name: t["name"].as_str().unwrap_or("").to_string(),
                file: s("file_path"),
                command: s("command"),
            });
        }
    }
    out
}

/// Whether `c` shows the changed file `f`: a Read of it, a command that
/// prints it (git diff or show, or a file printer) naming it, or a whole
/// `git diff` or `git show` with no paths.
fn shows(c: &Call, f: &str) -> bool {
    if c.name == "Read" && (c.file == f || c.file.ends_with(&format!("/{f}"))) {
        return true;
    }
    let cmd = c.command.to_lowercase();
    let git = cmd.contains("git diff") || cmd.contains("git show") || cmd.contains("git log -p");
    if git && names(&c.command, f) {
        return true;
    }
    let printer = [
        "cat ",
        "type ",
        "get-content ",
        "head ",
        "tail ",
        "sed ",
        "more ",
        "less ",
    ]
    .iter()
    .any(|p| {
        cmd.starts_with(p) || cmd.contains(&format!(" {p}")) || cmd.contains(&format!("|{p}"))
    });
    if printer && names(&c.command, f) {
        return true;
    }
    let summary = [
        "--stat",
        "--name-only",
        "--name-status",
        "--numstat",
        "--shortstat",
    ]
    .iter()
    .any(|s| cmd.contains(s));
    git && !cmd.contains(" -- ") && !summary
}

/// Whether `text` names the path `f` as a whole path: not as the end of
/// a longer file name, nor the start of one.
fn names(text: &str, f: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    text.match_indices(f).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + f.len()..].chars().next();
        !before.is_some_and(part) && !after.is_some_and(|c| part(c) || c == '/')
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

    fn call(name: &str, key: &str, value: &str) -> String {
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": name, "input": {key: value}}]}})
        .to_string()
    }

    #[test]
    fn with_no_tool_log_the_read_lines_are_the_proof() {
        let unshown = json!(["src/b.rs", "c d.txt"]);
        let v = parse("verdict: pass\nread: `src\\b.rs`\n").unwrap();
        let e = unread(v, &unshown, "").unwrap_err();
        assert!(
            e.contains("no `read:` line for 1") && e.contains("c d.txt"),
            "{e}"
        );
        let v = parse("verdict: pass\nread: ./src/b.rs\nread: \"c d.txt\"\n").unwrap();
        assert!(unread(v, &unshown, "").is_ok());
        let v = parse("verdict: pass\n").unwrap();
        assert!(unread(v, &json!(null), "").is_ok());
    }

    #[test]
    fn with_a_tool_log_only_the_reads_it_shows_count() {
        let unshown = json!(["src/b.rs", "data.txt"]);
        // `read:` lines alone prove nothing when the log has tool calls.
        let log = call("Bash", "command", "git status");
        let v = parse("verdict: pass\nread: src/b.rs\nread: data.txt\n").unwrap();
        let e = unread(v, &unshown, &log).unwrap_err();
        assert!(e.starts_with("it never read 2 of"), "{e}");
        // A Read of the file, a git diff naming it: both count.
        let log = [
            call("Read", "file_path", "C:\\w\\verify-X\\src\\b.rs"),
            call("Bash", "command", "git diff a1 b2 -- \"data.txt\""),
        ]
        .join("\n");
        assert!(unread(parse("verdict: pass\n").unwrap(), &unshown, &log).is_ok());
        // A longer name that ends in the path, or a summary, does not.
        let log = [
            call("Bash", "command", "git diff a1 b2 -- old-data.txt"),
            call("Bash", "command", "git diff --stat a1 b2"),
            call("Read", "file_path", "/w/src/b.rs.orig"),
        ]
        .join("\n");
        let e = unread(parse("verdict: pass\n").unwrap(), &unshown, &log).unwrap_err();
        assert!(e.contains("src/b.rs, data.txt"), "{e}");
        // The whole diff, unfiltered, shows every file.
        let log = call("Bash", "command", "git diff a1 b2");
        assert!(unread(parse("verdict: pass\n").unwrap(), &unshown, &log).is_ok());
    }
}
