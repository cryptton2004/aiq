//! Interactive sessions (design §6, slice S7): `aiq start|submit|release
//! <ID> --as <session>` take the dispatcher's own code paths, for a person
//! or an interactive agent working an issue by hand, and `aiq push` puts
//! main on origin (owner-only).
//!
//! - `start` claims the issue as the session, makes the task worktree on
//!   `task/<ID>` and writes the same brief a worker reads.
//! - `submit` runs the checks aiq runs before submitting a worker's build
//!   (commits, proven criteria, progress after a refusal, `evidence_check`)
//!   and then submits: `submitted <sha>`, `in_review`, a review child. The
//!   integration that follows is the dispatcher's, unchanged.
//! - `release` gives the issue back, with an optional note.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::events;
use crate::output::Output;
use crate::{brief, git, launch, reconcile};
use serde_json::{Value, json};

fn session(s: Option<&str>) -> Result<String> {
    s.map(str::to_string)
        .or_else(|| std::env::var("AIT_SESSION").ok())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| AiqError::usage("which session? pass --as <session> (or set AIT_SESSION)"))
}

/// The live claim of `id` must be `me`'s.
fn holds(show: &Value, me: &str) -> std::result::Result<String, String> {
    let c = &show["claim"];
    if c["session"] == me && c["status"] == "live" {
        Ok(c["generation"].to_string())
    } else {
        Err(format!(
            "{me} does not hold the claim (claim: {} {})",
            c["session"].as_str().unwrap_or("none"),
            c["status"].as_str().unwrap_or("")
        ))
    }
}

pub fn cmd_start(repo: &Repo, cfg: &Config, id: &str, as_: Option<&str>) -> Result<Output> {
    let s = session(as_)?;
    let ait = Ait::new(repo, cfg)?;
    let me = ait.as_session(&s);
    let show = ait.show(id)?;
    let g = match holds(&show, &s) {
        Ok(g) => g,
        Err(_) => {
            // Tooling work waits for the owner's go here too.
            if let Some(why) = crate::tooling::waits(repo, cfg, id, &show)? {
                return Err(
                    AiqError::new("REFUSED", format!("cannot start {id}: {why}"))
                        .next(format!("aiq approve {id}")),
                );
            }
            me.claim(id, 8)?["claim"]["generation"].to_string()
        }
    };
    let branch = reconcile::task_branch(cfg, id);
    let dir = crate::prepare::task_worktree(repo, cfg, id, &branch)?;
    let show = ait.show(id)?;
    let parent = match show["issue"]["parent"].as_str() {
        Some(p) => Some(ait.show(p)?),
        None => None,
    };
    let b = brief::Brief {
        id,
        show: &show,
        parent: parent.as_ref(),
        generation: &g,
        branch: &branch,
        resumed: None,
        work: None,
        fresh: false,
    };
    let text = brief::build(repo, cfg, &b)?;
    let briefs = repo.state_dir()?.join("briefs");
    std::fs::create_dir_all(&briefs)?;
    let path = briefs.join(format!("{id}.md"));
    std::fs::write(&path, &text)?;
    events::append(
        repo,
        Some(id),
        "interactive",
        "started",
        json!({"session": s, "generation": g}),
    )?;
    Ok(Output::new(
        json!({"issue": id, "session": s, "generation": g, "branch": branch,
            "dir": dir.to_string_lossy(), "brief": path.to_string_lossy()}),
        format!(
            "{id} is yours ({s}, generation {g}). Work in {} on {branch}; the brief is {}.\n\
             When every criterion is checked: aiq submit {id} --as {s}\n",
            dir.display(),
            path.display()
        ),
    ))
}

pub fn cmd_submit(repo: &Repo, cfg: &Config, id: &str, as_: Option<&str>) -> Result<Output> {
    let s = session(as_)?;
    let ait = Ait::new(repo, cfg)?;
    let me = ait.as_session(&s);
    let show = ait.show(id)?;
    holds(&show, &s).map_err(|why| {
        AiqError::new("REFUSED", format!("cannot submit {id}: {why}"))
            .next(format!("aiq start {id} --as {s}"))
    })?;
    let branch = reconcile::task_branch(cfg, id);
    let dir = crate::prepare::task_worktree(repo, cfg, id, &branch)?;
    let dirty = git::ok(&dir, &["status", "--porcelain"])?;
    if !dirty.trim().is_empty() {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "{} has uncommitted changes: commit them first",
                dir.display()
            ),
        ));
    }
    let sha = launch::submit_checks(repo, cfg, id, &show, &dir, false)?.map_err(|why| {
        let why = why.replacen("it ", "the branch ", 1);
        AiqError::new("REFUSED", format!("cannot submit {id}: {why}"))
    })?;
    me.note(id, &format!("submitted {sha}"))?;
    me.state(id, "in_review", &format!("submitted by {s} through aiq"))?;
    let (rev, low) = crate::submission::review(&ait, repo, cfg, id, false)?;
    events::append(
        repo,
        Some(id),
        "interactive",
        "submitted",
        json!({"session": s, "sha": sha, "review": rev["issue"]["id"]}),
    )?;
    Ok(Output::new(
        json!({"issue": id, "state": "submitted", "sha": sha,
            "review": rev["issue"]["id"], "risk_low": low}),
        format!(
            "{id} is in review at {}; aiq reviews and integrates it from here\n",
            &sha[..sha.len().min(10)]
        ),
    ))
}

pub fn cmd_release(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    as_: Option<&str>,
    note: Option<&str>,
) -> Result<Output> {
    let s = session(as_)?;
    let ait = Ait::new(repo, cfg)?;
    let me = ait.as_session(&s);
    let show = ait.show(id)?;
    // A claim of this session whose lease ran out (its job died) is
    // released too, rather than left for `ait claim --take` (issue #50).
    let stale = show["claim"]["session"] == s.as_str() && show["claim"]["status"] == "stale";
    let g = if stale {
        show["claim"]["generation"].to_string()
    } else {
        holds(&show, &s)
            .map_err(|why| AiqError::new("REFUSED", format!("cannot release {id}: {why}")))?
    };
    if let Some(n) = note.filter(|n| !n.trim().is_empty()) {
        me.note(id, n)?;
    }
    me.call(&["release", id, "--gen", &g])?;
    events::append(
        repo,
        Some(id),
        "interactive",
        "released",
        json!({"session": s}),
    )?;
    Ok(Output::new(
        json!({"issue": id, "state": "released"}),
        format!("{id} is released\n"),
    ))
}

/// `aiq push [--remote r]`: the owner puts main on origin. Refused inside
/// a worker; then `ait backup`, `ait check --git`, and a fast-forward-only
/// push of main (git refuses anything else; aiq never forces).
pub fn cmd_push(repo: &Repo, cfg: &Config, remote: Option<&str>) -> Result<Output> {
    push_upto(repo, cfg, remote, None)
}

/// `aiq push`, or the dashboard's "Push up to here": `upto` must be a
/// commit main already contains; the remote's main moves to it.
pub fn push_upto(
    repo: &Repo,
    cfg: &Config,
    remote: Option<&str>,
    upto: Option<&str>,
) -> Result<Output> {
    if std::env::var("AIQ_JOB_TOKEN").is_ok_and(|v| !v.is_empty()) {
        return Err(AiqError::new(
            "REFUSED",
            "aiq push is the owner's: a worker never pushes",
        ));
    }
    let remote = remote.unwrap_or("origin");
    let ait = Ait::new(repo, cfg)?;
    ait.call(&["backup"])?;
    let check = ait.call(&["check", "--git"]);
    if let Err(e) = check {
        return Err(AiqError::new(
            "CHECK_FAILED",
            format!("ait check --git found problems: {}", e.message),
        )
        .next("fix what ait check --git names, then aiq push again"));
    }
    let mut main = git::ok(&repo.root, &["rev-parse", &repo.main_ref(cfg)])?
        .trim()
        .to_string();
    if let Some(u) = upto {
        let sha = git::commit(&repo.root, u)?
            .ok_or_else(|| AiqError::new("NOT_FOUND", format!("'{u}' is not a commit")))?;
        if !git::run(&repo.root, &["merge-base", "--is-ancestor", &sha, &main])?.ok {
            return Err(AiqError::new(
                "REFUSED",
                format!(
                    "{u} is not on {}: only main's commits are pushed",
                    cfg.main_branch
                ),
            ));
        }
        main = sha;
    }
    let spec = format!("{main}:refs/heads/{}", cfg.main_branch);
    let r = git::run(&repo.root, &["push", "--porcelain", remote, &spec])?;
    if !r.ok {
        return Err(AiqError::new(
            "NOT_FAST_FORWARD",
            format!(
                "git push {remote} refused: {}",
                r.stderr.lines().last().unwrap_or("").trim()
            ),
        )
        .next(format!(
            "fetch {remote} and bring its new commits into {} first",
            cfg.main_branch
        )));
    }
    events::append(
        repo,
        None,
        "push",
        "pushed",
        json!({"remote": remote, "sha": main}),
    )?;
    Ok(Output::new(
        json!({"remote": remote, "branch": cfg.main_branch, "sha": main}),
        format!(
            "{} is on {remote} at {}\n",
            cfg.main_branch,
            &main[..main.len().min(10)]
        ),
    ))
}
