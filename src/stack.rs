//! A branch built on another issue's branch that has not landed. aiq finds
//! it by the commits other issues submitted (kv `submitted-commit:<sha>`)
//! in `main..tip`. The upper issue is reviewed on its own part, never
//! lands before what it carries, and is charged for its own part only.
//! Work that was squashed or cherry-picked from another issue is not
//! recognised: it counts as the branch's own.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::integrate::{self, Member};
use crate::reconcile::{self, short};
use crate::{events, git};
use rusqlite::params;
use serde_json::{Value, json};
use std::rc::Rc;

/// A submitted commit of another unlanded issue that a branch carries: its
/// newest, and any the newest does not contain (work it has replaced).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Below {
    pub issue: String,
    pub sha: String,
}

const COMMIT: &str = "submitted-commit:";
const WAIT: &str = "stack_wait:";

/// Keeps that `id` submitted `sha`. The first to submit a commit owns it.
pub fn submitted(repo: &Repo, id: &str, sha: &str) -> Result<()> {
    let c = db::open()?;
    let key = format!("{COMMIT}{sha}");
    if db::kv_get(&c, &repo.project, &key)?.is_none() {
        c.execute(
            "INSERT INTO kv(project, key, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(project, key) DO NOTHING",
            params![repo.project, key, id],
        )
        .db()?;
    }
    Ok(())
}

/// At the start of a pass over the issues in review: their submissions are
/// known before any branch is read, and the waits of issues that left
/// review go.
pub fn sweep(ait: &Ait, repo: &Repo, issues: &[Value]) -> Result<()> {
    for i in issues {
        let id = i["id"].as_str().unwrap_or("");
        // An issue ait cannot show gets its error row from its own check.
        if let Ok(show) = ait.show(id)
            && let Some(s) = integrate::submitted(repo, &show)?
        {
            submitted(repo, id, &s.sha)?;
        }
    }
    for (id, _) in standing(repo)? {
        if !issues.iter().any(|i| i["id"] == id.as_str()) {
            clear(repo, &id)?;
        }
    }
    Ok(())
}

/// What `tip`, the work of `id`, carries of other issues that `main` does
/// not have yet: per issue its newest submitted commit, and each one that
/// is no part of a newer.
pub fn below(repo: &Repo, id: &str, main: &str, tip: &str) -> Result<Vec<Below>> {
    let range = format!("{main}..{tip}");
    let all = git::ok(&repo.root, &["rev-list", "--topo-order", &range])?;
    let c = db::open()?;
    let mut out: Vec<Below> = Vec::new();
    for sha in all.lines().map(str::trim) {
        let owner = db::kv_get(&c, &repo.project, &format!("{COMMIT}{sha}"))?;
        let Some(issue) = owner.filter(|o| o != id) else {
            continue;
        };
        let mut part = false;
        for b in out.iter().filter(|b| b.issue == issue) {
            part = part || git::is_ancestor(&repo.root, sha, &b.sha)?;
        }
        if !part {
            out.push(Below {
                issue,
                sha: sha.to_string(),
            });
        }
    }
    Ok(out)
}

/// The commits of `below`, for [`crate::own`].
pub fn shas(below: &[Below]) -> Vec<String> {
    below.iter().map(|b| b.sha.clone()).collect()
}

/// How a carried commit's own issue stands.
enum Lower {
    /// It lands once its issue does (the issue's state).
    Waits(String),
    /// It will not land as it is: why, and what the upper branch does.
    Gone(String),
    /// Nothing aiq does lands it: the owner decides.
    Stuck(String),
}

fn lower(ait: &Ait, repo: &Repo, b: &Below) -> Result<Lower> {
    let (x, sha) = (&b.issue, short(&b.sha));
    let show = ait.show(x)?;
    let state = show["issue"]["state"].as_str().unwrap_or("");
    Ok(match state {
        "dropped" => Lower::Gone(format!(
            "it builds on {x}'s commit {sha}, and {x} was dropped: take {x}'s commits out of the \
             branch"
        )),
        "done" | "released" => Lower::Stuck(format!(
            "it builds on {x}'s commit {sha}; {x} is marked {state}, but main does not have that \
             commit"
        )),
        "in_review" => match integrate::submitted(repo, &show)? {
            Some(s) if !git::is_ancestor(&repo.root, &b.sha, &s.sha)? => Lower::Gone(format!(
                "it builds on {x}'s commit {sha}, which {x} has replaced by {}: merge that commit \
                 into the branch and take the old one out",
                short(&s.sha)
            )),
            _ => Lower::Waits("in review".into()),
        },
        _ => Lower::Waits(state.replace('_', " ")),
    })
}

/// Whether `from` is among what `b`'s issue itself carries, directly or
/// through others: neither can land first.
fn circle(ait: &Ait, repo: &Repo, main: &str, from: &str, b: &Below) -> Result<bool> {
    let mut todo = vec![b.issue.clone()];
    let mut seen: Vec<String> = Vec::new();
    while let Some(x) = todo.pop() {
        if seen.contains(&x) {
            continue;
        }
        let Some(s) = integrate::submitted(repo, &ait.show(&x)?)? else {
            seen.push(x);
            continue;
        };
        for l in below(repo, &x, main, &s.sha)? {
            if l.issue == from {
                return Ok(true);
            }
            todo.push(l.issue);
        }
        seen.push(x);
    }
    Ok(false)
}

/// What stands against gating the issue `id` in review on top of `below`,
/// as its row: it goes back, uncharged, when what it carries will never
/// land as it is; it waits for the owner when nothing aiq does helps.
/// `None`: the batch decides ([`missing`]).
pub fn against(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    below: &[Below],
) -> Result<Option<Value>> {
    let main = repo.main_ref(cfg);
    for b in below {
        match lower(ait, repo, b)? {
            Lower::Gone(why) => {
                clear(repo, id)?;
                let msg = format!("{why}; re-verify, submit again");
                return integrate::rework(ait, repo, cfg, id, "stack", &msg, false).map(Some);
            }
            Lower::Stuck(why) => return waits(repo, id, &b.issue, &why, true).map(Some),
            Lower::Waits(_) => {}
        }
        if circle(ait, repo, &main, id, b)? {
            let why = format!(
                "it and {x} carry each other's commits, so neither can land first: merge one \
                 branch into the other, submit that one, and drop the other issue",
                x = b.issue
            );
            return waits(repo, id, &b.issue, &why, true).map(Some);
        }
    }
    Ok(None)
}

/// The row of `m` when `base` (main, or main with the batch so far) lacks
/// something it carries.
pub fn missing(ait: &Ait, repo: &Repo, m: &Member, base: &str) -> Result<Option<Value>> {
    for b in &m.below {
        if git::is_ancestor(&repo.root, &b.sha, base)? {
            continue;
        }
        let state = match lower(ait, repo, b)? {
            Lower::Waits(s) => s,
            Lower::Gone(why) | Lower::Stuck(why) => why,
        };
        let why = format!("waits for {}, which it builds on ({state})", b.issue);
        return waits(repo, &m.id, &b.issue, &why, false).map(Some);
    }
    clear(repo, &m.id)?;
    Ok(None)
}

/// The row of a waiting issue, kept (kv) for `aiq status` and Waits on me;
/// an event when it is new.
fn waits(repo: &Repo, id: &str, on: &str, why: &str, owner: bool) -> Result<Value> {
    let v = json!({"on": on, "why": why, "owner": owner});
    let (key, text) = (format!("{WAIT}{id}"), v.to_string());
    let c = db::open()?;
    db::write(&c, |c| {
        if db::kv_get(c, &repo.project, &key)?.as_deref() != Some(text.as_str()) {
            db::kv_set(c, &repo.project, &key, &text)?;
            let data = json!({"waits_for": on, "reason": why});
            events::append_on(c, repo, Some(id), "stack", "waiting", data)?;
        }
        Ok(())
    })?;
    let mut row = integrate::waiting(id, "waiting", why);
    row["waits_for"] = json!(on);
    Ok(row)
}

fn clear(repo: &Repo, id: &str) -> Result<()> {
    db::open()?
        .execute(
            "DELETE FROM kv WHERE project = ?1 AND key = ?2",
            params![repo.project, format!("{WAIT}{id}")],
        )
        .db()?;
    Ok(())
}

/// The issues that wait for one they build on: `(issue, {on, why, owner})`.
pub fn standing(repo: &Repo) -> Result<Vec<(String, Value)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT substr(key, ?2), value FROM kv
             WHERE project = ?1 AND substr(key, 1, ?2 - 1) = ?3 ORDER BY key",
        )
        .db()?;
    let rows: Vec<(String, String)> = st
        .query_map(params![repo.project, WAIT.len() as i64 + 1, WAIT], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    Ok(rows
        .into_iter()
        .map(|(id, v)| (id, serde_json::from_str(&v).unwrap_or(Value::Null)))
        .collect())
}

/// The Waits on me items: stacks nothing aiq does can land.
pub fn items(repo: &Repo) -> Result<Vec<Value>> {
    Ok(standing(repo)?
        .into_iter()
        .filter(|(_, w)| w["owner"] == true)
        .map(|(id, w)| {
            let (on, why) = (
                w["on"].as_str().unwrap_or(""),
                w["why"].as_str().unwrap_or(""),
            );
            let headline = format!("{id} is built on {on}, which cannot land first");
            json!({"kind": "Stacked branches", "tone": "warn", "id": id, "title": "", "since": "",
                "ask": why, "headline": headline,
                "facts": [crate::waits_text::fact("What happened", why)],
                "change": "Nothing changes by itself; the item clears once the branches or the other issue change.",
                "why": "An issue never lands before the work it is built on, and aiq cannot tell which of the two you want.",
                "options": [{"label": "Open the Bridge", "link": "#bridge"}],
                "cmd": "aiq status"})
        })
        .collect())
}

/// Puts what an issue builds on before it; the others keep their place.
pub fn order(todo: &mut Vec<Rc<Member>>) {
    if todo.iter().all(|m| m.below.is_empty()) {
        return;
    }
    let mut left: Vec<Option<Rc<Member>>> = todo.drain(..).map(Some).collect();
    for i in 0..left.len() {
        place(&mut left, i, todo);
    }
}

fn place(left: &mut [Option<Rc<Member>>], i: usize, out: &mut Vec<Rc<Member>>) {
    let Some(m) = left[i].take() else { return };
    for b in &m.below {
        let at = left
            .iter()
            .position(|l| l.as_ref().is_some_and(|l| l.id == b.issue));
        if let Some(at) = at {
            place(left, at, out);
        }
    }
    out.push(m);
}

/// Why `tip` may not be submitted for `id`: it carries commits of another
/// issue that will not land as they are, or that were never submitted.
pub fn refusal(repo: &Repo, cfg: &Config, id: &str, tip: &str) -> Result<Option<String>> {
    let main = repo.main_ref(cfg);
    let carried = below(repo, id, &main, tip)?;
    if !carried.is_empty() {
        let ait = Ait::new(repo, cfg)?;
        for b in &carried {
            if let Lower::Gone(why) = lower(&ait, repo, b)? {
                return Ok(Some(why));
            }
        }
    }
    // What is left names its issue in the commit message, and that issue's
    // own branch has it too.
    let not: Vec<String> = carried.iter().map(|b| format!("^{}", b.sha)).collect();
    let range = format!("{main}..{tip}");
    let mut args = vec![
        "log",
        "--format=%H %(trailers:key=Issue-ID,valueonly,separator=%x20)",
        &range,
    ];
    args.extend(not.iter().map(String::as_str));
    for l in git::ok(&repo.root, &args)?.lines() {
        let Some((sha, other)) = l.split_once(' ') else {
            continue;
        };
        let other = other.trim();
        if other.is_empty() || other == id || other.contains(' ') {
            continue;
        }
        let branch = format!("refs/heads/{}", reconcile::task_branch(cfg, other));
        let theirs = match git::commit(&repo.root, &branch)? {
            Some(t) => git::is_ancestor(&repo.root, sha, &t)?,
            None => false,
        };
        if theirs {
            return Ok(Some(format!(
                "it carries {other}'s commit {}, which {other} never submitted: take it out, or \
                 record `ait note {id} \"wait: {other} <why>\"` and submit once {other} has",
                short(sha)
            )));
        }
    }
    Ok(None)
}

/// What the review brief says about the issues below, or nothing.
pub fn section(below: &[Below]) -> String {
    if below.is_empty() {
        return String::new();
    }
    let ids: Vec<String> = below
        .iter()
        .map(|b| format!("{} (`{}`)", b.issue, short(&b.sha)))
        .collect();
    format!(
        "This change is built on work that is reviewed on its own and lands before it: {}. The \
         diff leaves that work out. A fault that is only in those commits is not this issue's: do \
         not fail it for one.\n\n",
        ids.join(", ")
    )
}
