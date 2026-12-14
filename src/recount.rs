//! Older jobs' tokens counted again from their logs. Until 2026-12-14 a
//! job's tokens were its log's last `result` only: one stretch of a
//! session that paused and woke. A few jobs per tick, newest first (the
//! token ceiling reads the newest first builds), are counted again the way
//! every new job is ([`crate::worker::usage_of`]). A job whose log is gone
//! keeps its figure and is marked `tokens_partial`, so the ceiling leaves
//! it out. A log that cannot be read now (Windows sharing) is tried again.

use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;
use serde_json::{Value, json};

/// How many log bytes one pass reads at most.
const PASS_BYTES: u64 = 64 * 1024 * 1024;

/// Older jobs' subagent split and whole-job tokens, a few per tick.
pub fn pass(project: &str) -> Result<()> {
    crate::costs::backfill(project, 25)?;
    recount(project, 50)?;
    Ok(())
}

/// Counts again up to `limit` jobs recorded before whole-job tokens;
/// returns how many were settled.
pub fn recount(project: &str, limit: i64) -> Result<usize> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, json_extract(data, '$.log') FROM jobs
             WHERE project = ?1 AND ended IS NOT NULL
               AND json_extract(data, '$.engine') IS NOT NULL
               AND json_type(data, '$.engine_result.stretches') IS NULL
               AND json_extract(data, '$.tokens_partial') IS NULL
             ORDER BY id DESC LIMIT ?2",
        )
        .db()?;
    let todo = st
        .query_map(params![project, limit], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut read = 0u64;
    let mut done = 0;
    for (id, log) in todo {
        if read >= PASS_BYTES {
            break;
        }
        let path = std::path::Path::new(log.as_deref().unwrap_or(""));
        let text = if log.is_some() && path.is_file() {
            let Ok(t) = std::fs::read_to_string(path) else {
                continue;
            };
            read += t.len() as u64;
            Some(t)
        } else {
            None
        };
        let (tin, tout, keep) = match &text {
            Some(t) => crate::worker::usage_of(t),
            None => (None, None, Value::Null),
        };
        db::write(&c, |c| {
            match (tin, keep.is_object()) {
                (Some(tin), true) => c.execute(
                    "UPDATE jobs SET tokens_in = ?1, tokens_out = ?2,
                            data = json_set(data, '$.engine_result', json(?3))
                     WHERE id = ?4",
                    params![tin, tout.unwrap_or(0), merged(&keep).to_string(), id],
                ),
                // No log, or no usage in it: the figure stays, marked.
                _ => c.execute(
                    "UPDATE jobs SET data = json_set(data, '$.tokens_partial', json('true'))
                     WHERE id = ?1",
                    params![id],
                ),
            }
            .db()?;
            Ok(())
        })?;
        done += 1;
    }
    Ok(done)
}

/// The recounted record, marked as recounted.
fn merged(keep: &Value) -> Value {
    let mut k = keep.clone();
    k["recounted"] = json!(true);
    k
}
