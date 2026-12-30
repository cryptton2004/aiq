//! The one place a job gets its final state. A failed or interrupted job
//! always names its cause (crate::failcause), so no end can be written
//! without one. The first cause, reason and end time written stay.

use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::failcause::Cause;
use rusqlite::{Connection, params};

/// How a job ended.
#[derive(Debug, Clone, Copy)]
pub enum End<'a> {
    Ok,
    /// Its answer was for a submission that is no longer the issue's.
    Stale,
    Failed(Cause, &'a str),
    Interrupted(Cause, &'a str),
}

/// Ends `job`.
pub fn end(job: i64, how: End) -> Result<()> {
    let c = db::open()?;
    end_on(&c, job, how)
}

/// [`end`] inside the caller's write.
pub fn end_on(c: &Connection, job: i64, how: End) -> Result<()> {
    let (state, cause) = match how {
        End::Ok => ("ok", None),
        End::Stale => ("stale", None),
        End::Failed(c, why) => ("failed", Some((c, why))),
        End::Interrupted(c, why) => ("interrupted", Some((c, why))),
    };
    c.execute(
        "UPDATE jobs SET state = ?1, ended = COALESCE(ended, ?2) WHERE id = ?3",
        params![state, now_i64(), job],
    )
    .db()?;
    if let Some((cause, why)) = cause {
        c.execute(
            "UPDATE jobs SET data = json_set(COALESCE(data, '{}'), '$.fail_cause', ?1,
             '$.fail_why', ?2) WHERE id = ?3 AND json_extract(data, '$.fail_cause') IS NULL",
            params![cause.word(), why, job],
        )
        .db()?;
    }
    Ok(())
}
