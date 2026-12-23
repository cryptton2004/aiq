//! Gate next: the owner's mark on an issue in review (`aiq gate-next`). It
//! only sorts. A marked issue passes every check any other does, is gated
//! alone, oldest mark first, and never stops a running gate. After
//! [`IN_A_ROW`] marked gates one ordinary batch goes. A mark lives in
//! aiq.db and ends when its issue leaves review.

use super::Member;
use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use crate::integrate::{self, Prep};
use crate::output::Output;
use rusqlite::params;
use serde_json::{Value, json};
use std::rc::Rc;

const MARK: &str = "gate_next:";
const STREAK: &str = "gate_next_in_a_row";
/// Marked gates in a row before an ordinary batch that waits goes first.
const IN_A_ROW: u32 = 2;

/// The marked issues, oldest mark first.
pub fn marks(repo: &Repo) -> Result<Vec<String>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT substr(key, ?2) FROM kv WHERE project = ?1 AND substr(key, 1, ?2 - 1) = ?3
             ORDER BY CAST(value AS INTEGER), key",
        )
        .db()?;
    st.query_map(params![repo.project, MARK.len() as i64 + 1, MARK], |r| {
        r.get(0)
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// Ends the marks of issues that are no longer in review (`issues`): they
/// landed, went back to their builder, or were dropped.
pub fn sweep(repo: &Repo, issues: &[Value]) -> Result<()> {
    for id in marks(repo)? {
        if !issues.iter().any(|i| i["id"] == id.as_str()) {
            unmark(repo, &id, "ended", "it left review")?;
        }
    }
    Ok(())
}

fn unmark(repo: &Repo, id: &str, to: &str, why: &str) -> Result<bool> {
    let c = db::open()?;
    db::write(&c, |c| {
        let n = c
            .execute(
                "DELETE FROM kv WHERE project = ?1 AND key = ?2",
                params![repo.project, format!("{MARK}{id}")],
            )
            .db()?;
        if n > 0 {
            let data = json!({"reason": why});
            events::append_on(c, repo, Some(id), "gate-next", to, data)?;
        }
        Ok(n > 0)
    })
}

/// Puts the round's first issue at the front of `todo`: the oldest mark, or
/// an ordinary one when marked gates had their turns. Returns the marks.
pub fn order(repo: &Repo, todo: &mut Vec<Rc<Member>>) -> Result<Vec<String>> {
    let marks = marks(repo)?;
    let marked = |m: &Rc<Member>| marks.contains(&m.id);
    if marks.is_empty() || !todo.iter().any(marked) {
        return Ok(marks);
    }
    let c = db::open()?;
    let row = streak(&c, repo)?;
    if row >= IN_A_ROW && !todo.iter().all(marked) {
        // Stable: ordinary issues keep their order, marked ones go last.
        todo.sort_by_key(|m| marked(m));
    } else if let Some(at) = marks
        .iter()
        .find_map(|id| todo.iter().position(|m| m.id == *id))
    {
        let m = todo.remove(at);
        todo.insert(0, m);
    }
    Ok(marks)
}

fn streak(c: &rusqlite::Connection, repo: &Repo) -> Result<u32> {
    Ok(db::kv_get(c, &repo.project, STREAK)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// Counts a gate that ran for `ids`.
pub fn gated(repo: &Repo, ids: &[String], marks: &[String]) -> Result<()> {
    let c = db::open()?;
    let row = streak(&c, repo)?;
    let now = match ids {
        [id] if marks.contains(id) => row.saturating_add(1),
        _ => 0,
    };
    if now != row {
        db::kv_set(&c, &repo.project, STREAK, &now.to_string())?;
    }
    Ok(())
}

/// The marked issue that became ready for its gate after this pass chose
/// its `members`: the pass ends so the next one can take it first.
pub fn overtaken(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    members: &[String],
) -> Result<Option<String>> {
    for id in marks(repo)? {
        if members.contains(&id) {
            continue;
        }
        let queued = crate::reconcile::queued_ids(repo, cfg)?;
        if let Prep::Ready(_) = integrate::prepare(ait, repo, cfg, &id, &queued)? {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// `aiq gate-next <ID> [--off]` and its button: the owner's alone.
pub fn set(repo: &Repo, cfg: &Config, id: &str, on: bool) -> Result<Value> {
    if std::env::var("AIQ_JOB_TOKEN").is_ok_and(|v| !v.is_empty()) {
        return Err(AiqError::new(
            "REFUSED",
            "aiq gate-next is the owner's: a worker never moves its work ahead",
        ));
    }
    if !on {
        if !unmark(repo, id, "off", "the owner took the mark off")? {
            return Err(AiqError::new(
                "NOTHING_TO_DO",
                format!("{id} is not marked to be gated next"),
            )
            .next("aiq status"));
        }
        return Ok(json!({"issue": id, "gate_next": false}));
    }
    let show = Ait::new(repo, cfg)?.show(id)?;
    let state = show["issue"]["state"].as_str().unwrap_or("");
    if state != "in_review" {
        return Err(AiqError::new(
            "REFUSED",
            format!("{id} is {state}: only an issue in review can be gated next"),
        )
        .next(format!(
            "aiq delegate {id} --now builds it ahead of the rest; mark it once it is in review"
        )));
    }
    let c = db::open()?;
    db::write(&c, |c| {
        let n = c
            .execute(
                "INSERT INTO kv(project, key, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT(project, key) DO NOTHING",
                params![
                    repo.project,
                    format!("{MARK}{id}"),
                    events::now_i64().to_string()
                ],
            )
            .db()?;
        if n > 0 {
            let data = json!({"reason": format!("gate {id} next")});
            events::append_on(c, repo, Some(id), "gate-next", "on", data)?;
        }
        Ok(())
    })?;
    let ahead = marks(repo)?.iter().take_while(|m| *m != id).count();
    Ok(json!({"issue": id, "gate_next": true, "ahead": ahead}))
}

pub fn cmd(repo: &Repo, cfg: &Config, id: &str, on: bool) -> Result<Output> {
    let v = set(repo, cfg, id, on)?;
    let text = if on {
        let ahead = v["ahead"].as_u64().unwrap_or(0);
        let after = match ahead {
            0 => String::new(),
            n => format!(", after {n} marked before it"),
        };
        format!(
            "{id} is gated next, alone, once its reviews and proof hold{after}; a running gate \
             finishes first\nNEXT: aiq status"
        )
    } else {
        format!("{id} waits its ordinary turn again")
    };
    Ok(Output::new(v, text))
}

/// The issues in review with their button, for the Gate page.
pub fn rows(repo: &Repo, issues: &[Value]) -> Result<Vec<Vec<Value>>> {
    let marks = marks(repo)?;
    issues
        .iter()
        .filter(|i| i["type"] != "review")
        .map(|i| {
            let id = i["id"].as_str().unwrap_or("");
            let on = marks.iter().any(|m| m == id);
            let (turn, label, act) = if on {
                ("next, alone", "Ordinary turn", "gate_next_off")
            } else {
                ("ordinary", "Gate next", "gate_next")
            };
            let (running, last) = crate::landnow::shown(repo, id)?.unwrap_or_default();
            let land = if running {
                json!("landing now")
            } else {
                crate::controls::button("Land now", "land_now", id)
            };
            Ok(vec![
                json!(id),
                i["title"].clone(),
                json!(turn),
                crate::controls::button(label, act, id),
                land,
                json!(if running { String::new() } else { last }),
            ])
        })
        .collect()
}
