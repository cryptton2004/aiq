//! What a red gate's log says: the step that failed and the lines that
//! explain it, for the reason a builder and the owner read
//! ([`crate::redgate`] decides whose fault it was).

use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    /// The first step that failed, when the gate named one.
    pub step: Option<String>,
    /// Its first error lines (at most three).
    pub errors: Vec<String>,
    /// What the runtime or the OS said ran out (memory), when the step's
    /// own output says so ([`crate::redwords::out_of_memory`]).
    pub machine: Option<&'static str>,
    /// Every line of the failing step that names a failure (or, when none
    /// does, its verdict), whole, with the worktree path taken out and `\\`
    /// as `/`: where a path the change touched is looked for
    /// ([`crate::redgate::names_changed`]). Progress lines never count.
    pub evidence: Vec<String>,
}

impl Diagnosis {
    /// `Size gate: SIZE GATE: grew: x.ts 2469 lines (allowed 2459)`, or
    /// empty when the gate named nothing.
    pub fn headline(&self) -> String {
        match (&self.step, self.errors.first()) {
            (Some(s), Some(e)) => format!("{s}: {e}"),
            (Some(s), None) => s.clone(),
            (None, Some(e)) => e.clone(),
            (None, None) => String::new(),
        }
    }
}

fn norm(s: &str) -> String {
    s.replace('\\', "/")
}

/// `line` with `\\` as `/` and the gate worktree's path (`strip`) taken out.
fn unrooted(line: &str, strip: &str) -> String {
    let mut l = norm(line.trim());
    let strip = norm(strip).trim_end_matches('/').to_string();
    if !strip.is_empty() {
        // Paths are case-blind on Windows.
        while let Some(i) = l.to_lowercase().find(&strip.to_lowercase()) {
            let end = (i + strip.len() + 1).min(l.len());
            l.replace_range(i..end, "");
        }
    }
    l
}

fn shorten(line: &str, strip: &str) -> String {
    let mut l = unrooted(line, strip);
    // A trailing `[...project file]` adds nothing a builder needs.
    if l.ends_with(']')
        && let Some(i) = l.rfind(" [")
    {
        l.truncate(i);
    }
    crate::output::line(&l, 240)
}

/// The step a `FAIL <step> (...)` line names.
fn fail_step(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("FAIL")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim();
    // `Build (Release) (0:26, exit 1)`: the last group, when it holds the
    // time or the exit code, is not part of the name.
    let name = match rest.rfind(" (") {
        Some(i) if rest[i..].chars().any(|c| c.is_ascii_digit()) => &rest[..i],
        _ => rest,
    }
    .trim();
    (!name.is_empty() && !name.contains(':')).then(|| name.to_string())
}

/// Reads the gate's log (and `failed-steps.txt` beside its results) for the
/// failing step and its first errors. `strip` is the gate worktree's path.
pub fn diagnose(log: &Path, results: Option<&Path>, strip: &str) -> Diagnosis {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let listed = results
        .and_then(|r| std::fs::read_to_string(r.join("failed-steps.txt")).ok())
        .and_then(|t| {
            t.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_string)
        });
    diagnose_text(&text, listed, strip)
}

/// The gate's own word that the machine, not the change, failed: the first
/// non-empty line of `environment.txt` beside its results, cut to 200
/// characters with control characters taken out.
pub fn reported(results: Option<&Path>) -> Option<String> {
    let text = std::fs::read_to_string(results?.join(crate::gate::ENVIRONMENT)).ok()?;
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().filter(|c| !c.is_control()).take(200).collect())
}

pub fn diagnose_text(text: &str, listed: Option<String>, strip: &str) -> Diagnosis {
    let lines: Vec<&str> = text.lines().collect();
    let step = listed
        .or_else(|| lines.iter().find_map(|l| fail_step(l)))
        .or_else(|| lines.iter().find_map(|l| block_step(l)));
    // The step's own block, when the log has one; else the whole log.
    let located: Option<Vec<&str>> = step.as_ref().and_then(|s| {
        let head = format!("=== {s}: FAIL");
        let at = lines
            .iter()
            .position(|l| l.trim_start().starts_with(&head))?;
        Some(
            lines[at + 1..]
                .iter()
                .take_while(|l| !l.trim_start().starts_with("=== "))
                .copied()
                .collect(),
        )
    });
    let block = located.clone().unwrap_or_else(|| lines.clone());
    let mut errors: Vec<String> = Vec::new();
    let add = |errors: &mut Vec<String>, l: &str| {
        let s = shorten(l, strip);
        if !s.is_empty() && !errors.contains(&s) && errors.len() < 3 {
            errors.push(s);
        }
    };
    // Memory running out comes first: it explains whatever follows.
    let machine = crate::redwords::out_of_memory(&block).map(|(what, line)| {
        add(&mut errors, &line);
        what
    });
    for l in block.iter().filter(|l| !success(l) && is_error(l)) {
        add(&mut errors, l);
    }
    if errors.is_empty() && step.is_some() {
        // No line says "error": a step's verdict is its last line, so that
        // is what the builder reads first (2026-12-06: a docs check whose
        // self-tests passed and whose last line said a page was stale was
        // shown as "self-test passed"). Its first lines follow, as before,
        // for the classifier.
        if let (Some(b), Some(s)) = (&located, &step)
            && let Some(v) = verdict(b, s)
        {
            add(&mut errors, v);
        }
        for l in block.iter().filter(|l| !l.trim().is_empty()).take(2) {
            add(&mut errors, l);
        }
    }
    let mut evidence: Vec<String> = block
        .iter()
        .filter(|l| !success(l) && is_error(l))
        .map(|l| unrooted(l, strip))
        .collect();
    if evidence.is_empty()
        && let (Some(b), Some(s)) = (&located, &step)
        && let Some(v) = verdict(b, s)
    {
        evidence.push(unrooted(v, strip));
    }
    Diagnosis {
        step,
        errors,
        machine,
        evidence,
    }
}

/// The step a `=== <step>: FAIL ...` block header names, for a gate that
/// prints no `FAIL <step>` line.
fn block_step(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("=== ")?;
    let (name, _) = rest.split_once(": FAIL")?;
    let name = name.trim();
    (!name.is_empty() && !name.contains(':')).then(|| name.to_string())
}

/// Is `word` in `low` (lower case) anywhere but as a zero count
/// (`0 errors`, `0 Error(s)`)? `10 errors` is not zero.
fn nonzero(low: &str, word: &str) -> bool {
    low.match_indices(word)
        .any(|(i, _)| prev_token(&low[..i]) != "0")
}

/// The token just before position `i` (`2 failed` -> `2`).
fn prev_token(before: &str) -> &str {
    before
        .trim_end()
        .rsplit([' ', ',', '(', ';', '\t'])
        .next()
        .unwrap_or("")
}

/// A line that names a failure: an error (not `0 errors`), `fail:`, a
/// count of failed tests above zero, a size or rule violation, an
/// exception.
fn is_error(l: &str) -> bool {
    let low = l.to_lowercase();
    nonzero(&low, "error")
        || low.contains("fail:")
        || low.match_indices("failed").any(|(i, _)| {
            let n = prev_token(&low[..i]);
            !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && n != "0"
        })
        || low.contains("grew:")
        || low.contains("violation")
        || low.contains("exception")
}

/// A line that reports success (`self-test passed: 21 cases`, `ok  build`,
/// `Clean tree: ok`) and names no failure, so it never explains a red.
fn success(l: &str) -> bool {
    let low = l.trim().to_lowercase();
    if nonzero(&low, "error") || nonzero(&low, "fail") || low.contains("exception") {
        return false;
    }
    let ok_at_end = low.match_indices(": ok").any(|(i, m)| {
        low[i + m.len()..]
            .chars()
            .next()
            .is_none_or(|c| c == ' ' || c == '(' || c == '.')
    });
    low == "ok"
        || low.starts_with("ok ")
        || low.starts_with("pass ")
        || low.starts_with("passed")
        || ok_at_end
        || low.contains("passed:")
        || low.contains(" passed (")
        || low.ends_with(" passed")
        || low.ends_with(" passed.")
}

/// The last line of a step's block that says something: not blank, not a
/// success line, not one that only gives an exit code (`check: exit 1`),
/// and before the gate's step table (`Step  Result  Time`, rows naming
/// `step`, `GATE: ...`).
fn verdict<'a>(block: &[&'a str], step: &str) -> Option<&'a str> {
    let end = block
        .iter()
        .position(|l| {
            let low = l.trim().to_lowercase();
            (low.starts_with("step ") && low.contains("result")) || low.starts_with("gate:")
        })
        .unwrap_or(block.len());
    block[..end].iter().rev().copied().find(|l| {
        let t = l.trim();
        !t.is_empty()
            && !success(t)
            && !exit_only(t)
            && !(t.starts_with(step) && t.contains("FAIL"))
    })
}

/// A line that only reports an exit code (`check: exit 1`, `(exit 2)`): it
/// restates the red, it does not explain it.
fn exit_only(line: &str) -> bool {
    let low = line.to_lowercase();
    let low = low.trim_end_matches(')').trim_end();
    low.rsplit_once("exit ")
        .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::redgate::{Class, classify, red_text};

    const WT: &str = r"E:\W\Shop.worktrees\gate";

    // A docs check whose self-tests passed and whose last line said a
    // generated page was stale (2026-12-06): aiq showed "self-test passed",
    // the builder fixed the wrong thing, and it went red four more times.
    const STALE: &str = "  ok     Build (Release) (0:57)
  FAIL   Docs checks (11:24, exit 1)
  cancel Door tests (a step failed)

=== Docs checks: FAIL; the last 80 lines of logs/Docs-checks.log ===
  glossary links (G2): 4 declared, 4 checked
Glossary self-test (validator on a temp copy of docs)
  ok   clean copy (green)
  ok   a term cites a missing page (red, 6 message(s) found)
Glossary self-test passed: 21 cases (the clean copy and every planted violation behaved).
Terms by kind: noun 40, verb 22
Up to date: docs/glossary.html (20 terms)
GLOSSARY.md is stale: run tools/build-glossary and commit the page.
Clean tree: ok (the steps left git status as they found it)

  Step                                         Result      Time
  Docs checks                                  FAIL       11:24
GATE: FAIL (8 steps, 1 skipped)
docs-check: exit 1
";

    #[test]
    fn a_step_with_no_error_line_is_explained_by_its_last_line() {
        let d = diagnose_text(STALE, None, WT);
        assert_eq!(d.step.as_deref(), Some("Docs checks"));
        assert_eq!(
            d.errors[0],
            "GLOSSARY.md is stale: run tools/build-glossary and commit the page."
        );
        assert!(
            !d.errors.iter().any(|e| e.contains("self-test passed")),
            "{:?}",
            d.errors
        );
        assert_eq!(
            red_text(&d, Some(1), &[], 60),
            "gate red at Docs checks: GLOSSARY.md is stale: run tools/build-glossary and commit the page. (exit 1)"
        );
        assert_eq!(classify(&d, &[], &[], false), Class::Branch);
        // Two such reds in a row are the same failure.
        assert_eq!(
            crate::repeat::red_signature(&red_text(&d, Some(1), &[], 60)),
            crate::repeat::red_signature(&red_text(
                &diagnose_text(STALE, None, WT),
                Some(1),
                &[],
                60
            ))
        );
    }

    #[test]
    fn success_lines_and_zero_counts_are_not_errors_but_real_ones_are() {
        // A compiler error that says "passed" is still an error.
        assert!(is_error(
            "x.cs(3,1): error CS1503: argument passed by reference"
        ));
        assert!(!success(
            "x.cs(3,1): error CS1503: argument passed by reference"
        ));
        assert!(!is_error("    0 Error(s)"));
        assert!(!is_error("Build: 0 errors, 0 warnings"));
        assert!(is_error("Build: 10 errors"));
        assert!(is_error("Tests: 3 passed, 1 failed"));
        assert!(!is_error("Tests: 3 passed, 0 failed"));
        assert!(!success("Tests: 3 passed, 1 failed"));
        assert!(success(
            "Glossary self-test passed: 21 cases (every planted violation behaved)."
        ));
        assert!(success(
            "Clean tree: ok (the steps left git status as they found it)"
        ));
        assert!(success("  ok   clean copy (green)"));
        assert!(!success("Token: okay-ish"));
        assert!(exit_only("checker: exit 1"));
        assert!(exit_only("  FAIL   Lint (0:01, exit 2)"));
        assert!(!exit_only("no such test: Cart.Group"));
    }

    #[test]
    fn a_block_header_alone_names_the_step_and_the_machine_still_counts() {
        let log = "=== Lint: FAIL ===\nchecking 40 files\nREADME.md: line too long\n";
        let d = diagnose_text(log, None, WT);
        assert_eq!(d.step.as_deref(), Some("Lint"));
        assert_eq!(d.errors[0], "README.md: line too long");
        // A machine failure early in the block, with a neutral last line,
        // is still the machine's: the first lines stay in the evidence.
        let log = "  FAIL   Test (App) (1:02, exit 1)\n=== Test (App): FAIL ===\n\
                   could not start: connection refused\nretrying\ngiving up after 3 tries\n";
        let d = diagnose_text(log, None, WT);
        assert_eq!(d.errors[0], "giving up after 3 tries");
        assert!(matches!(
            classify(&d, &[], &[], false),
            Class::Environment(_)
        ));
        // A step named by its FAIL line with no block of its own keeps the
        // log's first lines, as before.
        let d = diagnose_text("  FAIL   Build (0:20, exit 1)\nsomething broke\n", None, WT);
        assert_eq!(d.errors[0], "FAIL   Build (0:20, exit 1)");
    }
}
