//! The rules an integration reads from ait, kept as pure functions so they
//! can be tested without ait: who submitted what, whether the criteria
//! prove the issue, the evidence keys, the merge's proof text, and the
//! rework counting (the same text formats today's scripts write, so their
//! notes still count).

mod split;

pub use split::{cited_env, cited_tests, keys, method, row, tokens};

use serde_json::Value;

/// The commit the submitting session recorded (`submitted <sha>`, written
/// by the claim generation that submitted) and that session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submitted {
    pub sha: String,
    pub session: String,
    /// The claim it was made under, and its note's id in ait: the same
    /// commit submitted twice is two submissions.
    pub generation: i64,
    pub note: i64,
}

/// The commit a `submitted <sha>` note names; any other note is not one.
pub fn submission(note: &str) -> Option<&str> {
    let sha = note.strip_prefix("submitted ")?;
    let hex = sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (hex && (40..=64).contains(&sha.len())).then_some(sha)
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
            Some(Submitted {
                sha: submission(n["body"].as_str()?)?.to_string(),
                session: n["session"].as_str().unwrap_or("").to_string(),
                generation,
                note: n["id"].as_i64().unwrap_or(0),
            })
        })
        .next_back()
}

/// How one `test:` key reads against the tests a gate passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestMatch {
    /// It names exactly one passed test (the name as the gate wrote it,
    /// without a parameterised row's arguments).
    Passed(String),
    /// It names more than one passed test; each is listed.
    Ambiguous(Vec<String>),
    Missing,
}

/// `long` is `short` or ends with `.short` (a class or namespace in front).
fn dotted_tail(long: &str, short: &str) -> bool {
    long == short
        || (long.len() > short.len()
            && long.ends_with(short)
            && long.as_bytes()[long.len() - short.len() - 1] == b'.')
}

/// Does a cited test (`test:<key>`) name a test this gate passed? An exact
/// name always does. Otherwise the key and each passed name are compared
/// without a parameterised row's arguments, and one may carry more of the
/// class path than the other: `X`, `C.X` and `Ns.C.X` all name `C.X`, and
/// every row `C.X(1,"a")` of it. A key that names tests of two different
/// classes is ambiguous, not passed. A key that names no test but is the
/// class (or namespace) of passed tests (`C` for `C.X`) holds as that class.
/// A key with arguments is one row: where the gate names that test's rows,
/// only the same arguments hold.
pub fn test_match(key: &str, passed: &[String]) -> TestMatch {
    if let Some(p) = passed.iter().find(|p| p.as_str() == key) {
        return TestMatch::Passed(p.clone());
    }
    let k = method(key);
    if k.is_empty() {
        return TestMatch::Missing;
    }
    let same: Vec<&String> = passed
        .iter()
        .filter(|p| {
            let m = method(p);
            !m.is_empty() && (dotted_tail(m, k) || dotted_tail(k, m))
        })
        .collect();
    let by_row = row(key).is_some() && same.iter().any(|p| row(p).is_some());
    let mut hits: Vec<String> = Vec::new();
    for p in same {
        let name = if by_row { p.as_str() } else { method(p) };
        if (!by_row || row(p) == row(key)) && !hits.iter().any(|h| h == name) {
            hits.push(name.to_string());
        }
    }
    match hits.len() {
        // A class (or namespace) key stands for its tests: it holds when
        // the gate passed at least one under it (a green gate failed none).
        0 if passed.iter().any(|p| {
            method(p)
                .strip_prefix(k)
                .is_some_and(|rest| rest.starts_with('.'))
        }) =>
        {
            TestMatch::Passed(k.to_string())
        }
        0 => TestMatch::Missing,
        1 => TestMatch::Passed(hits.remove(0)),
        _ => TestMatch::Ambiguous(hits),
    }
}

/// Why a cited test does not hold against a gate's passed tests, or `None`.
pub fn test_refusal(key: &str, passed: &[String]) -> Option<String> {
    match test_match(key, passed) {
        TestMatch::Passed(_) => None,
        TestMatch::Missing => Some(format!("test {key} did not pass in this gate")),
        TestMatch::Ambiguous(names) => {
            let shown: Vec<&str> = names.iter().take(5).map(String::as_str).collect();
            Some(format!(
                "test {key} is ambiguous: it names {} passed tests ({}{}); cite one by its full name",
                names.len(),
                shown.join(", "),
                if names.len() > shown.len() {
                    ", ..."
                } else {
                    ""
                }
            ))
        }
    }
}

/// The same evidence, read as its keys: two texts that differ only in
/// spacing or separators are the same.
pub fn same_evidence(a: &str, b: &str) -> bool {
    tokens(a).eq(tokens(b))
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
    crate::proofkinds::refusal(criteria)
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

/// Does this note start afresh (the owner answered, sent it back or had it
/// gated again)? Refusals before it do not count any more. An answer aiq's
/// triage or a planning job gave (`... (triage job <n> ...)`, `... (frame
/// job <n>)`) starts nothing afresh.
fn owner_reset(body: &str) -> bool {
    (body.starts_with("answer: ")
        && !body.contains(crate::triage::MARK)
        && !body.contains("(frame job "))
        || body.starts_with("owner: send back: ")
        || body.starts_with("owner: gate again")
}

/// The refusals that count towards the owner: those since the owner last
/// answered, sent the issue back or had it gated again, evidence notes
/// and refusals over an issue it is built on left out. Each is its cause and its note's text.
pub fn counted(notes: &[Value]) -> Vec<(String, &str)> {
    let bodies: Vec<&str> = notes
        .iter()
        .filter(|n| n["kind"] == "note")
        .filter_map(|n| n["body"].as_str())
        .collect();
    let from = bodies
        .iter()
        .rposition(|b| owner_reset(b))
        .map_or(0, |i| i + 1);
    bodies[from..]
        .iter()
        .filter_map(|b| refusal_cause(b).map(|c| (c, *b)))
        .filter(|(c, _)| c != "evidence" && c != "stack")
        .collect()
}

/// Where a refused issue goes: `blocked` on the `same`-th refusal for the
/// same cause or the `total`-th in all (evidence notes not counted), else
/// `ready`. `notes` are the issue's notes before this refusal, `reason` is
/// this refusal's text. Only refusals since the owner last answered count.
/// A red gate counts as "the same" only when it is the same failure
/// ([`crate::repeat::same_red`]): a size gate and then a compile error are two different
/// things for the builder to fix, not a loop. `tests` gives a red's
/// failing tests from its text.
pub fn rework_state(
    notes: &[Value],
    cause: &str,
    reason: &str,
    tests: &dyn Fn(&str) -> Vec<String>,
    same: usize,
    total: usize,
) -> (&'static str, bool) {
    let before = counted(notes);
    let now = if cause == "gate-red" {
        tests(reason)
    } else {
        Vec::new()
    };
    let same_before = before
        .iter()
        .filter(|(c, b)| {
            c == cause
                && (cause != "gate-red" || {
                    let m = crate::repeat::refusal_msg(b);
                    crate::repeat::same_red(reason, &now, m, &tests(m))
                })
        })
        .count();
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
            {"id": 7, "kind": "note", "generation": 2, "session": "w", "body": format!("submitted {sha}")},
            {"kind": "note", "generation": 1, "session": "x", "body": format!("submitted {}", "b".repeat(40))},
            {"kind": "note", "generation": null, "session": "y", "body": format!("submitted {}", "c".repeat(40))},
        ]});
        assert_eq!(
            submitted(&s),
            Some(Submitted {
                sha,
                session: "w".into(),
                generation: 2,
                note: 7,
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
        // Proof that is not a test now holds (commit:, file:, review:);
        // words that name no kind of proof still do not.
        assert_eq!(criteria_refusal(&[c(true, "commit:abc")]), None);
        assert!(
            criteria_refusal(&[c(true, "looked at it")])
                .unwrap()
                .contains("names no proof")
        );
        assert_eq!(criteria_refusal(&[c(true, "test:x")]), None);
    }

    #[test]
    fn a_cited_test_matches_its_passed_name() {
        // APP-7-05: the gate writes class-qualified names, the criteria
        // cite the bare method.
        let passed: Vec<String> = [
            "CartTotalsTests.AnEmptyCart_CostsNothing",
            "Totals.Sum(1,\"a, b\",Fail)",
            "Totals.Sum(2,\"c\",Pass)",
            "A.Twin",
            "B.Twin",
            "Short",
        ]
        .map(String::from)
        .to_vec();
        let ok = |k: &str, full: &str| {
            assert_eq!(
                test_match(k, &passed),
                TestMatch::Passed(full.into()),
                "{k}"
            );
            assert_eq!(test_refusal(k, &passed), None, "{k}");
        };
        ok(
            "AnEmptyCart_CostsNothing",
            "CartTotalsTests.AnEmptyCart_CostsNothing",
        );
        ok(
            "CartTotalsTests.AnEmptyCart_CostsNothing",
            "CartTotalsTests.AnEmptyCart_CostsNothing",
        );
        ok(
            "Demo.Tests.CartTotalsTests.AnEmptyCart_CostsNothing",
            "CartTotalsTests.AnEmptyCart_CostsNothing",
        );
        // Every row of a parameterised test is that test.
        ok("Sum", "Totals.Sum");
        ok("Totals.Sum", "Totals.Sum");
        ok("Totals.Sum(2,\"c\",Pass)", "Totals.Sum(2,\"c\",Pass)");
        // A cited row is that row, never another one of the same test.
        ok("Ns.Totals.Sum(2,\"c\",Pass)", "Totals.Sum(2,\"c\",Pass)");
        assert_eq!(test_match("Totals.Sum(3)", &passed), TestMatch::Missing);
        ok("Short(1)", "Short");
        ok("Ns.Short", "Short");
        // A whole class holds as a class (OPS-100-68); a fragment does not.
        ok("CartTotalsTests", "CartTotalsTests");
        ok("Totals", "Totals");
        assert_eq!(test_match("CartTotals", &passed), TestMatch::Missing);
        // Only whole name parts count.
        assert_eq!(test_match("CostsNothing", &passed), TestMatch::Missing);
        assert_eq!(test_match("Other.Sum", &passed), TestMatch::Missing);
        assert!(
            test_refusal("Never.Ran", &passed)
                .unwrap()
                .contains("did not pass")
        );
        assert_eq!(
            test_match("Twin", &passed),
            TestMatch::Ambiguous(vec!["A.Twin".into(), "B.Twin".into()])
        );
        let why = test_refusal("Twin", &passed).unwrap();
        assert!(
            why.contains("ambiguous") && why.contains("A.Twin, B.Twin"),
            "{why}"
        );
        assert_eq!(test_match("", &passed), TestMatch::Missing);
    }

    #[test]
    fn same_evidence_ignores_spacing() {
        assert!(same_evidence("test:A, test:B", "test:A test:B"));
        assert!(!same_evidence("test:A", "test:C.A"));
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
        assert_eq!(
            rework_state(
                &[],
                "gate-red",
                "gate red (exit 1)",
                &crate::repeat::red_tests,
                2,
                3
            ),
            ("ready", false)
        );
        assert_eq!(
            rework_state(
                &[n("finish refused [gate-red]: x")],
                "gate-red",
                "gate red (exit 1)",
                &crate::repeat::red_tests,
                2,
                3
            ),
            ("blocked", true)
        );
        assert_eq!(
            rework_state(
                &[n("finish refused [gate-red]: x")],
                "conflict",
                "c",
                &crate::repeat::red_tests,
                2,
                3
            ),
            ("ready", false)
        );
        let two = [
            n("finish refused [gate-red]: x"),
            n("finish refused [conflict]: y"),
        ];
        assert_eq!(
            rework_state(&two, "other", "o", &crate::repeat::red_tests, 2, 3),
            ("blocked", false)
        );
        let ev = [
            n("finish refused: the evidence does not hold"),
            n("finish refused [conflict]: y"),
        ];
        assert_eq!(
            rework_state(
                &ev,
                "gate-red",
                "gate red (exit 1)",
                &crate::repeat::red_tests,
                2,
                3
            ),
            ("ready", false)
        );
    }

    #[test]
    fn only_the_same_red_since_the_owner_answered_goes_to_the_owner() {
        let n = |b: &str| json!({"kind": "note", "body": b});
        let size = "finish refused [gate-red]: gate red at Size gate: SIZE GATE: grew: a.spec.ts 2469 lines (allowed 2459) (exit 1); main is unchanged; the gate's log is x";
        let build = "gate red at Build (Release): src/F.cs(62,21): error CS1503: Argument 5 (exit 1); main is unchanged";
        // OPS-100-68: an old red with no step (the gate's own ait check),
        // then a size gate: two different things, so rework.
        let old = [n(
            "finish refused [gate-red]: gate red (exit 1); main is unchanged",
        )];
        assert_eq!(
            rework_state(
                &old,
                "gate-red",
                &size[27..],
                &crate::repeat::red_tests,
                2,
                3
            ),
            ("ready", false)
        );
        // The same size gate again: the owner.
        assert_eq!(
            rework_state(
                &[n(size)],
                "gate-red",
                &size[27..].replace("2469", "2471"),
                &crate::repeat::red_tests,
                2,
                3
            ),
            ("blocked", true)
        );
        // APP-6-10: three review refusals, the owner answered, then a
        // compile error: rework, not the owner.
        let core = [
            n("finish refused [review]: a"),
            n("finish refused [review]: b"),
            n("finish refused [review]: c"),
            n("answer: Rework all four review findings"),
        ];
        assert_eq!(
            rework_state(&core, "gate-red", build, &crate::repeat::red_tests, 2, 3),
            ("ready", false)
        );
        assert_eq!(
            rework_state(
                &core[..3],
                "gate-red",
                build,
                &crate::repeat::red_tests,
                2,
                3
            ),
            ("blocked", false)
        );
        assert_eq!(
            crate::repeat::red_signature(build),
            crate::repeat::red_signature(&build.replace("(62,21)", "(64,21)"))
        );
    }
}
