//! A build that reads on and changes no file ([`crate::meter::limits`]).
//! The first time since its issue last moved on it is only told so, in its
//! own session and uncharged; the second time is a stop like any other.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events;
use crate::failcause::Cause;
use crate::jobs::end::{End, end};
use crate::launch::Resume;
use rusqlite::params;
use serde_json::{Value, json};

/// How the reason of a run that carries on after the warning starts.
const TOLD: &str = "you were stopped because no file changed";

/// Whether a run that goes on for `why` is one told it is stuck: it keeps
/// its session, whose context is what it needs to say what blocks it.
pub fn told(why: &str) -> bool {
    why.starts_with(TOLD)
}

/// Warns the stuck build `job` of `id`: the row of its next run, or `None`
/// when it was warned before.
pub fn warn(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    job: i64,
    lane: i64,
    next: Resume,
) -> Result<Option<Value>> {
    if warned(repo, id)? {
        return Ok(None);
    }
    let why = next.why.clone();
    end(job, End::Failed(Cause::Stuck, &why))?;
    let said = format!(
        "{TOLD} for a long time ({why}). First say in one or two lines what blocks you. Then \
         commit what holds and go on, or, when you cannot, leave a `question:` note or a handoff \
         and stop. The next such stop counts against this issue"
    );
    // Written first: a crash before the launch must not warn it twice.
    events::append(
        repo,
        Some(id),
        "build",
        "warned",
        json!({"job": job, "reason": why, "cause": Cause::Stuck.word()}),
    )?;
    let next = Resume { why: said, ..next };
    let mut row = crate::launch::launch(ait, repo, cfg, id, lane, Some(&next))?;
    row["state"] = json!("resumed");
    row["reason"] = json!(why);
    Ok(Some(row))
}

fn warned(repo: &Repo, id: &str) -> Result<bool> {
    let since = crate::stops::since(repo, id)?;
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND issue = ?2 AND seq > ?3
             AND kind = 'build' AND to_state = 'warned'",
            params![repo.project, id, since],
            |r| r.get(0),
        )
        .db()?;
    Ok(n > 0)
}

/// What the session a run goes on in has already read: nothing for a new
/// session, or for new work (a rework) in an old one.
pub fn read_before(next: Option<&Resume>, same_session: bool) -> Result<i64> {
    let Some(r) = next.filter(|r| same_session && !crate::rework::is_work(&r.why)) else {
        return Ok(0);
    };
    let Some(from) = r.from else { return Ok(0) };
    let c = db::open()?;
    c.query_row(
        "SELECT COALESCE(tokens_in, 0) + COALESCE(json_extract(data, '$.ceiling_from'), 0)
         FROM jobs WHERE id = ?1",
        params![from],
        |r| r.get(0),
    )
    .db()
}
