//! What a re-review is told about the rounds before it. A review is blind
//! to how the work was built, but not to its own history: without it each
//! round reviewed from scratch and found something new, and one issue took
//! eight builds (2026-12-03). From the second round on, the reviewer sees
//! the findings earlier rounds upheld and what the rework changed since
//! the last reviewed tip, and is asked which of those findings still hold
//! and what the rework broke. Both stay blocking; so do the criteria,
//! tests, wiring and rules checks.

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
        for f in &r.findings {
            t.push_str(&format!("- round {}: {f}\n", r.n));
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
        let max = cfg.number("review_diff_lines", 800)? as usize;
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
         1. For each earlier finding, decide whether it still holds. One that holds is a \
         `finding:` and fails the change.\n\
         2. A problem the rework introduced (in what it changed) fails the change, as does any \
         criterion that does not hold, a weakened test, unwired code or a broken rule.\n\
         3. Anything else you notice in code the rework did not touch, which an earlier round \
         could have raised, does not block: pass, and list it as `finding:` lines with \
         `verdict: pass`, so it is recorded for later work.\n",
    );
    Ok(t)
}
