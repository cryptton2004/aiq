//! Single-issue integration (design §3, slice S2): an issue in review whose
//! reviews are all done is merged with main, gated, and published, with no
//! session open. One gate per tick; everything else is derived from git and
//! ait each time, so a crash leaves nothing to repair.
//!
//! Outcomes, per issue (the `state` of its row):
//! - `published`: the merge is on main, the issue is done in ait, its task
//!   worktree and branch are removed;
//! - `queued`: the merge is gated and waits in the publish queue (the
//!   owner's checkout holds it); it is closed once it lands;
//! - `done`: an earlier merge was found on main and the issue closed;
//! - `refused`: rework is needed (a red gate, a conflict with main): the
//!   issue goes `ready`, or `blocked ... wake: owner` on a repeat;
//! - `held`: the proof does not hold (criteria, evidence keys): it stays in
//!   review with a `finish held:` note, and no refusal is counted;
//! - `waiting`: not integrable yet (an open review, ...); nothing written.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::gate::{self, Candidate};
use crate::glob;
use crate::proof::{self, Submitted};
use crate::reconcile::{self, short};
use crate::{events, git, jobs, queue};
use serde_json::{Value, json};

/// One integration pass over the issues in review, in ait's order.
pub fn pass(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let ait = Ait::new(repo, cfg)?;
    let issues = ait.in_review()?;
    if issues.is_empty() {
        return Ok(Vec::new());
    }
    let _gate = queue::file_lock(
        repo,
        "gate.lock",
        "another aiq is integrating in this repository",
    )?;
    let queued = reconcile::queued_ids(repo)?;
    let mut rows = jobs::recover(repo)?;
    let mut gated = false;
    for issue in issues {
        let Some(id) = issue["id"].as_str() else {
            continue;
        };
        let row = match one(&ait, repo, cfg, id, &queued, gated) {
            Ok(r) => r,
            Err(e) => json!({"issue": id, "state": "error", "reason": e.message, "next": e.next}),
        };
        gated |= row["gated"] == true;
        rows.push(row);
    }
    Ok(rows)
}

fn one(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    queued: &[String],
    gated: bool,
) -> Result<Value> {
    if let Some(merge) = reconcile::merged_on_main(repo, cfg, id)? {
        return reconcile::complete(ait, repo, cfg, id, &merge);
    }
    if queued.iter().any(|q| q == id) {
        return Ok(waiting(
            id,
            "queued",
            "its gated merge waits in the publish queue",
        ));
    }
    match authority(ait, repo, cfg, id)? {
        Err(why) => Ok(waiting(id, "waiting", &why)),
        Ok(_) if gated => Ok(waiting(id, "waiting", "one gate per tick: it goes next")),
        Ok(auth) => integrate(ait, repo, cfg, id, auth),
    }
}

fn waiting(id: &str, state: &str, why: &str) -> Value {
    json!({"issue": id, "state": state, "reason": why})
}

/// Who may integrate the issue, read now.
struct Auth {
    show: Value,
    sub: Submitted,
    reviews: Vec<(Value, String)>,
    tip: String,
}

/// The authority of an issue in review: the `submitted <sha>` note of its
/// claim generation, every review done by a session other than the
/// submitter's, and the task branch still at that commit (or that commit
/// with only merges of main on top). `Err(reason)` when it does not hold.
fn authority(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
) -> Result<std::result::Result<Auth, String>> {
    let show = ait.show(id)?;
    let state = show["issue"]["state"].as_str().unwrap_or("");
    if state != "in_review" {
        return Ok(Err(format!("state is {state}")));
    }
    let blockers: Vec<String> = show["blockers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["code"] != "STATE")
        .filter_map(|b| b["message"].as_str().map(str::to_string))
        .collect();
    if !blockers.is_empty() {
        return Ok(Err(format!("ait says: {}", blockers.join("; "))));
    }
    let Some(sub) = proof::submitted(&show) else {
        return Ok(Err("no `submitted <sha>` note from its claim".to_string()));
    };
    let all = ait.reviews(id)?;
    if all.is_empty() {
        return Ok(Err("it has no review".to_string()));
    }
    let open: Vec<&str> = all
        .iter()
        .filter(|r| !crate::ait::finished(r))
        .filter_map(|r| r["id"].as_str())
        .collect();
    if !open.is_empty() {
        return Ok(Err(format!("open reviews: {}", open.join(", "))));
    }
    let reviews = reconcile::done_reviews(ait, id)?;
    if let Some((r, _)) = reviews.iter().find(|(_, by)| *by == sub.session) {
        return Ok(Err(format!(
            "review {} was closed by {}, who submitted it: a review is another session's",
            r["id"].as_str().unwrap_or(""),
            sub.session
        )));
    }
    let branch = reconcile::task_branch(cfg, id);
    let Some(tip) = git::commit(&repo.root, &format!("refs/heads/{branch}"))? else {
        return Ok(Err(format!("no branch {branch}")));
    };
    if !reconcile::submitted_tip(&repo.root, &repo.main_ref(cfg), &sub.sha, &tip)? {
        return Ok(Err(format!(
            "{branch} has moved since it was submitted at {}: the reviewed commit is not the one aiq would merge",
            short(&sub.sha)
        )));
    }
    Ok(Ok(Auth {
        show,
        sub,
        reviews,
        tip,
    }))
}

fn criteria(show: &Value) -> Vec<Value> {
    show["criteria"].as_array().cloned().unwrap_or_default()
}

/// `commit:` keys that are not in `tip`, as `(criterion, text)`.
fn bad_commit_keys(repo: &Repo, id: &str, tip: &str, criteria: &[Value]) -> Result<Vec<String>> {
    let mut bad = Vec::new();
    for c in criteria {
        for k in proof::keys(c["evidence"].as_str().unwrap_or(""), "commit") {
            let ok = match git::commit(&repo.root, k)? {
                Some(sha) => git::is_ancestor(&repo.root, &sha, tip)?,
                None => false,
            };
            if !ok {
                bad.push(format!(
                    "criterion {}: commit {k} is not in {id}'s branch",
                    c["n"]
                ));
            }
        }
    }
    Ok(bad)
}

fn integrate(ait: &Ait, repo: &Repo, cfg: &Config, id: &str, auth: Auth) -> Result<Value> {
    let crit = criteria(&auth.show);
    if let Some(why) = proof::criteria_refusal(&crit) {
        return hold(ait, repo, id, &format!("{id} is not proven: {why}"), false);
    }
    let bad = bad_commit_keys(repo, id, &auth.tip, &crit)?;
    if !bad.is_empty() {
        let msg = format!("{id}'s evidence cannot hold: {}", bad.join("; "));
        return hold(ait, repo, id, &msg, false);
    }
    if let Some(msg) = protected(repo, cfg, id, &auth.tip)? {
        return hold(ait, repo, id, &msg, false);
    }
    let mut seen = Vec::new();
    for _attempt in 0..3 {
        let main = reconcile::read_main(repo, cfg, &mut seen)?;
        if git::is_ancestor(&repo.root, &auth.tip, &main)? {
            return Ok(waiting(
                id,
                "waiting",
                "main already has the task tip, without an Issue-ID merge: the owner decides",
            ));
        }
        let tree = match gate::candidate(&repo.root, &main, &auth.tip)? {
            Candidate::Tree(t) => t,
            Candidate::Conflict(paths) => {
                let branch = reconcile::task_branch(cfg, id);
                let msg = format!(
                    "{branch} conflicts with main ({}): resolve on the branch, re-verify, submit again",
                    paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
                );
                return rework(ait, repo, cfg, id, "conflict", &msg, false);
            }
        };
        let title = auth.show["issue"]["title"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let body = proof::proof(&crit, &auth.reviews);
        let subject = format!("Merge {id}: {title}");
        let trailer = format!("Issue-ID: {id}");
        let merge = gate::commit(
            &repo.root,
            &tree,
            &main,
            &auth.tip,
            [&subject, &body, &trailer],
        )?;

        let cited = proof::cited_tests(&crit);
        let t = jobs::Tree {
            id,
            main: &main,
            tip: &auth.tip,
            tree: &tree,
            merge: &merge,
            cited: &cited,
        };
        let passed = match jobs::gate_tree(repo, cfg, &t)? {
            jobs::Outcome::EvidenceFailed(msg) => return hold(ait, repo, id, &msg, false),
            jobs::Outcome::Red { msg } => {
                let row = rework(ait, repo, cfg, id, "gate-red", &msg, true)?;
                jobs::charged(repo, &tree)?;
                return Ok(row);
            }
            jobs::Outcome::Green { passed } => passed,
        };

        // Green. Read everything again: the authority, the criteria, and the
        // evidence against this gate's results.
        let now = match authority(ait, repo, cfg, id)? {
            Ok(a) if a.sub == auth.sub && a.tip == auth.tip => a,
            Ok(_) => {
                return Ok(gated(waiting(
                    id,
                    "waiting",
                    "it was submitted again during the gate",
                )));
            }
            Err(why) => {
                return Ok(gated(waiting(
                    id,
                    "waiting",
                    &format!("changed during the gate: {why}"),
                )));
            }
        };
        let crit2 = criteria(&now.show);
        if let Some(why) = proof::criteria_refusal(&crit2) {
            return hold(ait, repo, id, &format!("{id} is not proven: {why}"), true);
        }
        let mut bad: Vec<String> = Vec::new();
        for c in &crit2 {
            for k in proof::keys(c["evidence"].as_str().unwrap_or(""), "test") {
                if !passed.iter().any(|p| p == k) {
                    bad.push(format!(
                        "criterion {}: test {k} did not pass in this gate",
                        c["n"]
                    ));
                }
            }
        }
        bad.extend(bad_commit_keys(repo, id, &auth.tip, &crit2)?);
        if !bad.is_empty() {
            let msg = format!(
                "the evidence does not hold after the gate: {}. Main is unchanged",
                bad.join("; ")
            );
            return hold(ait, repo, id, &msg, true);
        }
        if reconcile::read_main(repo, cfg, &mut seen)? != main {
            continue;
        }
        if let Some(row) = publish(ait, repo, cfg, id, &merge)? {
            return Ok(gated(row));
        }
    }
    Ok(gated(waiting(
        id,
        "waiting",
        "main moved during the gate 3 times; the next tick tries again",
    )))
}

fn gated(mut row: Value) -> Value {
    row["gated"] = json!(true);
    row
}

/// Queues the gated merge and runs the queue. `None` when main moved first
/// (the merge was dropped), so the caller gates again.
fn publish(ait: &Ait, repo: &Repo, cfg: &Config, id: &str, merge: &str) -> Result<Option<Value>> {
    {
        let _lock = queue::lock(repo)?;
        queue::add(repo, merge)?;
    }
    let pass = queue::tick(repo, cfg)?;
    let results = pass["results"].as_array().cloned().unwrap_or_default();
    let mine = results
        .iter()
        .find(|r| r["sha"] == merge)
        .cloned()
        .unwrap_or(json!({}));
    let mut row = match mine["state"].as_str().unwrap_or("") {
        "published" | "done" => {
            events::append(
                repo,
                Some(id),
                "publish",
                "published",
                json!({"merge": merge}),
            )?;
            jobs::fault("after_publish");
            let mut r = reconcile::complete(ait, repo, cfg, id, merge)?;
            r["state"] = json!("published");
            r
        }
        "dropped" => return Ok(None),
        _ => {
            events::append(repo, Some(id), "publish", "queued", json!({"merge": merge}))?;
            let mut r = waiting(
                id,
                "queued",
                "gated green; its merge waits in the publish queue and lands by itself",
            );
            queue::merge(&mut r, json!({"held": mine}));
            r["merge"] = json!(merge);
            r
        }
    };
    let others: Vec<Value> = results.into_iter().filter(|r| r["sha"] != merge).collect();
    if !others.is_empty() {
        row["queue"] = json!(others);
    }
    Ok(Some(row))
}

/// The proof does not hold: the issue stays in review with a `finish held:`
/// note (written once per distinct reason; never counted as a refusal).
fn hold(ait: &Ait, repo: &Repo, id: &str, msg: &str, was_gated: bool) -> Result<Value> {
    let body = format!("finish held: {msg}");
    let show = ait.show(id)?;
    let notes: Vec<&str> = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
        .collect();
    let last = notes.iter().rfind(|b| b.starts_with("finish "));
    let mut row = waiting(id, "held", msg);
    row["gated"] = json!(was_gated);
    if last == Some(&body.as_str()) {
        return Ok(row);
    }
    // Every loop is bounded (design §14.1): a second, different hold of the
    // same issue blocks it and wakes the owner.
    if notes.iter().any(|b| b.starts_with("finish held: ")) {
        let why = format!("finish held twice: {msg} wake: owner");
        ait.state(id, "blocked", &why)?;
        ait.note(id, &body)?;
        events::append(
            repo,
            Some(id),
            "integrate",
            "blocked",
            json!({"reason": msg}),
        )?;
        row["state"] = json!("refused");
        row["cause"] = json!("held-twice");
        row["to"] = json!("blocked");
        return Ok(row);
    }
    ait.note(id, &body)?;
    events::append(repo, Some(id), "integrate", "held", json!({"reason": msg}))?;
    Ok(row)
}

/// Why the change may not ship without the owner: a path it changes matches
/// `protected_paths` (design §14.4), unless the owner allowed this tip with
/// `aiq allow <ID>`.
fn protected(repo: &Repo, cfg: &Config, id: &str, tip: &str) -> Result<Option<String>> {
    let Some(globs) = cfg.values.get("protected_paths") else {
        return Ok(None);
    };
    let globs: Vec<&str> = globs
        .split(',')
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .collect();
    let range = format!("{}...{tip}", repo.main_ref(cfg));
    let r = git::run(
        &repo.root,
        &["diff", "--name-only", "-z", "--no-renames", &range, "--"],
    )?;
    if !r.ok {
        return Err(crate::error::AiqError::git(format!(
            "git diff failed: {}",
            r.stderr
        )));
    }
    let hit: Vec<String> = git::split_z(&r.stdout)
        .into_iter()
        .filter(|p| globs.iter().any(|g| glob::matches(g, p)))
        .collect();
    if hit.is_empty() {
        return Ok(None);
    }
    let c = crate::db::open()?;
    if crate::db::kv_get(&c, &repo.project, &format!("allow:{id}"))?.as_deref() == Some(tip) {
        return Ok(None);
    }
    Ok(Some(format!(
        "protected path {} (the owner ships it with: aiq allow {id})",
        hit.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
    )))
}

/// Rework is needed: `ready` with the reason, or `blocked ... wake: owner`
/// on a repeat (design §3). The state is written before the note, so a
/// failed state change leaves no note to count.
#[allow(clippy::too_many_arguments)]
fn rework(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    cause: &str,
    msg: &str,
    was_gated: bool,
) -> Result<Value> {
    let show = ait.show(id)?;
    let notes = show["notes"].as_array().cloned().unwrap_or_default();
    let same = cfg.number("refuse_blocked_same", 2)? as usize;
    let total = cfg.number("refuse_blocked_total", 3)? as usize;
    let (state, _) = proof::rework_state(&notes, cause, same, total);
    let wake = if state == "blocked" {
        " wake: owner"
    } else {
        ""
    };
    let why = format!("finish refused [{cause}]: {msg}{wake}");
    ait.state(id, state, &why)?;
    ait.note(id, &why)?;
    events::append(
        repo,
        Some(id),
        "integrate",
        "refused",
        json!({"cause": cause, "to": state, "reason": msg}),
    )?;
    Ok(json!({
        "issue": id,
        "state": "refused",
        "cause": cause,
        "to": state,
        "reason": msg,
        "gated": was_gated,
    }))
}
