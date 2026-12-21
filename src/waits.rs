//! Waits a machine settles (the 2026-12-03 DOC-9-15 incident: a worker
//! finished all but a check that needs DOC-9-10 on main, and asked the
//! owner to answer once that merge landed).
//!
//! A worker that can finish only after another issue is done writes
//! `ait note <ID> "wait: <OTHER-ID> <why>"` and stops. aiq then:
//!
//! - gives the claim back and links `<ID> needs <OTHER-ID>` in ait, so the
//!   issue holds no claim and `ait next` does not offer it while it waits;
//! - never lists it for the owner (it is not blocked: nobody has to act);
//! - once `<OTHER-ID>` is done, builds it again in its builder's session,
//!   told that the issue it waited for is on main.
//!
//! A wait on an issue that was dropped, or does not exist, goes to the
//! owner instead: nothing else will settle it.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::events;
use crate::landed::OnMain;
use serde_json::{Value, json};

/// Notes of an issue, oldest first.
fn notes(show: &Value) -> Vec<&str> {
    show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
        .collect()
}

/// The words of `text` shaped like issue ids (`DOC-9-10`, `APP-12`),
/// trailing punctuation taken off, in order.
pub fn issue_ids(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-'))
        .filter(|w| {
            let mut parts = w.split('-');
            let head = parts.next().unwrap_or("");
            let rest: Vec<&str> = parts.collect();
            head.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && head
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                && !rest.is_empty()
                && rest
                    .iter()
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        })
        .map(str::to_string)
        .collect()
}

/// The issue id a `wait:` note names: its first word shaped like an id.
pub fn target(note: &str) -> Option<String> {
    issue_ids(note.trim_start_matches("wait:"))
        .into_iter()
        .next()
}

/// The open wait of an issue: its last `wait:` note naming an issue, with
/// no `answer:` or `submitted ` note after it. (issue waited on, note)
pub fn open_wait(show: &Value) -> Option<(String, String)> {
    let n = notes(show);
    let at = n.iter().rposition(|b| b.starts_with("wait:"))?;
    if n[at + 1..]
        .iter()
        .any(|b| b.starts_with("answer:") || b.starts_with("submitted "))
    {
        return None;
    }
    Some((target(n[at])?, n[at].to_string()))
}

/// The issue waited on is settled once its work is on main, by git
/// ([`crate::landed::on_main`]), not when ait merely says done.
fn settled(repo: &Repo, cfg: &Config, target: &str, state: &str) -> Result<OnMain> {
    crate::landed::on_main(repo, cfg, target, state)
}

/// After a worker stopped with an open wait on `target` that is not done
/// yet: its claim is given back and ait is told the issue needs `target`.
/// `None` when `target` is already done (the build goes on as usual).
#[allow(clippy::too_many_arguments)]
pub fn park(
    ait: &Ait,
    me: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    job: i64,
    target: &str,
) -> Result<Option<Value>> {
    let state = match ait.show(target) {
        Ok(t) => t["issue"]["state"].as_str().unwrap_or("").to_string(),
        Err(_) => String::new(),
    };
    let landed = settled(repo, cfg, target, &state)?;
    if matches!(landed, OnMain::Yes(_)) {
        return Ok(None);
    }
    let show = ait.show(id)?;
    if show["claim"]["session"] == me_session(me) && show["claim"]["status"] == "live" {
        me.call(&["release", id])?;
    }
    if let Some(why) = unsettleable(ait, id, target, &state)? {
        return Ok(Some(
            json!({"issue": id, "job": job, "state": "blocked", "reason": why}),
        ));
    }
    // ait keeps it out of `next` until `target` is done. A link that is
    // there already, or would close a cycle, is not an error here.
    let linked = ait.call(&["link", id, "needs", target]).is_ok();
    let reason = format!(
        "waits for {target} to land on main ({}); it is built again in its session then",
        landed.words()
    );
    events::append(
        repo,
        Some(id),
        "build",
        "waiting",
        json!({"job": job, "on": target, "linked": linked, "reason": reason}),
    )?;
    Ok(Some(
        json!({"issue": id, "job": job, "state": "waiting", "on": target, "reason": reason}),
    ))
}

fn me_session(me: &Ait) -> Value {
    json!(me.session_name())
}

/// A wait nothing will settle (the issue waited on was dropped, or does not
/// exist): blocked for the owner, with the reason.
fn unsettleable(ait: &Ait, id: &str, target: &str, state: &str) -> Result<Option<String>> {
    let why = match state {
        "" => format!("its builder waits for {target}, which does not exist"),
        "dropped" => format!("its builder waits for {target}, which was dropped"),
        _ => return Ok(None),
    };
    ait.state(id, "blocked", &format!("{why} wake: owner"))?;
    Ok(Some(why))
}

/// Why a ready issue is not built yet: it waits on an issue not yet done
/// (a `wait:` note, or [`crate::deps::unmet`]). A wait nothing will
/// settle is blocked for the owner here.
pub fn waiting(ait: &Ait, repo: &Repo, cfg: &Config, id: &str) -> Result<Option<String>> {
    let show = ait.show(id)?;
    // A wait note first: one nothing will settle goes to the owner, even
    // when ait still counts the link aiq made for it.
    if let Some(why) = note_wait(ait, repo, cfg, id, &show)? {
        return Ok(Some(why));
    }
    crate::deps::unmet(ait, &show)
}

/// [`waiting`]'s part for an open `wait:` note.
pub fn note_wait(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    show: &Value,
) -> Result<Option<String>> {
    let Some((target, _)) = open_wait(show) else {
        return Ok(None);
    };
    let state = match ait.show(&target) {
        Ok(t) => t["issue"]["state"].as_str().unwrap_or("").to_string(),
        Err(_) => String::new(),
    };
    let landed = settled(repo, cfg, &target, &state)?;
    if matches!(landed, OnMain::Yes(_)) {
        return Ok(None);
    }
    if let Some(why) = unsettleable(ait, id, &target, &state)? {
        return Ok(Some(why));
    }
    Ok(Some(format!(
        "waits for {target} to land on main ({})",
        landed.words()
    )))
}

/// The issue a ready issue waited on, once it is done: the build that
/// follows resumes the builder's session with this reason.
pub fn resume_reason(ait: &Ait, repo: &Repo, cfg: &Config, show: &Value) -> Option<String> {
    let (target, note) = open_wait(show)?;
    let t = ait.show(&target).ok()?;
    let landed = settled(
        repo,
        cfg,
        &target,
        t["issue"]["state"].as_str().unwrap_or(""),
    )
    .ok()?;
    matches!(landed, OnMain::Yes(_)).then(|| {
        format!(
            "{target} is done and {}, so what you waited for is on main ({note}). \
             Merge main into your branch, then finish the rest.",
            landed.words()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_names_the_issue_it_waits_for() {
        assert_eq!(
            target("wait: DOC-9-10 merged, its docs check needs it").as_deref(),
            Some("DOC-9-10")
        );
        assert_eq!(
            target("wait: until 'Merge APP-12' is on main").as_deref(),
            Some("APP-12")
        );
        assert_eq!(target("wait: a bit"), None);
        let show =
            |n: &[&str]| json!({"notes": n.iter().map(|b| json!({"body": b})).collect::<Vec<_>>()});
        assert_eq!(
            open_wait(&show(&["wait: DOC-9-10 merged"])).map(|w| w.0),
            Some("DOC-9-10".to_string())
        );
        assert!(open_wait(&show(&["wait: DOC-9-10", "submitted abc"])).is_none());
        assert!(open_wait(&show(&["wait: DOC-9-10", "answer: go on"])).is_none());
    }
}
