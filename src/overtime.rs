//! A build stopped at its time limit (`timeout.build`). One that made
//! commits of its own in that run gets one more run of
//! [`CONTINUE_MINUTES`] to finish; one that made none goes to the owner at
//! once, with what it was doing. A second time-limit stop after the
//! continuation goes to the owner too. Neither block is one that triage
//! or `stop_advice` takes: the owner decides. Before 2026-12-14 a timed
//! out build was resumed for another full time limit whatever it had done:
//! one issue ran 150 minutes with no commit, then 150 more.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events;
use crate::failcause::Cause;
use crate::launch::Resume;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

/// How long the one continuation of a timed-out build may run.
pub const CONTINUE_MINUTES: u64 = 30;

/// How the watchdog's stop reason starts for the time limit.
const TIME_LIMIT: &str = "stopped at the time limit";

/// What follows a build stopped at its time limit.
#[derive(Debug, PartialEq)]
pub enum Overtime {
    /// One more run of [`CONTINUE_MINUTES`], told why.
    Continue(String),
    /// The owner's: the issue's block reason.
    Block(String),
}

/// Settles a build job that ended with `why`: `None` when it was not
/// stopped at its time limit (or ran before aiq recorded its start), else
/// what was done, as the tick's row.
#[allow(clippy::too_many_arguments)]
pub fn after(
    ait: &Ait,
    me: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    job: i64,
    data: &Value,
    why: &str,
    resume: Resume,
) -> Result<Option<Value>> {
    if !why.starts_with(TIME_LIMIT) {
        return Ok(None);
    }
    let Some(start) = data["start_tip"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let branch = crate::reconcile::task_branch(cfg, id);
    let main = repo.main_ref(cfg);
    let made = own_commits(&repo.root, start, &branch, &main);
    let continued = continued(repo, id)?;
    let lane = data["lane"].as_i64().unwrap_or(0);
    let decision = decide(why, made, continued, &data["digest"]);
    crate::jobs::end::end(job, crate::jobs::end::End::Failed(Cause::Timeout, why))?;
    let cause = Cause::Timeout.word();
    match decision {
        Overtime::Continue(said) => {
            events::append(
                repo,
                Some(id),
                "build",
                "continued",
                json!({"job": job, "reason": why, "commits": made, "charged": true, "cause": cause}),
            )?;
            let r = Resume {
                why: said.clone(),
                minutes: Some(CONTINUE_MINUTES),
                ..resume
            };
            let mut row = crate::launch::launch(ait, repo, cfg, id, lane, Some(&r))?;
            row["state"] = json!("resumed");
            row["reason"] = json!(said);
            Ok(Some(row))
        }
        Overtime::Block(reason) => {
            me.state(id, "blocked", &reason)?;
            events::append(
                repo,
                Some(id),
                "build",
                "blocked",
                json!({"job": job, "reason": why, "commits": made, "charged": true, "cause": cause}),
            )?;
            Ok(Some(
                json!({"issue": id, "job": job, "state": "blocked", "reason": reason}),
            ))
        }
    }
}

/// What a timed-out run leads to: its own commits and whether it already
/// had its continuation decide.
pub fn decide(why: &str, made: Option<u64>, continued: bool, digest: &Value) -> Overtime {
    if continued {
        return Overtime::Block(format!(
            "build stopped at the time limit again after its {CONTINUE_MINUTES}-minute \
             continuation: {why} wake: owner"
        ));
    }
    match made {
        Some(n) if n > 0 => Overtime::Continue(format!(
            "{why}, after {n} commit(s) of its own: one last run of {CONTINUE_MINUTES} minutes \
             to finish what is left; commit as you go and stop when the criteria hold"
        )),
        _ => Overtime::Block(format!(
            "{why} with no commits; it was: {} wake: owner",
            summary(digest)
        )),
    }
}

/// Commits the run made on the branch itself: not main's (merged in or
/// fast-forwarded), not merge commits. `None` when git cannot tell.
pub fn own_commits(root: &Path, start: &str, branch: &str, main: &str) -> Option<u64> {
    let range = format!("{start}..refs/heads/{branch}");
    crate::git::ok(
        root,
        &["rev-list", "--count", "--no-merges", &range, "--not", main],
    )
    .ok()
    .and_then(|n| n.trim().parse().ok())
}

/// Whether the issue already had its continuation since it last moved on.
fn continued(repo: &Repo, id: &str) -> Result<bool> {
    let since = crate::stops::since(repo, id)?;
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND issue = ?2 AND seq > ?3
             AND kind = 'build' AND to_state = 'continued'",
            params![repo.project, id, since],
            |r| r.get(0),
        )
        .db()?;
    Ok(n > 0)
}

/// What the run was doing, from its log's digest, in a few hundred
/// characters: its tools, the files it edited, its last error and its
/// last words.
pub fn summary(d: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(t) = d["tools"].as_object().filter(|t| !t.is_empty()) {
        let mut v: Vec<(&String, i64)> = t
            .iter()
            .map(|(k, n)| (k, n.as_i64().unwrap_or(0)))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let tools: Vec<String> = v.iter().take(5).map(|(k, n)| format!("{k} {n}")).collect();
        parts.push(format!("tool calls {}", tools.join(", ")));
    }
    if let Some(f) = d["files"].as_array().filter(|f| !f.is_empty()) {
        let names: Vec<&str> = f.iter().filter_map(Value::as_str).take(5).collect();
        parts.push(format!("edited {}", names.join(", ")));
    }
    if let Some(e) = d["errors"]
        .as_array()
        .and_then(|e| e.last())
        .and_then(|e| e["text"].as_str())
    {
        parts.push(format!("last error \"{}\"", crate::output::line(e, 160)));
    }
    if let Some(l) = d["last"].as_str().filter(|l| !l.trim().is_empty()) {
        parts.push(format!("last said \"{}\"", crate::output::line(l, 200)));
    }
    if parts.is_empty() {
        return "nothing recorded".to_string();
    }
    crate::output::line(&parts.join("; "), 600)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timed_out_build_continues_once_only_if_it_committed() {
        let why = "stopped at the time limit (150 min)";
        let d = json!({"tools": {"Bash": 40, "Read": 12, "Edit": 3},
            "files": ["src/a.rs"], "errors": [{"text": "test failed"}],
            "last": "Running the suite again"});
        match decide(why, Some(2), false, &d) {
            Overtime::Continue(s) => assert!(s.contains("after 2 commit(s) of its own"), "{s}"),
            o => panic!("{o:?}"),
        }
        let Overtime::Block(r) = decide(why, Some(0), false, &d) else {
            panic!()
        };
        assert!(
            r.starts_with(&format!("{why} with no commits; it was: ")),
            "{r}"
        );
        assert!(
            r.contains("tool calls Bash 40, Read 12, Edit 3; edited src/a.rs"),
            "{r}"
        );
        assert!(r.contains("last error \"test failed\""), "{r}");
        assert!(r.ends_with(" wake: owner"), "{r}");
        // Git could not tell: the owner's, not a guess.
        assert!(matches!(decide(why, None, false, &d), Overtime::Block(_)));
        // After its continuation, a second time-limit stop is the owner's.
        let Overtime::Block(r) = decide(why, Some(5), true, &d) else {
            panic!()
        };
        assert!(r.contains("again after its 30-minute continuation"), "{r}");
        // Neither block is one triage takes.
        assert_eq!(crate::triage::cause(&r), None);
        assert_eq!(summary(&Value::Null), "nothing recorded");
    }
}
