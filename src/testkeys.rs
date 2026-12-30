//! Test keys as a project's gate writes them (design §3). The format of a
//! key belongs to each project's gate; aiq only compares what a criterion
//! cites with the gate's passed list, by rules that hold for any naming:
//! letters and digits, `.` between a class and its test, and words.
//!
//! - [`close`]: the passed tests a key names once separators and case are
//!   set aside (`A-b-c` and `A-b.c`; `a b c` and `X.a-b-c`). Exactly one,
//!   and aiq re-points the key itself, with no model.
//! - [`near`]: the passed tests a key may have meant (a close name, a class
//!   it starts, the same test under another class, most words in common),
//!   shown to the evidence job and to the builder as candidates.
//! - [`spaced`]: `test:` followed by bare words, a key with spaces in it
//!   (criterion text, not a key), refused at submit.

use crate::proof::{self, TestMatch};
use serde_json::Value;

/// Letters and digits only, lower case.
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// A name and each part of it after a `.`.
fn tails(s: &str) -> Vec<&str> {
    let mut v = vec![s];
    v.extend(
        s.char_indices()
            .filter(|(_, c)| *c == '.')
            .map(|(i, _)| &s[i + 1..]),
    );
    v
}

/// The words of a name: split at anything not a letter or digit and where
/// a lower-case letter or digit meets an upper-case one.
fn words(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.sort();
    out.dedup();
    out
}

fn push(out: &mut Vec<String>, name: &str) {
    if !name.is_empty() && !out.iter().any(|o| o == name) {
        out.push(name.to_string());
    }
}

/// The passed tests `key` names when separators and case are set aside:
/// its letters and digits are those of a passed name, or of the part of one
/// after a `.` (a class in front), or a part of the key after a `.` is a
/// passed name (more namespace). Each test once, without a row's arguments;
/// a key that has some names only the row with the same ones, where the
/// passed names have rows.
pub fn close(key: &str, passed: &[String]) -> Vec<String> {
    let same = spelt_alike(key, passed);
    let by_row = proof::row(key).is_some() && same.iter().any(|p| proof::row(p).is_some());
    let mut out = Vec::new();
    for p in same {
        if !by_row {
            push(&mut out, proof::method(p));
        } else if proof::row(p) == proof::row(key) {
            push(&mut out, p);
        }
    }
    out
}

/// The passed names, rows and all, whose test is spelt like `key`'s.
fn spelt_alike<'a>(key: &str, passed: &'a [String]) -> Vec<&'a str> {
    let k = proof::method(key);
    let ks = squash(k);
    if ks.is_empty() {
        return Vec::new();
    }
    let ktails: Vec<String> = tails(k).into_iter().map(squash).collect();
    passed
        .iter()
        .map(String::as_str)
        .filter(|p| {
            let m = proof::method(p);
            let ms = squash(m);
            !ms.is_empty()
                && (tails(m).into_iter().any(|t| squash(t) == ks) || ktails.contains(&ms))
        })
        .collect()
}

/// The class (or namespace) part of a passed name: all before its last `.`.
fn class_of(name: &str) -> Option<&str> {
    proof::method(name)
        .rsplit_once('.')
        .map(|(c, _)| c)
        .filter(|c| !c.is_empty())
}

/// Up to `max` passed tests (or classes) `key` may have meant, best first:
/// close names; a class whose name the key starts; the same test under
/// another class; then names sharing at least half their words with it.
pub fn near(key: &str, passed: &[String], max: usize) -> Vec<String> {
    let mut out = close(key, passed);
    if out.is_empty() {
        // The rows of the test it names, when it names none of them.
        for p in spelt_alike(key, passed) {
            push(&mut out, p);
        }
    }
    let k = proof::method(key);
    let ks = squash(k);
    if ks.is_empty() {
        return Vec::new();
    }
    for p in passed {
        if let Some(c) = class_of(p)
            && squash(c).starts_with(&ks)
        {
            push(&mut out, c);
        }
    }
    let last = |s: &str| -> String { squash(s.rsplit('.').next().unwrap_or(s)) };
    let kl = last(k);
    for p in passed {
        if !kl.is_empty() && last(proof::method(p)) == kl {
            push(&mut out, proof::method(p));
        }
    }
    let kw = words(k);
    let mut scored: Vec<(usize, &str)> = passed
        .iter()
        .filter_map(|p| {
            let m = proof::method(p);
            let pw = words(m);
            let common = kw.iter().filter(|w| pw.contains(w)).count();
            let all = kw.len() + pw.len() - common;
            (all > 0 && common * 2 >= all).then_some((common * 1000 / all, m))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    for (_, m) in scored {
        push(&mut out, m);
    }
    out.truncate(max);
    out
}

/// `test:` keys followed by bare words in one evidence text (`test:a green
/// gate`): each as `(start, end, phrase)`, the byte span from `test:` to its
/// last word and the words after `test:`, joined by single spaces.
pub fn spaced(evidence: &str) -> Vec<(usize, usize, String)> {
    let at = |t: &str| t.as_ptr() as usize - evidence.as_ptr() as usize;
    let toks: Vec<&str> = proof::tokens(evidence).collect();
    // Only blanks between two tokens: a `,` or `;` ends the phrase, and a
    // parenthesis cut off its key has nothing between them.
    let follows = |j: usize| {
        let gap = &evidence[at(toks[j - 1]) + toks[j - 1].len()..at(toks[j])];
        !gap.is_empty() && gap.trim().is_empty()
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let Some(head) = toks[i].strip_prefix("test:") else {
            i += 1;
            continue;
        };
        let mut j = i + 1;
        while j < toks.len() && follows(j) && !toks[j].contains(':') {
            j += 1;
        }
        if j > i + 1 && !head.is_empty() {
            let last = toks[j - 1];
            out.push((
                at(toks[i]),
                at(last) + last.len(),
                toks[i + 1..j]
                    .iter()
                    .fold(head.to_string(), |acc, w| format!("{acc} {w}")),
            ));
        }
        i = j;
    }
    out
}

/// Why a criterion's evidence is not shaped as keys, or `None`: a `test:`
/// key with spaces in it is criterion text, not a key.
pub fn shape_refusal(criteria: &[Value]) -> Option<String> {
    let bad: Vec<String> = criteria
        .iter()
        .flat_map(|c| {
            spaced(c["evidence"].as_str().unwrap_or(""))
                .into_iter()
                .map(move |(_, _, p)| format!("criterion {}: `test:{p}`", c["n"]))
        })
        .collect();
    (!bad.is_empty()).then(|| {
        format!(
            "a test key has no spaces; these cite text, not a test: {}. Cite each test \
             exactly as the gate names it",
            bad.join("; ")
        )
    })
}

/// A `test:` key that does not hold against a gate's passed tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unheld {
    pub n: String,
    pub key: String,
    pub why: String,
    pub near: Vec<String>,
}

impl Unheld {
    pub fn text(&self) -> String {
        format!("criterion {}: {}", self.n, self.why)
    }
}

/// One criterion's evidence read against a gate's passed tests: the
/// evidence with every key aiq could re-point itself (exactly one close
/// passed name) re-pointed, what it re-pointed, and the keys that do not
/// hold.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resolved {
    pub evidence: String,
    pub repointed: Vec<(String, String)>,
    pub unheld: Vec<Unheld>,
}

fn why_missing(key: &str, near: &[String]) -> String {
    if near.is_empty() {
        format!("test {key} did not pass in this gate, and no passed test is named like it")
    } else {
        format!(
            "test {key} did not pass in this gate; the passed tests named like it: {}",
            near.join(", ")
        )
    }
}

/// Reads one criterion (`n`, its evidence) against `passed`.
pub fn resolve(n: &str, evidence: &str, passed: &[String]) -> Resolved {
    let at = |t: &str| t.as_ptr() as usize - evidence.as_ptr() as usize;
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut r = Resolved::default();
    let spaced = spaced(evidence);
    let mut unheld = |key: &str, why: String, near: Vec<String>| {
        r.unheld.push(Unheld {
            n: n.to_string(),
            key: key.to_string(),
            why,
            near,
        })
    };
    for (start, end, phrase) in &spaced {
        let hits = close(phrase, passed);
        if let [one] = hits.as_slice() {
            edits.push((*start, *end, format!("test:{one}")));
            continue;
        }
        let near = near(phrase, passed, 5);
        unheld(
            phrase,
            format!(
                "`test:{phrase}` has spaces in it, so it is not one test's name; {}",
                if near.is_empty() {
                    "no passed test is named like it".to_string()
                } else {
                    format!("the passed tests named like it: {}", near.join(", "))
                }
            ),
            near,
        );
    }
    for k in proof::keys(evidence, "test") {
        let start = at(k) - "test:".len();
        if spaced.iter().any(|(s, _, _)| *s == start) {
            continue;
        }
        match proof::test_match(k, passed) {
            TestMatch::Passed(_) => {}
            TestMatch::Ambiguous(_) => {
                let near = near(k, passed, 5);
                unheld(k, proof::test_refusal(k, passed).unwrap_or_default(), near);
            }
            TestMatch::Missing => {
                let hits = close(k, passed);
                if let [one] = hits.as_slice() {
                    edits.push((start, at(k) + k.len(), format!("test:{one}")));
                } else {
                    let near = near(k, passed, 5);
                    unheld(k, why_missing(k, &near), near);
                }
            }
        }
    }
    edits.sort_by_key(|e| e.0);
    let mut out = evidence.to_string();
    for (s, e, to) in edits.iter().rev() {
        r.repointed.push((evidence[*s..*e].to_string(), to.clone()));
        out.replace_range(*s..*e, to);
    }
    r.repointed.reverse();
    r.evidence = out;
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    // The names below are the shapes a tenant's gate wrote on
    // 2026-12-02 (OPS-100-68, -69, -76, -77); the rules know none of them.
    fn gate() -> Vec<String> {
        names(&[
            "CheckoutComponent-resume-flow.badges-the-active-server",
            "CheckoutComponent-resume-flow.backToBrowse-clears-the-selection",
            "AgentSelfTest.a-green-gate-in-a-worktree-copies-the-checkout-s-files",
            "AgentSelfTest.AGENTS-md-ladder-four-lanes-in-order",
            "PriceRulesDoorTests.TheDiscountApplies",
            "PriceRulesDoorTests.TheOwnerSetsPrices",
            "A.Twin",
            "B.Twin",
            "Totals.Sum(1,\"a\")",
        ])
    }

    #[test]
    fn a_key_with_other_separators_is_the_one_passed_test_it_spells() {
        // OPS-100-69: `-` where the gate wrote `.`.
        assert_eq!(
            close(
                "CheckoutComponent-resume-flow-badges-the-active-server",
                &gate()
            ),
            names(&["CheckoutComponent-resume-flow.badges-the-active-server"])
        );
        // OPS-100-76: the self-test's text with spaces, under its class.
        assert_eq!(
            close(
                "a green gate in a worktree copies the checkout's files",
                &gate()
            ),
            names(&["AgentSelfTest.a-green-gate-in-a-worktree-copies-the-checkout-s-files"])
        );
        assert_eq!(close("Ns.Totals.Sum", &gate()), names(&["Totals.Sum"]));
        // Only whole parts after a `.` count, and a fragment is not a name.
        assert!(close("the-active-server", &gate()).is_empty());
        assert!(close("PriceRules", &gate()).is_empty());
        assert_eq!(close("Twin", &gate()), names(&["A.Twin", "B.Twin"]));
        assert!(close("", &gate()).is_empty());
    }

    #[test]
    fn near_names_a_class_a_moved_test_and_a_renamed_one() {
        // OPS-100-68: a class fragment.
        assert_eq!(
            near("PriceRules", &gate(), 5),
            names(&["PriceRulesDoorTests"])
        );
        // OPS-100-77: a retired class and a reworded test.
        assert_eq!(
            near(
                "TaskSelfTest.AGENTS-md-ladder-six-lanes-in-order",
                &gate(),
                5
            ),
            names(&["AgentSelfTest.AGENTS-md-ladder-four-lanes-in-order"])
        );
        assert_eq!(near("Other.Twin", &gate(), 5), names(&["A.Twin", "B.Twin"]));
        assert!(near("Never.Ran", &gate(), 5).is_empty());
        assert_eq!(near("Twin", &gate(), 1).len(), 1);
    }

    #[test]
    fn spaced_keys_are_criterion_text() {
        let ev = "test:A.b, test:a green gate in a worktree; commit:abc";
        let s = spaced(ev);
        assert_eq!(s.len(), 1);
        assert_eq!(&ev[s[0].0..s[0].1], "test:a green gate in a worktree");
        assert_eq!(s[0].2, "a green gate in a worktree");
        assert!(spaced("test:A test:B commit:c").is_empty());
        assert!(spaced("test:A.Sum(1, \"a b\"), test:B.Sum(1, 2").is_empty());
        let crit = [
            serde_json::json!({"n": 2, "evidence": "test:a green gate"}),
            serde_json::json!({"n": 3, "evidence": "test:A.b"}),
        ];
        let why = shape_refusal(&crit).unwrap();
        assert!(why.contains("criterion 2: `test:a green gate`"), "{why}");
        assert_eq!(shape_refusal(&crit[1..]), None);
    }

    #[test]
    fn resolve_repoints_one_close_name_and_lists_candidates_otherwise() {
        let r = resolve(
            "1",
            "test:CheckoutComponent-resume-flow-badges-the-active-server, test:Totals.Sum",
            &gate(),
        );
        assert_eq!(
            r.evidence,
            "test:CheckoutComponent-resume-flow.badges-the-active-server, test:Totals.Sum"
        );
        assert_eq!(r.repointed.len(), 1);
        assert!(r.unheld.is_empty());
        let r = resolve(
            "2",
            "test:a green gate in a worktree copies the checkout's files",
            &gate(),
        );
        assert_eq!(
            r.evidence,
            "test:AgentSelfTest.a-green-gate-in-a-worktree-copies-the-checkout-s-files"
        );
        // Two close names: never picked silently.
        let r = resolve("3", "test:Twin", &gate());
        assert_eq!(r.evidence, "test:Twin");
        assert_eq!(r.unheld[0].near, names(&["A.Twin", "B.Twin"]));
        assert!(
            r.unheld[0]
                .text()
                .starts_with("criterion 3: test Twin is ambiguous")
        );
        let r = resolve("4", "test:PriceRules", &gate());
        assert!(
            r.unheld[0]
                .why
                .contains("named like it: PriceRulesDoorTests"),
            "{:?}",
            r.unheld
        );
        let r = resolve("5", "test:Never.Ran", &gate());
        assert!(r.unheld[0].why.contains("no passed test is named like it"));
    }
}
