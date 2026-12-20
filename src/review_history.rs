//! What a re-review is told about the rounds before it. A review is blind
//! to how the work was built, but not to its own history: without it each
//! round reviewed from scratch and found something new, and one issue took
//! eight builds (2026-12-03). From the second round on, the reviewer sees
//! the findings earlier rounds upheld and what the rework changed since
//! the last reviewed tip, and is asked which of those findings still hold
//! and what the rework broke. Both stay blocking; so do the criteria,
//! tests, wiring and rules checks. Each earlier finding has a stable id
//! (`R<round>.<n>`), and the re-review says of each whether it still holds:
//! only a fail that upholds an earlier finding is a repeat for the owner;
//! new findings go back to the builder.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::git;
use rusqlite::params;
use serde_json::Value;

/// One earlier failed review of an issue: its round, the tip it reviewed
/// and the findings it upheld.
pub struct Round {
    pub n: usize,
    pub tip: String,
    pub findings: Vec<String>,
}

/// The issue's failed reviews, oldest first. A round is a review that
/// failed the change (after any refutation pass), never a retry.
pub fn rounds(repo: &Repo, issue: &str) -> Result<Vec<Round>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT e.data, COALESCE(json_extract(j.data, '$.tip'), '')
             FROM events e LEFT JOIN jobs j ON j.id = json_extract(e.data, '$.job')
             WHERE e.project = ?1 AND e.kind = 'verify' AND e.to_state = 'failed'
             AND json_extract(e.data, '$.parent') = ?2 ORDER BY e.seq",
        )
        .db()?;
    let rows = st
        .query_map(params![repo.project, issue], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows
        .into_iter()
        .enumerate()
        .map(|(i, (data, tip))| {
            let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            Round {
                n: i + 1,
                tip,
                findings: d["findings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f.as_str().map(str::to_string))
                    .collect(),
            }
        })
        .collect())
}

/// The ids of the earlier findings (`R<round>.<n>`) that still hold after
/// a re-review, from its `earlier:` lines: every one it marks `holds`, and
/// every one it does not mark at all.
pub fn held(rounds: &[Round], earlier: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for r in rounds {
        for i in 1..=r.findings.len() {
            let id = format!("R{}.{i}", r.n);
            let said = earlier
                .iter()
                .find(|(e, _)| *e == id)
                .map(|(_, d)| d.as_str());
            if !matches!(said, Some("fixed" | "withdrawn")) {
                out.push(id);
            }
        }
    }
    out
}

/// The words a review refusal ends with when it upholds earlier findings;
/// [`review_state`] reads them.
pub const STILL_HOLD: &str = "earlier findings still hold: ";

/// Where a review refusal sends the issue (`notes` are the issue's notes
/// before it, `reason` its text): `blocked` when it upholds an earlier
/// finding on the `same`-th review refusal, on the `rounds`-th review
/// refusal (`review_rounds`), or on the `total`-th refusal of any cause;
/// else `ready`. Only refusals since the owner last answered count. The
/// second value says whether it is a repeat.
pub fn review_state(
    notes: &[Value],
    reason: &str,
    same: usize,
    total: usize,
    rounds: usize,
) -> (&'static str, bool) {
    let before = crate::proof::counted(notes);
    let reviews = before.iter().filter(|(c, _)| c == "review").count();
    let is_same = reason.contains(STILL_HOLD) && reviews + 1 >= same.max(1);
    let mut blocked = is_same || reviews + 1 >= rounds.max(1) || before.len() + 1 >= total.max(1);
    // Comment-only findings: one more round past `review_rounds`, once per
    // issue (crate::comment_only).
    let mark = crate::comment_only::MARK;
    let had = notes
        .iter()
        .any(|n| n["body"].as_str().is_some_and(|b| b.contains(mark)));
    if blocked && !is_same && before.len() + 1 < total.max(1) && reason.contains(mark) && !had {
        blocked = false;
    }
    (if blocked { "blocked" } else { "ready" }, is_same)
}

/// Whether a review refusal's comment-only words gave it the extra round:
/// it goes back to ready only because of them. Elsewhere they are dropped,
/// so a round that never needed them does not use the extra round up.
pub fn extra_round(
    notes: &[Value],
    reason: &str,
    same: usize,
    total: usize,
    rounds: usize,
) -> bool {
    let mark = crate::comment_only::MARK;
    reason.contains(mark)
        && review_state(notes, reason, same, total, rounds).0 == "ready"
        && review_state(notes, &reason.replace(mark, ""), same, total, rounds).0 == "blocked"
}

/// The brief's section for a re-review of `issue` at `tip`, or nothing on
/// a first review.
pub fn section(repo: &Repo, cfg: &Config, issue: &str, tip: &str) -> Result<String> {
    let rounds = rounds(repo, issue)?;
    let Some(last) = rounds.last() else {
        return Ok(String::new());
    };
    let mut t = format!(
        "\n## Earlier review rounds\n\nThis is review round {} of this issue. Earlier rounds \
         sent it back with these findings:\n\n",
        last.n + 1
    );
    for r in &rounds {
        for (i, f) in r.findings.iter().enumerate() {
            t.push_str(&format!("- R{}.{}: {f}\n", r.n, i + 1));
        }
    }
    let since = if last.tip.is_empty() || last.tip == tip {
        None
    } else {
        git::ok(&repo.root, &["diff", &last.tip, tip])
            .ok()
            .filter(|d| !d.trim().is_empty())
    };
    if let Some(diff) = since {
        let max = cfg.num("review_diff_lines")? as usize;
        let lines: Vec<&str> = diff.lines().collect();
        t.push_str(&format!(
            "\n## What the rework changed\n\n`git diff {} {tip}`, since the tip round {} \
             reviewed:\n\n```diff\n{}\n```\n",
            last.tip,
            last.n,
            lines[..lines.len().min(max)].join("\n")
        ));
        if lines.len() > max {
            t.push_str(&format!(
                "(It is {} lines; the first {max} are shown.)\n",
                lines.len()
            ));
        }
    }
    t.push_str(
        "\n## How to judge a re-review\n\n\
         1. For each earlier finding, decide whether it still holds, and say so on its own line \
         of your verdict: `earlier: <id> | holds`, `earlier: <id> | fixed` or \
         `earlier: <id> | withdrawn` (it was wrong). One that holds is also a `finding:` and fails \
         the change. An earlier finding you give no `earlier:` line counts as still holding.\n\
         2. A problem the rework introduced (in what it changed) fails the change, as does any \
         criterion that does not hold, a weakened test, unwired code or a broken rule.\n\
         3. Anything else you notice in code the rework did not touch, which an earlier round \
         could have raised, does not block, nor does a new point that breaks no criterion, test, \
         wiring or rule (style, naming, a smaller improvement): write each as a `followup:` line, \
         and pass if nothing else fails. The owner decides whether to file them.\n",
    );
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_earlier_finding_holds_unless_the_re_review_clears_it() {
        let rounds = [
            Round {
                n: 1,
                tip: "a".into(),
                findings: vec!["x".into(), "y".into()],
            },
            Round {
                n: 2,
                tip: "b".into(),
                findings: vec!["z".into()],
            },
        ];
        let e = |v: &[(&str, &str)]| -> Vec<(String, String)> {
            v.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        assert_eq!(held(&rounds, &[]), ["R1.1", "R1.2", "R2.1"]);
        let all = e(&[("R1.1", "fixed"), ("R1.2", "withdrawn"), ("R2.1", "fixed")]);
        assert!(held(&rounds, &all).is_empty());
        let one = e(&[("R1.1", "fixed"), ("R1.2", "holds"), ("R2.1", "fixed")]);
        assert_eq!(held(&rounds, &one), ["R1.2"]);
        assert!(held(&[], &[]).is_empty());
    }

    #[test]
    fn a_second_fail_is_a_repeat_only_when_an_earlier_finding_holds() {
        let n = |b: &str| serde_json::json!({"kind": "note", "body": b});
        let one = [n("finish refused [review]: a; findings:\n- x")];
        let new = "b; findings:\n- y";
        let again = format!("b; findings:\n- x; {STILL_HOLD}R1.1");
        assert_eq!(review_state(&one, new, 2, 3, 3), ("ready", false));
        assert_eq!(review_state(&one, &again, 2, 3, 3), ("blocked", true));
        // The rounds cap and the total cap still bound new findings.
        let two = [one[0].clone(), n("finish refused [review]: c")];
        assert_eq!(review_state(&two, new, 2, 9, 3), ("blocked", false));
        assert_eq!(review_state(&two, new, 2, 9, 4), ("ready", false));
        let mixed = [
            one[0].clone(),
            n("finish refused [gate-red]: gate red at x"),
        ];
        assert_eq!(review_state(&mixed, new, 2, 3, 9), ("blocked", false));
        // The owner's answer starts the count afresh.
        let answered = [one[0].clone(), n("answer: fix x like this")];
        assert_eq!(review_state(&answered, &again, 2, 3, 3), ("ready", false));
        // At the default of two rounds, a second fail with only new
        // findings waits for the owner (one issue was refused four times,
        // each round fixing the last and raising new points, 2026-12-13).
        assert_eq!(review_state(&one, new, 2, 3, 2), ("blocked", false));
        // Neither does a planning job's answer to a builder's question.
        let planned = [one[0].clone(), n("answer: blue (frame job 3)")];
        assert_eq!(review_state(&planned, new, 2, 9, 2), ("blocked", false));
        // Triage's answer starts nothing afresh.
        let triaged = [one[0].clone(), n("answer: do x (triage job 7, rule y)")];
        assert_eq!(review_state(&triaged, new, 2, 9, 2), ("blocked", false));
    }

    #[test]
    fn comment_only_words_count_only_on_the_refusal_they_saved() {
        let n = |b: &str| serde_json::json!({"kind": "note", "body": b});
        let mark = crate::comment_only::MARK;
        let first = format!("a; findings:\n- comment{mark}");
        // A first refusal goes back to ready anyway: the words are dropped.
        assert!(!extra_round(&[], &first, 2, 9, 2));
        // The second, at the rounds cap, gets the extra round.
        let one = [n("finish refused [review]: a; findings:\n- comment")];
        assert!(extra_round(&one, &first, 2, 9, 2));
        // Once given, never again.
        let given = [n(&format!("finish refused [review]: {first}"))];
        assert!(!extra_round(&given, &first, 2, 9, 3));
    }
}
