//! The proof that a reviewer read every changed file its brief did not
//! show. The proof is what the reviewer's commands returned, not what they
//! asked for: a file counts as read when a successful tool result holds its
//! `diff --git` header with its change after it, or its content from a
//! read of the file. A folder, glob, brace or variable pathspec therefore
//! counts as long as its output shows the file (one review's four passing
//! verdicts were refused because they read by folder, 2026-12-04).
//!
//! An engine whose log holds tool calls but no tool results is judged by
//! its commands' text, as before; one whose log holds no tool calls at all
//! is taken at its word, from the verdict's `read:` lines.
//!
//! A file the reviewed change deletes never needs reading: there is
//! nothing left of it but the deletion. Two passing reviews were refused
//! for 43 deleted files they had looked at as a folder (2026-12-15).

use serde_json::Value;
use std::collections::HashMap;

/// A path as a reviewer or a tool call may write it: quoted or in
/// backticks, with `\` or a leading `./`.
pub(super) fn path(p: &str) -> String {
    let p = p.trim().trim_matches(|c| c == '`' || c == '"' || c == '\'');
    p.replace('\\', "/").trim_start_matches("./").to_string()
}

/// Which files of the unshown list were not shown to be read, and how
/// the proof was taken.
pub(super) struct Missing {
    pub(super) files: Vec<String>,
    /// `results`, `commands` or `read-lines`.
    pub(super) by: &'static str,
}

impl Missing {
    /// The refusal's words.
    pub(super) fn why(&self) -> String {
        let more = match self.files.len() {
            n if n > 5 => format!(" and {} more", n - 5),
            _ => String::new(),
        };
        let what = if self.by == "read-lines" {
            "its verdict names no `read:` line for"
        } else {
            "it never read"
        };
        format!(
            "{what} {} of the files the brief did not show: {}{more}",
            self.files.len(),
            self.files[..self.files.len().min(5)].join(", ")
        )
    }
}

/// The files of `unshown` (the job's list) that `log` (stream-json) does
/// not show the reviewer reading; `read` are the verdict's `read:` lines.
/// A file `gone` says the change deleted is never missing.
pub(super) fn missing(
    read: &[String],
    unshown: &Value,
    log: &str,
    gone: impl Fn(&str) -> bool,
) -> Missing {
    let files: Vec<String> = unshown
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        // Git's own path, before it is made to look like a reviewer's:
        // `'a'` is not `a`.
        .filter(|f| !gone(f))
        .map(path)
        .collect();
    let log = Log::parse(log);
    let (by, files): (&'static str, Vec<String>) = if log.logs_results {
        let seen = log.proven();
        (
            "results",
            files.into_iter().filter(|f| !has(&seen, f)).collect(),
        )
    } else if !log.calls.is_empty() {
        (
            "commands",
            files
                .into_iter()
                .filter(|f| !log.calls.iter().any(|c| by_command(c, f)))
                .collect(),
        )
    } else {
        (
            "read-lines",
            files.into_iter().filter(|f| !read.contains(f)).collect(),
        )
    };
    Missing { files, by }
}

/// One tool call: its id, name, and its file or command, `\` made `/`.
struct Call {
    id: String,
    name: String,
    file: String,
    command: String,
    /// A read that starts past the file's first line.
    partial: bool,
}

/// The tool calls in a stream-json log and their successful results.
struct Log {
    calls: Vec<Call>,
    /// The successful results, by call id.
    results: HashMap<String, String>,
    /// Whether the engine logs tool results at all (failed ones too).
    logs_results: bool,
}

impl Log {
    fn parse(log: &str) -> Log {
        let mut calls = Vec::new();
        let mut results = HashMap::new();
        let mut logs_results = false;
        for l in log.lines() {
            let Ok(v) = serde_json::from_str::<Value>(l.trim()) else {
                continue;
            };
            for t in v["message"]["content"].as_array().into_iter().flatten() {
                if t["type"] == "tool_use" {
                    let i = &t["input"];
                    let s = |k: &str| i[k].as_str().unwrap_or("").replace('\\', "/");
                    calls.push(Call {
                        id: t["id"].as_str().unwrap_or("").to_string(),
                        name: t["name"].as_str().unwrap_or("").to_string(),
                        file: s("file_path"),
                        command: s("command"),
                        partial: i["offset"].as_u64().is_some_and(|o| o > 1),
                    });
                } else if t["type"] == "tool_result" {
                    logs_results = true;
                    if t["is_error"] == true {
                        continue;
                    }
                    let text = match &t["content"] {
                        Value::String(s) => s.clone(),
                        Value::Array(a) => a
                            .iter()
                            .filter_map(|p| p["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n"),
                        _ => String::new(),
                    };
                    if let Some(id) = t["tool_use_id"].as_str() {
                        results.insert(id.to_string(), text);
                    }
                }
            }
        }
        Log {
            calls,
            results,
            logs_results,
        }
    }

    /// The files the successful results show.
    fn proven(&self) -> Vec<String> {
        let mut out = Vec::new();
        for c in &self.calls {
            let Some(text) = self.results.get(&c.id) else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            if c.name == "Read" {
                if !c.partial && !c.file.is_empty() {
                    out.push(c.file.clone());
                }
                // A read of a saved command output can hold a diff too.
                out.extend(headers(text));
            } else if diff_command(&c.command) {
                out.extend(headers(text));
            }
        }
        out
    }
}

/// Whether `seen` (paths as tools wrote them) holds the changed file `f`.
fn has(seen: &[String], f: &str) -> bool {
    seen.iter().any(|p| p == f || p.ends_with(&format!("/{f}")))
}

/// A command that may print a diff. One that also asks for a summary counts:
/// only a diff has the headers its output is searched for.
fn diff_command(command: &str) -> bool {
    let cmd = command.to_lowercase();
    cmd.contains("git diff") || cmd.contains("git show") || cmd.contains("git log -p")
}

fn summary(cmd: &str) -> bool {
    [
        "--stat",
        "--name-only",
        "--name-status",
        "--numstat",
        "--shortstat",
    ]
    .iter()
    .any(|s| cmd.contains(s))
}

/// The new-side paths of the `diff --git` headers in `text` that have
/// their change after them ([`shows`]). A header with nothing after it, or
/// the last header of an output the engine cut, proves nothing.
fn headers(text: &str) -> Vec<String> {
    let cut = text.contains("<persisted-output>") || text.contains("output truncated");
    let lines: Vec<&str> = text.lines().collect();
    let at: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.starts_with("diff --git "))
        .map(|(i, _)| i)
        .collect();
    let mut out = Vec::new();
    for (k, &i) in at.iter().enumerate() {
        let body = match at.get(k + 1) {
            Some(&next) => shows(&lines[i + 1..next]),
            None => !cut && shows(&lines[i + 1..]),
        };
        if body && let Some(p) = new_path(lines[i]) {
            out.push(p);
        }
    }
    out
}

/// Whether the lines under a diff header show the change: a changed line,
/// or what stands for it where git prints none (a binary file, a rename, a
/// new mode, a deleted or an empty file).
fn shows(body: &[&str]) -> bool {
    const WHOLE: [&str; 6] = [
        "Binary files ",
        "GIT binary patch",
        "rename to ",
        "copy to ",
        "new mode ",
        "deleted file mode ",
    ];
    // The blob of an empty file.
    let empty = |l: &str| l.starts_with("index ") && l.contains("..e69de29");
    body.iter().any(|l| {
        let changed = (l.starts_with('+') && !l.starts_with("+++ "))
            || (l.starts_with('-') && !l.starts_with("--- "));
        changed || empty(l) || WHOLE.iter().any(|w| l.starts_with(w))
    })
}

/// The new-side path of a `diff --git a/<old> b/<new>` header, unquoted.
fn new_path(header: &str) -> Option<String> {
    let rest = header.strip_prefix("diff --git ")?;
    if let Some(q) = rest.strip_suffix('"') {
        let start = q.rfind(" \"b/")?;
        return Some(unquote(&q[start + 4..]));
    }
    let start = rest.rfind(" b/")?;
    Some(rest[start + 3..].to_string())
}

/// Undoes git's C-style quoting of a path (`\"`, `\\`, `\t`, `\n` and
/// octal bytes).
fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let n = b[i + 1];
            if (b'0'..=b'7').contains(&n) && i + 3 < b.len() {
                let oct = &s[i + 1..i + 4];
                if let Ok(v) = u8::from_str_radix(oct, 8) {
                    out.push(v);
                    i += 4;
                    continue;
                }
            }
            out.push(match n {
                b't' => b'\t',
                b'n' => b'\n',
                other => other,
            });
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

/// The fallback for an engine that logs no tool results: whether `c`'s
/// own text shows the file `f` (a read of it, a command that prints it
/// naming it, or a whole unfiltered diff). A summary never counts.
fn by_command(c: &Call, f: &str) -> bool {
    if c.name == "Read" && (c.file == f || c.file.ends_with(&format!("/{f}"))) {
        return true;
    }
    let cmd = c.command.to_lowercase();
    if summary(&cmd) {
        return false;
    }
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
    git && !cmd.contains(" -- ")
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(id: &str, name: &str, key: &str, value: &str) -> String {
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": id, "name": name, "input": {key: value}}]}})
        .to_string()
    }

    fn result(id: &str, text: &str, error: bool) -> String {
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": text, "is_error": error}]}})
        .to_string()
    }

    fn gone(log: &[String], unshown: serde_json::Value) -> Vec<String> {
        missing(&[], &unshown, &log.join("\n"), |_| false).files
    }

    #[test]
    fn with_no_tool_log_the_read_lines_are_the_proof() {
        let unshown = json!(["src/b.rs", "c d.txt"]);
        let m = missing(&["src/b.rs".into()], &unshown, "", |_| false);
        assert_eq!(m.files, ["c d.txt"]);
        assert!(m.why().contains("no `read:` line for 1"), "{}", m.why());
        let m = missing(&["src/b.rs".into(), "c d.txt".into()], &unshown, "", |_| {
            false
        });
        assert!(m.files.is_empty());
        assert!(missing(&[], &json!(null), "", |_| false).files.is_empty());
    }

    #[test]
    fn a_result_holding_the_files_diff_proves_it_read_however_it_was_asked() {
        let unshown = json!(["src/w/a.rs", "src/w/b c.rs", "docs/é.md", "gone.txt"]);
        // A folder pathspec: the result holds both files' headers and lines.
        let out = "diff --git a/src/w/a.rs b/src/w/a.rs\n+a\n\
                   diff --git a/src/w/b c.rs b/src/w/b c.rs\n+b\n\
                   diff --git \"a/docs/\\303\\251.md\" \"b/docs/\\303\\251.md\"\n+c\n\
                   diff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n";
        let log = [
            call("t1", "Bash", "command", "git diff $B $T -- src/w docs"),
            result("t1", out, false),
        ];
        assert!(gone(&log, unshown.clone()).is_empty());
        // The same command, as an error, or with only a summary: nothing.
        let log = [
            call("t1", "Bash", "command", "git diff $B $T -- src/w"),
            result("t1", out, true),
            call(
                "t2",
                "Bash",
                "command",
                "git diff --stat $B $T -- src/w/a.rs",
            ),
            result("t2", " src/w/a.rs | 2 +-\n 1 file changed", false),
            call(
                "t3",
                "Bash",
                "command",
                "echo diff --git a/gone.txt b/gone.txt",
            ),
            result("t3", out, false),
        ];
        assert_eq!(gone(&log, unshown.clone()).len(), 4);
        // A summary and the diff asked for in one command: the diff counts.
        let both = format!(" src/w/a.rs | 2 +-\n 1 file changed\n{out}");
        let log = [
            call(
                "t1",
                "Bash",
                "command",
                "git diff --stat $B $T; git diff $B $T -- src/w docs",
            ),
            result("t1", &both, false),
        ];
        assert!(gone(&log, unshown.clone()).is_empty());
        // A header with nothing after it, or the last one of a cut output,
        // proves nothing.
        let cut = "diff --git a/src/w/a.rs b/src/w/a.rs\n+a\n\
                   diff --git a/gone.txt b/gone.txt\n+x\n<persisted-output> saved to f";
        let log = [
            call("t1", "Bash", "command", "git show HEAD"),
            result("t1", cut, false),
        ];
        assert_eq!(gone(&log, json!(["src/w/a.rs", "gone.txt"])), ["gone.txt"]);
        let log = [
            call("t1", "Bash", "command", "git diff a b"),
            result("t1", "diff --git a/src/w/a.rs b/src/w/a.rs", false),
        ];
        assert_eq!(gone(&log, json!(["src/w/a.rs"])), ["src/w/a.rs"]);
        // Nor do the lines above the change, which `head -2` leaves; an
        // empty file and a rename have no more to show.
        let top = "diff --git a/src/w/a.rs b/src/w/a.rs\nindex 1a2..3b4 100644\n\
                   --- a/src/w/a.rs\n+++ b/src/w/a.rs\n";
        let whole = "diff --git a/n.txt b/n.txt\nnew file mode 100644\nindex 000..e69de29\n\
                     diff --git a/o.rs b/p.rs\nsimilarity index 100%\nrename from o.rs\n\
                     rename to p.rs\n";
        let log = [
            call("t1", "Bash", "command", "git diff a b | head -4"),
            result("t1", top, false),
            call("t2", "Bash", "command", "git diff a b -- n.txt p.rs"),
            result("t2", whole, false),
        ];
        assert_eq!(
            gone(&log, json!(["src/w/a.rs", "n.txt", "p.rs"])),
            ["src/w/a.rs"]
        );
    }

    #[test]
    fn a_read_of_the_file_counts_unless_it_failed_or_started_part_way() {
        let unshown = json!(["src/b.rs"]);
        let log = [
            call("t1", "Read", "file_path", "C:\\w\\verify-X\\src\\b.rs"),
            result("t1", "1\tfn b() {}", false),
        ];
        assert!(gone(&log, unshown.clone()).is_empty());
        let log = [
            call("t1", "Read", "file_path", "/w/src/b.rs"),
            result("t1", "no such file", true),
        ];
        assert_eq!(gone(&log, unshown.clone()), ["src/b.rs"]);
        let partial = json!({"type": "assistant", "message": {"content": [{"type": "tool_use",
            "id": "t1", "name": "Read", "input": {"file_path": "/w/src/b.rs", "offset": 400}}]}});
        let log = [partial.to_string(), result("t1", "400\tx", false)];
        assert_eq!(gone(&log, unshown), ["src/b.rs"]);
    }

    #[test]
    fn with_calls_but_no_results_the_commands_text_is_the_proof() {
        let unshown = json!(["src/b.rs", "data.txt"]);
        let log = [call("t1", "Bash", "command", "git status")];
        let m = missing(&["src/b.rs".into()], &unshown, &log.join("\n"), |_| false);
        assert!(m.why().starts_with("it never read 2 of"), "{}", m.why());
        let log = [
            call("t1", "Read", "file_path", "C:\\w\\src\\b.rs"),
            call("t2", "Bash", "command", "git diff a1 b2 -- \"data.txt\""),
        ];
        assert!(gone(&log, unshown.clone()).is_empty());
        // A longer name, a summary naming the file, a backup: none count.
        let log = [
            call("t1", "Bash", "command", "git diff a1 b2 -- old-data.txt"),
            call("t2", "Bash", "command", "git diff --stat a1 b2 -- src/b.rs"),
            call("t3", "Read", "file_path", "/w/src/b.rs.orig"),
        ];
        assert_eq!(gone(&log, unshown.clone()).len(), 2);
        let log = [call("t1", "Bash", "command", "git diff a1 b2")];
        assert!(gone(&log, unshown).is_empty());
    }

    #[test]
    fn a_deleted_file_is_never_missing() {
        // 43 deleted files looked at as a folder (`git diff --stat`), never
        // as their own diff: the pass stands for them, and only the
        // changed file left unread is missing.
        let unshown = json!(["db/Old.gen.cs", "db/Older.cs", "src/kept.rs"]);
        let log = [
            call("t1", "Bash", "command", "git diff --stat a b -- db"),
            result("t1", " db/Old.gen.cs | 900 ------", false),
        ];
        let gone = |f: &str| f.starts_with("db/");
        let m = missing(&[], &unshown, &log.join("\n"), gone);
        assert_eq!(m.files, ["src/kept.rs"]);
        // Every way of proving: commands only, or read lines only.
        let log = [call("t1", "Bash", "command", "git status")];
        assert_eq!(
            missing(&[], &unshown, &log.join("\n"), gone).files,
            ["src/kept.rs"]
        );
        assert!(
            missing(&["src/kept.rs".into()], &unshown, "", gone)
                .files
                .is_empty()
        );
    }

    #[test]
    fn a_deleted_file_excuses_only_its_own_exact_path() {
        // `a b` is deleted; a changed file literally named `'a b'` stays
        // required, and so does `a`.
        let unshown = json!(["a b", "'a b'", "a"]);
        let m = missing(&[], &unshown, "", |f| f == "a b");
        assert_eq!(m.files, ["a b", "a"]);
    }
}
