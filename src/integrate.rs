//! Integration (design §3 and §4, slices S2 and S4): an issue in review
//! whose reviews are all done is merged with main, gated, and published,
//! with no session open. Up to `batch_max` such issues share one gate
//! (`batch.rs`). Everything is derived from git and ait each time, so a
//! crash leaves nothing to repair.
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
use crate::batch;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::proof::{self, Submitted};
use crate::reconcile::{self, short};
use crate::{events, git, jobs, queue};
use serde_json::{Value, json};

/// One integration pass over the issues in review, in ait's order: every
/// issue that may land now joins the batch, up to `batch_max`, and the
/// batch is landed (design §4).
pub fn pass(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let ait = Ait::new(repo, cfg)?;
    let issues = ait.in_review()?;
    batch::next::sweep(repo, &issues)?;
    crate::stack::sweep(&ait, repo, &issues)?;
    if issues.is_empty() && !crate::fullrun::wanted(repo, cfg)? {
        return Ok(Vec::new());
    }
    let _gate = queue::file_lock(
        repo,
        "gate.lock",
        "another aiq is integrating in this repository",
    )?;
    let max = cfg.num("batch_max")?.max(1) as usize;
    let mut rows = jobs::recover(repo, cfg)?;
    let mut first = crate::fullrun::pass(&ait, repo, cfg)?;
    if first.is_none() {
        // What waited for that run lands before the next gate.
        first = batch::fresh::drain(repo, cfg)?;
    }
    let queued = reconcile::queued_ids(repo, cfg)?;
    let mut members: Vec<Member> = Vec::new();
    for issue in issues {
        let Some(id) = issue["id"].as_str() else {
            continue;
        };
        match prepare(&ait, repo, cfg, id, &queued) {
            Ok(Prep::Row(r)) => {
                // A member of a green gate left out again: written once.
                if crate::outcome::is_green(repo, id)? {
                    crate::outcome::row(repo, cfg, &r)?;
                }
                rows.push(r);
            }
            Ok(Prep::Ready(m)) => members.push(m),
            Err(e) => {
                let r = error_row(id, &e);
                crate::outcome::row(repo, cfg, &r)?;
                rows.push(r);
            }
        }
    }
    if let Some(why) = &first {
        // Main's full run goes before every other gate.
        rows.extend(members.drain(..).map(|m| waiting(&m.id, "waiting", why)));
    }
    if !members.is_empty()
        && let Some((why, bug)) =
            crate::mainred::check(&ait, repo, cfg, &crate::publish::main_sha(repo, cfg)?)?
    {
        // Main is red: only its fix may land (design §4).
        let (fix, wait): (Vec<Member>, Vec<Member>) =
            members.into_iter().partition(|m| m.id == bug);
        rows.extend(wait.iter().map(|m| waiting(&m.id, "waiting", &why)));
        members = fix;
    }
    if !members.is_empty() {
        let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
        match batch::land(&ait, repo, cfg, members, max) {
            Ok(r) => rows.extend(r),
            Err(e) => rows.extend(ids.iter().map(|id| error_row(id, &e))),
        }
    }
    Ok(rows)
}

fn error_row(id: &str, e: &crate::error::AiqError) -> Value {
    json!({"issue": id, "state": "error", "reason": e.message, "next": e.next})
}

pub enum Prep {
    Row(Value),
    Ready(Member),
}

/// An issue whose authority and proof hold before any gate: it may join a
/// batch.
pub struct Member {
    pub id: String,
    pub auth: Auth,
    pub cited: Vec<String>,
    /// The unlanded issues it is built on.
    pub below: Vec<crate::stack::Below>,
    /// When it was read.
    pub read: std::time::Instant,
}

/// Whether `id` may join a gate now, and its row when not.
pub fn prepare(ait: &Ait, repo: &Repo, cfg: &Config, id: &str, queued: &[String]) -> Result<Prep> {
    if let Some(merge) = reconcile::merged_on_main(repo, cfg, id)? {
        let r = reconcile::complete(ait, repo, cfg, id, &merge)?;
        crate::outcome::settled(repo, id)?;
        return Ok(Prep::Row(r));
    }
    if let Some(why) = crate::outcome::parked(repo, id)? {
        let mut r = waiting(id, "parked", &why);
        r["next"] = json!(format!("aiq unpark {id}"));
        return Ok(Prep::Row(r));
    }
    if queued.iter().any(|q| q == id) {
        return Ok(Prep::Row(waiting(
            id,
            "queued",
            "its gated merge waits in the publish queue",
        )));
    }
    if let Some(r) = missing_review(ait, repo, cfg, id)? {
        return Ok(Prep::Row(r));
    }
    let read = std::time::Instant::now();
    let auth = match authority(ait, repo, cfg, id)? {
        Err(why) => return Ok(Prep::Row(waiting(id, "waiting", &why))),
        Ok(a) => a,
    };
    if let Some(why) = crate::redgate::env_wait(repo, id, &auth.tip)? {
        return Ok(Prep::Row(waiting(id, "waiting", &why)));
    }
    if let Some(why) = crate::revert::holds(ait, repo, cfg, id, &auth.tip)? {
        return Ok(Prep::Row(waiting(id, "waiting", &why)));
    }
    if let Some(why) = held_reason(repo, &auth.show)? {
        return Ok(Prep::Row(waiting(id, "held", &why)));
    }
    let below = crate::stack::below(repo, id, &repo.main_ref(cfg), &auth.tip)?;
    if let Some(r) = crate::stack::against(ait, repo, cfg, id, &below)? {
        return Ok(Prep::Row(r));
    }
    let crit = criteria(&auth.show);
    if let Some(why) = proof::criteria_refusal(&crit) {
        let msg = format!("{id} is not proven: {why}");
        return Ok(Prep::Row(hold(ait, repo, id, &msg, false)?));
    }
    let bad = bad_commit_keys(repo, id, &auth.tip, &crit)?;
    if !bad.is_empty() {
        let msg = format!("{id}'s evidence cannot hold: {}", bad.join("; "));
        return Ok(Prep::Row(hold(ait, repo, id, &msg, false)?));
    }
    let bad = crate::proofkinds::bad_file_keys(repo, id, &repo.main_ref(cfg), &auth.tip, &crit)?;
    if !bad.is_empty() {
        let msg = format!("{id}'s evidence cannot hold: {}", bad.join("; "));
        return Ok(Prep::Row(hold(ait, repo, id, &msg, false)?));
    }
    if let Some(why) = crate::proofkinds::changed_since_review(repo, id, &crit)? {
        let msg = format!("{id} is not proven: {why}");
        return Ok(Prep::Row(hold(ait, repo, id, &msg, false)?));
    }
    if let Some(msg) = crate::protected::check(repo, cfg, id, &auth.tip)? {
        return Ok(Prep::Row(hold(ait, repo, id, &msg, false)?));
    }
    let cited = proof::cited_tests(&crit);
    // What the gate is told it must run: a red that names one of these,
    // re-pointed later, was fixed in the evidence (repairs::no_progress).
    let c = crate::db::open()?;
    crate::db::kv_set(
        &c,
        &repo.project,
        &format!("gated-cites:{id}"),
        &cited.join(" "),
    )?;
    Ok(Prep::Ready(Member {
        id: id.to_string(),
        cited,
        below,
        auth,
        read,
    }))
}

/// A submission with no review of its own (adding it failed after the move
/// to in_review) gets it now.
fn missing_review(ait: &Ait, repo: &Repo, cfg: &Config, id: &str) -> Result<Option<Value>> {
    let reviews = ait.reviews(id)?;
    let Some(sub) = submitted(repo, &ait.show(id)?)? else {
        return Ok(None);
    };
    if !reviews.is_empty() && !crate::submission::unreviewed(repo, id, &sub, &reviews)? {
        return Ok(None);
    }
    let rev = crate::submission::review(ait, repo, cfg, id, false)?.0["issue"]["id"].clone();
    events::append(
        repo,
        Some(id),
        "review",
        "added",
        json!({"review": rev, "late": true}),
    )?;
    Ok(Some(json!({"issue": id, "state": "waiting", "review": rev,
        "reason": "this submission had no review; aiq added one"})))
}

pub fn waiting(id: &str, state: &str, why: &str) -> Value {
    json!({"issue": id, "state": state, "reason": why})
}

/// Who may integrate the issue, read now.
pub struct Auth {
    pub show: Value,
    pub sub: Submitted,
    pub reviews: Vec<(Value, String)>,
    pub tip: String,
}

/// The authority of an issue in review: the `submitted <sha>` note of its
/// claim generation, that submission's own review and every other one done
/// by a session other than the submitter's, and the task branch still at that commit (or that commit
/// with only merges of main on top). `Err(reason)` when it does not hold.
pub fn authority(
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
        // Neither is about landing it: the state is read above, and a limit
        // on claims holds new work, not finished work.
        .filter(|b| b["code"] != "STATE" && b["code"] != "WIP_LIMIT")
        .filter_map(|b| b["message"].as_str().map(str::to_string))
        .collect();
    if !blockers.is_empty() {
        return Ok(Err(format!("ait says: {}", blockers.join("; "))));
    }
    if crate::refine::checked::open(repo, id)? {
        return Ok(Err("aiq checks the conflict it resolved".to_string()));
    }
    let Some(sub) = submitted(repo, &show)? else {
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
        return Ok(Err(crate::submission::waits_for(repo, id, &sub, &open)?));
    }
    if crate::submission::unreviewed(repo, id, &sub, &all)? {
        return Ok(Err(format!(
            "no review of its submission {} yet",
            short(&sub.sha)
        )));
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

/// The criteria of `show` (read with its notes), each with the handoffs
/// and notes its proof names (`crate::claimed`).
pub fn criteria(show: &Value) -> Vec<Value> {
    let mut all = show["criteria"].as_array().cloned().unwrap_or_default();
    crate::claimed::attach(show, &mut all);
    all
}

/// `commit:` keys that are not in `tip`, as `(criterion, text)`.
pub fn bad_commit_keys(
    repo: &Repo,
    id: &str,
    tip: &str,
    criteria: &[Value],
) -> Result<Vec<String>> {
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

/// The submitted commit of an issue in review, moved to the merge a refine
/// job made on top of it when aiq recorded one (kv `refined:<ID>` =
/// `<submitted> <merge> <the submission's note>`, without the note when an
/// older aiq wrote it); a new submission makes the record stale.
pub fn submitted(repo: &Repo, show: &Value) -> Result<Option<proof::Submitted>> {
    let Some(mut s) = proof::submitted(show) else {
        return Ok(None);
    };
    let id = show["issue"]["id"].as_str().unwrap_or("");
    let c = crate::db::open()?;
    if let Some(v) = crate::db::kv_get(&c, &repo.project, &format!("refined:{id}"))?
        && let [from, to, note @ ..] = v.split(' ').collect::<Vec<_>>().as_slice()
        && *from == s.sha
        && note
            .first()
            .is_none_or(|n| *n == crate::submission::note(&s))
    {
        s.sha = to.to_string();
    }
    Ok(Some(s))
}

/// What a hold depends on: the submitted tip and the evidence keys.
fn held_print(show: &Value) -> String {
    let tip = proof::submitted(show).map(|s| s.sha).unwrap_or_default();
    let ev: Vec<String> = criteria(show)
        .iter()
        .map(|c| c["evidence"].as_str().unwrap_or("").to_string())
        .collect();
    format!("{tip}|{}", ev.join("|"))
}

/// Why an issue in review is not gated again, or `None`: it was held and
/// neither its tip nor its evidence changed since. Says what releases it.
pub fn held_reason(repo: &Repo, show: &Value) -> Result<Option<String>> {
    let id = show["issue"]["id"].as_str().unwrap_or("");
    let c = crate::db::open()?;
    if crate::db::kv_get(&c, &repo.project, &format!("held:{id}"))?.as_deref()
        != Some(held_print(show).as_str())
    {
        return Ok(None);
    }
    let last = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
        .rfind(|b| b.starts_with("finish held: "))
        .map(|b| b.trim_start_matches("finish held: ").to_string())
        .unwrap_or_else(|| "its proof did not hold".to_string());
    Ok(Some(format!(
        "held: {last}; it is gated again once its tip or its evidence changes \
         (an evidence job, its builder or the owner re-pointing a criterion)"
    )))
}

/// The proof does not hold: the issue stays in review with a `finish held:`
/// note (written once per distinct reason; never counted as a refusal).
pub fn hold(ait: &Ait, repo: &Repo, id: &str, msg: &str, was_gated: bool) -> Result<Value> {
    let body = format!("finish held: {msg}");
    let show = ait.show(id)?;
    // Until its tip or evidence changes, it is not gated again (a protected
    // path waits for `aiq allow`, which changes neither, so it is checked).
    if !msg.contains("protected path") {
        let c = crate::db::open()?;
        crate::db::kv_set(&c, &repo.project, &format!("held:{id}"), &held_print(&show))?;
    }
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
    // same submission blocks it and wakes the owner. A new submission (its
    // builder fixed what a send-back named) starts afresh.
    let from = notes
        .iter()
        .rposition(|b| b.starts_with("submitted "))
        .map_or(0, |i| i + 1);
    if notes[from..].iter().any(|b| b.starts_with("finish held: ")) {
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

/// Rework is needed: `ready` with the reason, or `blocked ... wake: owner`
/// on a repeat (design §3). The state is written before the note, so a
/// failed state change leaves no note to count.
#[allow(clippy::too_many_arguments)]
pub fn rework(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    cause: &str,
    msg: &str,
    was_gated: bool,
) -> Result<Value> {
    refuse(ait, repo, cfg, id, cause, msg, was_gated, None)
}

/// [`rework`] for a charged red gate: the refusal keeps the full list of
/// failing tests and the commit gated, a repeat is one that fails a test
/// that failed before, and the owner reads which (`repeat`).
pub fn rework_red(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    msg: &str,
    red: &crate::repeat::Red,
) -> Result<Value> {
    refuse(ait, repo, cfg, id, "gate-red", msg, true, Some(red))
}

#[allow(clippy::too_many_arguments)]
fn refuse(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    cause: &str,
    msg: &str,
    was_gated: bool,
    red: Option<&crate::repeat::Red>,
) -> Result<Value> {
    let show = ait.show(id)?;
    let notes = show["notes"].as_array().cloned().unwrap_or_default();
    let same = cfg.num("refuse_blocked_same")? as usize;
    let total = cfg.num("refuse_blocked_total")? as usize;
    let known = match red {
        Some(_) => crate::repeat::earlier(repo, id)?,
        None => Default::default(),
    };
    let tests = |m: &str| match (red, known.get(m)) {
        (Some(r), _) if m == msg => r.failed.to_vec(),
        (_, Some((f, _))) => f.clone(),
        _ => crate::repeat::red_tests(m),
    };
    let (state, is_same, extra) = if cause == "review" {
        let rounds = cfg.num("review_rounds")? as usize;
        let (s, i) = crate::review_history::review_state(&notes, msg, same, total, rounds);
        let e = crate::review_history::extra_round(&notes, msg, same, total, rounds);
        (s, i, e)
    } else if cause == "stack" {
        // What it is built on changed: not its doing.
        ("ready", false, false)
    } else {
        let (s, i) = proof::rework_state(&notes, cause, msg, &tests, same, total);
        (s, i, false)
    };
    let tries = cfg.num("gate_tries")? as usize;
    let reds = proof::counted(&notes)
        .iter()
        .filter(|(c, _)| c == "gate-red")
        .count();
    let spent = cause == "gate-red" && reds + 1 >= tries && state != "blocked";
    let state = if spent { "blocked" } else { state };
    // The extra round's words stay only on a refusal that got it.
    let mut full = if extra {
        msg.to_string()
    } else {
        msg.replace(crate::comment_only::MARK, "")
    };
    if let Some(r) = red
        && is_same
    {
        full.push_str(&crate::repeat::block_text(repo, &notes, msg, r, &known)?);
    }
    if spent {
        full.push_str(&format!(
            "; its {} red gates (gate_tries) are used up",
            reds + 1
        ));
    }
    let msg = full.as_str();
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
        match red {
            Some(r) => json!({"cause": cause, "to": state, "reason": msg,
                "failed": r.failed, "tip": r.tip}),
            None => json!({"cause": cause, "to": state, "reason": msg}),
        },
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
