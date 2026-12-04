//! `aiq regate <ID>` (and the dashboard's "Gate it again"): an issue a red
//! gate sent back goes to review again on the branch it already has, so the
//! next tick gates it once more with no rebuild. It is for a red the owner
//! has judged false (the gate itself was broken at the time): the tip, the
//! reviews and the claim are the ones the red gate saw, and integration
//! checks them all again as usual.
//!
//! Refused unless the issue is `ready` or `blocked`, its last refusal was a
//! red gate, nobody holds it, its branch is still at the submitted commit
//! and every review of it is done.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::output::Output;
use crate::reconcile::{self, short};
use crate::{events, git, proof};
use serde_json::{Value, json};

/// The session the owner's actions are written as.
pub const OWNER: &str = "owner";

fn refused(id: &str, why: impl Into<String>) -> AiqError {
    AiqError::new(
        "REFUSED",
        format!("{id} cannot be gated again: {}", why.into()),
    )
}

/// Whether the last refusal noted on the issue was a red gate.
pub fn last_refusal_was_red(show: &Value) -> bool {
    show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["kind"] == "note")
        .filter_map(|n| proof::refusal_cause(n["body"].as_str().unwrap_or("")))
        .next_back()
        .is_some_and(|c| c == "gate-red")
}

/// Puts `id` back in review on its existing branch, for the owner.
pub fn regate(repo: &Repo, cfg: &Config, id: &str) -> Result<Value> {
    regate_as(repo, cfg, id, OWNER, None)
}

/// [`regate`] as `session`. With `by` (aiq's triage, its job), the note is
/// `triage: gate again ...`: it starts no count afresh, so a second red
/// still blocks the issue for the owner.
pub fn regate_as(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    session: &str,
    by: Option<i64>,
) -> Result<Value> {
    let ait = Ait::new(repo, cfg)?.as_session(session);
    let show = ait.show(id)?;
    let state = show["issue"]["state"].as_str().unwrap_or("").to_string();
    if state != "ready" && state != "blocked" {
        return Err(
            refused(id, format!("it is {state}, not sent back by a gate"))
                .next(format!("aiq status (or ait show {id})")),
        );
    }
    if !last_refusal_was_red(&show) {
        return Err(
            refused(id, "its last refusal was not a red gate").next(format!("ait show {id}"))
        );
    }
    if show["claim"]["status"] == "live" {
        return Err(AiqError::new(
            "BUSY",
            format!(
                "{id} is being worked on again by {}: it is not gated as it was",
                show["claim"]["session"].as_str().unwrap_or("a session")
            ),
        )
        .next(format!("wait for {id}'s rework to finish")));
    }
    let Some(sub) = crate::integrate::submitted(repo, &show)? else {
        return Err(refused(
            id,
            "it has no `submitted <sha>` note from its last claim",
        ));
    };
    let branch = reconcile::task_branch(cfg, id);
    let Some(tip) = git::commit(&repo.root, &format!("refs/heads/{branch}"))? else {
        return Err(refused(id, format!("its branch {branch} is gone")));
    };
    if !reconcile::submitted_tip(&repo.root, &repo.main_ref(cfg), &sub.sha, &tip)? {
        return Err(refused(
            id,
            format!(
                "{branch} has moved since it was submitted at {}: it needs review again",
                short(&sub.sha)
            ),
        ));
    }
    let reviews = ait.reviews(id)?;
    let open: Vec<&str> = reviews
        .iter()
        .filter(|r| !crate::ait::finished(r))
        .filter_map(|r| r["id"].as_str())
        .collect();
    if reviews.is_empty() || !open.is_empty() {
        return Err(refused(id, "its reviews are not all done"));
    }
    let why = match by {
        None => format!(
            "owner: gate again at {} (the last red gate was judged false)",
            short(&tip)
        ),
        Some(job) => format!(
            "triage: gate again at {} (triage job {job} judged the red false)",
            short(&tip)
        ),
    };
    ait.call(&["state", id, "in_review", "--reason", &why, "--force"])?;
    ait.note(id, &why)?;
    events::append(
        repo,
        Some(id),
        if by.is_some() { "triage" } else { "owner" },
        "regate",
        json!({"reason": why, "tip": tip, "from": state}),
    )?;
    Ok(json!({"issue": id, "state": "in_review", "from": state, "tip": tip}))
}

pub fn cmd_regate(repo: &Repo, cfg: &Config, id: &str) -> Result<Output> {
    let v = regate(repo, cfg, id)?;
    let text = format!(
        "{id} is in review again at {}: the next tick gates it, with no rebuild\nNEXT: aiq tick (or let aiq run do it)",
        short(v["tip"].as_str().unwrap_or(""))
    );
    Ok(Output::new(v, text))
}
