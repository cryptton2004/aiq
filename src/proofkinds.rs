//! Proof that is not a test (a project's first non-test issues, 2026-12-04:
//! a lint check that already held and a docs change could never finish,
//! because aiq refused any issue with no `test:` key).
//!
//! A criterion's evidence may name, beside `test:<key>` and `commit:<sha>`:
//! - `file:<path>`: the task's own change adds or edits that path (no
//!   spaces in the path: evidence is split at spaces);
//! - `review:` (optionally `review:<words>`): the blind reviewer checks the
//!   criterion against the diff;
//! - `check:<name>`: the project's check `check.<name>` passes on the
//!   change (`crate::checks`).
//!
//! An issue with at least one `test:` key is read as before. One with none
//! needs a known kind on every criterion; then its review is never skipped,
//! and a `review:` proof changed after its review holds the issue.

use crate::config::Repo;
use crate::error::Result;
use crate::{db, git, proof};
use serde_json::Value;

/// The kinds of proof a criterion may name.
pub const KINDS: [&str; 5] = ["test", "commit", "file", "review", "check"];

/// Does `evidence` hold a `<kind>:` token (a bare `review:` counts)?
pub fn has_kind(evidence: &str, kind: &str) -> bool {
    let p = format!("{kind}:");
    evidence
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .any(|t| t.starts_with(p.as_str()) && (kind == "review" || t.len() > p.len()))
}

fn evidence(c: &Value) -> &str {
    c["evidence"].as_str().unwrap_or("")
}

/// Why criteria that cite no test do not prove the issue, or `None` (also
/// `None` when a test is cited: those are read by the older rules).
pub fn refusal(criteria: &[Value]) -> Option<String> {
    if !proof::cited_tests(criteria).is_empty() {
        return None;
    }
    let bare: Vec<String> = criteria
        .iter()
        .filter(|c| !KINDS.iter().any(|k| has_kind(evidence(c), k)))
        .map(|c| c["n"].to_string())
        .collect();
    (!bare.is_empty()).then(|| {
        format!(
            "criterion {} names no proof (test:, file:, commit:, check: or review:)",
            bare.join(", ")
        )
    })
}

/// Does the issue rest on review alone for some criterion (no test cited,
/// and a `review:` proof)? Such a review is never skipped.
pub fn needs_review(criteria: &[Value]) -> bool {
    proof::cited_tests(criteria).is_empty()
        && criteria.iter().any(|c| has_kind(evidence(c), "review"))
}

/// The criteria the reviewer proves: `review:` or `file:` with no `test:`,
/// as `(n, text, evidence)`.
pub fn reviewed(criteria: &[Value]) -> Vec<(String, String, String)> {
    criteria
        .iter()
        .filter(|c| {
            let e = evidence(c);
            !has_kind(e, "test") && (has_kind(e, "review") || has_kind(e, "file"))
        })
        .map(|c| {
            (
                c["n"].to_string(),
                c["text"].as_str().unwrap_or("").to_string(),
                evidence(c).to_string(),
            )
        })
        .collect()
}

fn print(criteria: &[Value]) -> String {
    reviewed(criteria)
        .iter()
        .map(|(n, _, e)| format!("{n}={}", e.trim()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn kv_key(id: &str) -> String {
    format!("review-proof:{id}")
}

/// Records the reviewed criteria as the review brief shows them.
pub fn remember(repo: &Repo, id: &str, criteria: &[Value]) -> Result<()> {
    let c = db::open()?;
    db::kv_set(&c, &repo.project, &kv_key(id), &print(criteria))
}

/// Why the reviewed proof changed since the review read it, or `None`.
/// Nothing recorded (a review from before this rule) is not a change.
pub fn changed_since_review(repo: &Repo, id: &str, criteria: &[Value]) -> Result<Option<String>> {
    let c = db::open()?;
    let Some(was) = db::kv_get(&c, &repo.project, &kv_key(id))? else {
        return Ok(None);
    };
    let now = print(criteria);
    if was == now {
        return Ok(None);
    }
    let old: Vec<&str> = was.lines().collect();
    let moved: Vec<String> = now
        .lines()
        .filter(|l| !old.contains(l))
        .filter_map(|l| l.split_once('=').map(|(n, _)| n.to_string()))
        .collect();
    let which = if moved.is_empty() {
        "a reviewed criterion".to_string()
    } else {
        format!("criterion {}", moved.join(", "))
    };
    Ok(Some(format!(
        "{which}'s review proof changed after its review; NEXT: resubmit it for review"
    )))
}

/// Is `now` the reviewed proof `was` with only lines taken away (criteria
/// moved onto a test the gate checks)? Nothing taken away is not narrowed.
fn narrowed(was: &str, now: &str) -> bool {
    let old: Vec<&str> = was.lines().collect();
    was != now && now.lines().all(|l| old.contains(&l))
}

/// After aiq's own evidence job re-pointed the keys of the commit the
/// review read: the review still stands when its proof is as the review
/// left it (`before`, read before the job wrote) and the only change is
/// that criteria the job itself moved onto a `test:` key (`wrote`) left
/// the reviewed list, their texts unchanged (`after`, read after it
/// wrote). Then the new list is recorded as the reviewed one. Anything
/// else (a proof edited by someone else, a criterion moved onto a commit,
/// a proof the reviewer never saw) changes nothing here: the issue is held
/// as before. Returns whether it kept the review.
pub fn keep_narrowed(
    repo: &Repo,
    id: &str,
    before: &[Value],
    wrote: &[(u64, String)],
    after: &[Value],
) -> Result<bool> {
    let c = db::open()?;
    let Some(was) = db::kv_get(&c, &repo.project, &kv_key(id))? else {
        return Ok(false);
    };
    let now = print(after);
    if was != print(before) || !narrowed(&was, &now) || !moved_to_tests(before, wrote, after) {
        return Ok(false);
    }
    db::kv_set(&c, &repo.project, &kv_key(id), &now)?;
    Ok(true)
}

/// Did every criterion that left the reviewed list leave it because the
/// job wrote it a `test:` key, its text unchanged?
fn moved_to_tests(before: &[Value], wrote: &[(u64, String)], after: &[Value]) -> bool {
    let now: Vec<String> = reviewed(after).into_iter().map(|(n, _, _)| n).collect();
    reviewed(before)
        .iter()
        .filter(|(n, _, _)| !now.contains(n))
        .all(|(n, text, _)| {
            let Some(a) = after
                .iter()
                .find(|c| c["n"].to_string().as_str() == n.as_str())
            else {
                return false;
            };
            let ev = evidence(a);
            a["text"].as_str().unwrap_or("") == text
                && has_kind(ev, "test")
                && wrote
                    .iter()
                    .any(|(w, e)| w.to_string() == *n && e.trim() == ev.trim())
        })
}

/// `file:` keys the task's own change does not add or edit, as reasons.
pub fn bad_file_keys(
    repo: &Repo,
    id: &str,
    main: &str,
    tip: &str,
    criteria: &[Value],
) -> Result<Vec<String>> {
    let keys: Vec<(String, String)> = criteria
        .iter()
        .flat_map(|c| {
            proof::keys(evidence(c), "file")
                .into_iter()
                .map(|k| {
                    (
                        c["n"].to_string(),
                        k.trim_start_matches("./").replace('\\', "/"),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let base = git::ok(&repo.root, &["merge-base", main, tip])?;
    let changed: Vec<String> = git::ok(
        &repo.root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "--diff-filter=ACM",
            base.trim(),
            tip,
        ],
    )?
    .lines()
    .map(str::to_string)
    .collect();
    Ok(keys
        .into_iter()
        .filter(|(_, k)| !changed.contains(k))
        .map(|(n, k)| format!("criterion {n}: file {k} is not added or edited by {id}'s branch"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn c(n: i64, e: &str) -> Value {
        json!({"n": n, "text": format!("criterion {n}"), "done": true, "evidence": e})
    }

    #[test]
    fn a_bare_review_counts_and_an_empty_file_does_not() {
        assert!(has_kind("review:", "review"));
        assert!(has_kind("x, review:lint-clean", "review"));
        assert!(!has_kind("file:", "file"));
        assert!(has_kind("file:docs/a.md", "file"));
        assert!(!has_kind("reviewed by hand", "review"));
    }

    #[test]
    fn only_a_proof_that_lost_lines_has_narrowed() {
        let was = print(&[c(1, "file:docs/a.md"), c(2, "review:")]);
        // Criterion 2 moved onto a test: narrowed, the review stands.
        let now = print(&[c(1, "file:docs/a.md"), c(2, "test:A.Works")]);
        assert!(narrowed(&was, &now));
        assert!(narrowed(
            &was,
            &print(&[c(1, "test:A.b"), c(2, "test:A.c")])
        ));
        // Unchanged, or a proof the reviewer never saw: not narrowed.
        assert!(!narrowed(&was, &was));
        let added = print(&[c(1, "file:docs/b.md"), c(2, "test:A.Works")]);
        assert!(!narrowed(&was, &added));
        let more = print(&[c(1, "file:docs/a.md"), c(2, "review:"), c(3, "review:")]);
        assert!(!narrowed(&was, &more));
    }

    #[test]
    fn only_criteria_the_job_moved_onto_a_test_may_leave_the_list() {
        let before = [c(1, "review:"), c(2, "test:Never.Ran")];
        let wrote = [
            (1, "test:A.Works".to_string()),
            (2, "test:A.Works".to_string()),
        ];
        let after = [c(1, "test:A.Works"), c(2, "test:A.Works")];
        assert!(moved_to_tests(&before, &wrote, &after));
        // Moved onto a commit, or by someone other than the job: not kept.
        let commit = [c(1, "commit:abc"), c(2, "test:A.Works")];
        assert!(!moved_to_tests(
            &before,
            &[(1, "commit:abc".into())],
            &commit
        ));
        assert!(!moved_to_tests(&before, &wrote[1..], &after));
        // Its text changed: not kept.
        let mut retext = after.clone();
        retext[0]["text"] = json!("something else");
        assert!(!moved_to_tests(&before, &wrote, &retext));
    }

    #[test]
    fn criteria_without_tests_need_a_kind_each() {
        assert_eq!(refusal(&[c(1, "file:docs/a.md"), c(2, "review:")]), None);
        assert_eq!(
            refusal(&[c(1, "file:docs/a.md"), c(2, "looked at it")]).as_deref(),
            Some("criterion 2 names no proof (test:, file:, commit:, check: or review:)")
        );
        // With a test cited, the older rules read it as before.
        assert_eq!(refusal(&[c(1, "test:A.b"), c(2, "looked at it")]), None);
    }

    #[test]
    fn review_alone_means_the_review_is_never_skipped() {
        assert!(needs_review(&[c(1, "review:")]));
        assert!(!needs_review(&[c(1, "review:"), c(2, "test:A.b")]));
        assert!(!needs_review(&[c(1, "file:a.md")]));
        let r = reviewed(&[
            c(1, "file:a.md"),
            c(2, "test:A.b"),
            c(3, "review: test:A.c"),
        ]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, "1");
    }
}
