//! What a job may ask of aiq. A process started for a job (an engine, a
//! gate, a check) carries `AIQ_JOB_TOKEN`; with it set, only the commands
//! listed here run. The list names what is allowed, so a new command is the
//! owner's until someone adds it. A job runs as the owner's account: this
//! stops mistakes and self-approval, not a hostile process.

use crate::args::Args;
use crate::db;
use crate::error::{AiqError, Result};
use rusqlite::{OptionalExtension, params};
use serde_json::json;

/// The variable every process started for a job carries.
pub const TOKEN: &str = "AIQ_JOB_TOKEN";

/// This process's job token, when a job started it.
pub fn token() -> Option<String> {
    std::env::var(TOKEN).ok().filter(|v| !v.is_empty())
}

/// Refuses `a` when a job asks for what is the owner's.
pub fn check(a: &Args) -> Result<()> {
    let Some(token) = token() else {
        return Ok(());
    };
    if allowed(a) {
        return Ok(());
    }
    // Best effort: the refusal stands whether or not it can be recorded.
    let _ = record(&token, &a.command);
    Err(AiqError::new(
        "REFUSED",
        format!("aiq {} is the owner's: a worker never runs it", a.command),
    ))
}

/// Commands that only read, and `worker`, which checks the token itself.
fn allowed(a: &Args) -> bool {
    let bare = || a.exactly_at_most(0, "").is_ok();
    let lists = || matches!(a.exactly_at_most(1, ""), Ok([w]) if w == "list");
    match a.command.as_str() {
        "status" | "log" | "stats" | "lint-prompts" | "trial" | "replay" | "worker" => true,
        "price" | "workers" | "machines" => bare(),
        "project" | "marker" => lists(),
        _ => false,
    }
}

fn record(token: &str, command: &str) -> Result<()> {
    use db::Db;
    let c = db::open()?;
    let job: Option<(i64, String, Option<String>)> = c
        .query_row(
            "SELECT id, project, issue FROM jobs WHERE token = ?1",
            params![token],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .db()?;
    if let Some((id, project, issue)) = job {
        let data = json!({"command": command, "job": id});
        crate::events::append_for(&project, issue.as_deref(), "owner-only", "refused", data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::allowed;
    use crate::args::Args;

    #[test]
    fn a_job_reads_and_changes_nothing() {
        let ok = |line: &str| {
            let raw: Vec<String> = line.split(' ').map(str::to_string).collect();
            allowed(&Args::parse(&raw).unwrap())
        };
        for l in [
            "status",
            "log 3",
            "workers",
            "price",
            "project list",
            "worker 3",
        ] {
            assert!(ok(l), "{l}");
        }
        for l in [
            "allow A-1",
            "land x",
            "regate A-1",
            "unpark A-1",
            "workers 9",
            "price m 1 2",
            "project remove x",
            "machines forget x",
            "update",
            "tick",
            "nosuch",
        ] {
            assert!(!ok(l), "{l}");
        }
    }
}
