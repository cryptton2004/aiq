//! Which landed issue broke main, if that is clear: the failed tests run
//! (`recheck`) at commits between main's last full run and now, halving the
//! range, until one passes and the next one fails.

use crate::batch::culprit::probe;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::{db, git, proof};

/// More failed tests than this point at no single change.
const MOST: usize = 20;

pub struct Found {
    pub issue: String,
    pub merge: String,
    /// Main's tree without that merge.
    pub tree: String,
}

/// `pending`: main's commits since its last full run, newest first.
pub fn culprit(
    repo: &Repo,
    cfg: &Config,
    main: &str,
    pending: &[String],
    tests: &[String],
) -> Result<std::result::Result<Found, String>> {
    let no = |why: &str| Ok(Err(why.to_string()));
    if !cfg.values.contains_key("recheck") {
        return no("no recheck command is set to find the change that broke it");
    }
    let tests: Vec<String> = tests
        .iter()
        .filter(|t| !t.starts_with("holdout"))
        .cloned()
        .collect();
    if tests.is_empty() || tests.len() > MOST {
        return no("the red names no test, or more than 20");
    }
    let line: Vec<&String> = pending.iter().rev().collect();
    let Some(first) = line.first() else {
        return no("main has not moved since its last full run");
    };
    let base = git::ok(&repo.root, &["rev-parse", &format!("{first}^1")])?;
    let ran = |sha: &str| probe(repo, cfg, "revert", sha, &base, &tests);
    // `bad` fails and the commit before `good` passes.
    let (mut good, mut bad) = (0, line.len() - 1);
    while good < bad {
        let mid = (good + bad) / 2;
        match ran(line[mid])? {
            Some("green") => good = mid + 1,
            Some("reproduced") => bad = mid,
            _ => return no("the failed tests give no answer on an earlier main"),
        }
    }
    let merge = line[bad].clone();
    let before = git::ok(&repo.root, &["rev-parse", &format!("{merge}^1")])?;
    if ran(&merge)? != Some("reproduced") || ran(&before)? != Some("green") {
        return no("the failed tests do not fail with one change and pass before it");
    }
    let msg = git::ok(&repo.root, &["log", "-1", "--format=%B", &merge])?;
    let Some(issue) = proof::issue_id(&msg).filter(|id| ours(repo, id, &merge)) else {
        return no("the commit that broke it was not merged by aiq");
    };
    for later in &line[bad + 1..] {
        if let Some(tip) = git::commit(&repo.root, &format!("{later}^2"))?
            && git::is_ancestor(&repo.root, &merge, &tip)?
        {
            return no("later work on main was built on the change that broke it");
        }
    }
    let r = git::run(
        &repo.root,
        &[
            "merge-tree",
            "--write-tree",
            "--no-messages",
            &format!("--merge-base={merge}"),
            main,
            &before,
        ],
    )?;
    let tree = r.out().lines().next().unwrap_or("").to_string();
    if !r.ok || tree.len() < 40 {
        return no("the change does not come off main cleanly");
    }
    Ok(Ok(Found { issue, merge, tree }))
}

/// aiq published this merge for this issue.
fn ours(repo: &Repo, id: &str, merge: &str) -> bool {
    use crate::db::Db;
    db::open()
        .and_then(|c| {
            c.query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE project = ?1 AND issue = ?2
                 AND kind = 'publish' AND to_state = 'published'
                 AND json_extract(data, '$.merge') = ?3)",
                rusqlite::params![repo.project, id, merge],
                |r| r.get(0),
            )
            .db()
        })
        .unwrap_or(false)
}
