//! Who gets the CPU: the gate runs at normal priority with every core,
//! worker engines and the checks run for them below normal, told how many
//! cores to use (`AIQ_CORES`, and `worker_env` for a project's own tools).
//! Set at each start, so neither aiq's own priority nor a scheduled task's
//! decides it. The core count is a hint: nothing stops a tool ignoring it.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

/// The variable that says how many cores a job or a gate should use.
pub const CORES: &str = "AIQ_CORES";

/// Logical cores of this PC.
fn logical() -> u64 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u64)
}

/// The Windows priority class a process starts in. Its children inherit
/// below normal; a class given here wins over the parent's.
#[cfg(windows)]
fn class(c: &mut Command, low: bool) {
    use std::os::windows::process::CommandExt;
    const NORMAL: u32 = 0x20;
    const BELOW_NORMAL: u32 = 0x4000;
    c.creation_flags(if low { BELOW_NORMAL } else { NORMAL });
}

#[cfg(not(windows))]
fn class(_: &mut Command, _: bool) {}

/// The command of a gate step: normal priority, every core, without the
/// variables `drop` names (`worker_env_drop`).
pub fn gate(words: &[String], dir: &Path, drop: &str) -> Result<Command> {
    let mut c = crate::proc::command(words, dir)?;
    crate::proc::drops::apply(&mut c, drop);
    class(&mut c, false);
    c.env(CORES, logical().to_string());
    Ok(c)
}

/// The command of a worker's engine, or of a check run for it: below normal
/// priority, with the cores and variables of `cpu` (its job's data, made
/// by [`stamp`]). Off Windows `nice` lowers it, when there is one.
pub fn worker(words: &[String], dir: &Path, cpu: &Value) -> Result<Command> {
    let found = |p: &str| crate::agent::found(p, dir);
    let niced: Vec<String>;
    let words = match words.first() {
        Some(prog) if !cfg!(windows) && found("nice") && found(prog) => {
            niced = ["nice", "-n", "5"]
                .iter()
                .map(|w| w.to_string())
                .chain(words.iter().cloned())
                .collect();
            &niced
        }
        _ => words,
    };
    let mut c = crate::proc::command(words, dir)?;
    crate::proc::drops::apply(&mut c, cpu["drop"].as_str().unwrap_or(""));
    class(&mut c, true);
    let cores = share(
        logical(),
        cpu["slots"].as_u64().unwrap_or(1),
        cpu["cores"].as_u64().unwrap_or(0),
    );
    for (k, v) in pairs(cpu["env"].as_str().unwrap_or("")).unwrap_or_default() {
        c.env(k, v.replace("{cores}", &cores.to_string()));
    }
    c.env(CORES, cores.to_string());
    Ok(c)
}

/// The cores of one of `slots` workers: `set` when the project says, else
/// its part of half the PC, at least one.
fn share(logical: u64, slots: u64, set: u64) -> u64 {
    if set > 0 {
        set
    } else {
        (logical / 2 / slots.max(1)).max(1)
    }
}

/// `worker_env` as pairs: `NAME=value` words, double quotes around one with
/// spaces. The names aiq and ait use for a job cannot be set. A line that
/// does not fit is one Needs-you item, and workers run without it.
pub fn pairs(line: &str) -> std::result::Result<Vec<(String, String)>, String> {
    if line.trim().is_empty() {
        return Ok(Vec::new());
    }
    crate::proc::split(line)
        .map_err(|e| format!("worker_env: {}", e.message))?
        .into_iter()
        .map(|w| {
            let (k, v) = w
                .split_once('=')
                .filter(|(k, _)| !k.is_empty())
                .ok_or_else(|| format!("worker_env: '{w}' is not NAME=value"))?;
            let upper = k.to_uppercase();
            if ["AIQ_", "AIT_", "GATE_"]
                .iter()
                .any(|p| upper.starts_with(p))
            {
                return Err(format!("worker_env: aiq sets {k} itself"));
            }
            Ok((k.to_string(), v.to_string()))
        })
        .collect()
}

/// Writes into a new job's data what [`worker`] needs. `machine` is the
/// agent it was placed on: its slots share that PC's cores.
pub fn stamp(repo: &Repo, cfg: &Config, job: i64, machine: Option<&str>) -> Result<()> {
    let c = db::open()?;
    let slots = match (machine, crate::project::machine_cap()?) {
        (Some(m), _) => crate::machines::slots_of(m)?,
        (None, Some(cap)) => cap as u64,
        (None, None) => {
            let elsewhere: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM jobs WHERE project != ?1 AND kind != 'gate'
                     AND state IN ('starting', 'running')
                     AND json_extract(data, '$.machine') IS NULL",
                    params![repo.project],
                    |r| r.get(0),
                )
                .db()?;
            cfg.num("workers")? + u64::try_from(elsewhere).unwrap_or(0)
        }
    };
    let env = cfg.get("worker_env", "");
    let cpu = json!({"slots": slots, "cores": cfg.num("worker_cores")?, "env": env,
        "drop": cfg.get("worker_env_drop", "")});
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.cpu', json(?1)) WHERE id = ?2",
        params![cpu.to_string(), job],
    )
    .db()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workers_share_half_the_cores_and_each_gets_one() {
        assert_eq!(share(24, 6, 0), 2);
        assert_eq!(share(24, 2, 0), 6);
        assert_eq!(share(4, 6, 0), 1);
        assert_eq!(share(24, 0, 0), 12);
        assert_eq!(share(24, 6, 3), 3);
    }

    #[test]
    fn worker_env_is_pairs_and_never_aiqs_own_names() {
        let p = pairs("A_THREADS={cores} \"B=two words\"").unwrap();
        assert_eq!(p[0], ("A_THREADS".into(), "{cores}".into()));
        assert_eq!(p[1], ("B".into(), "two words".into()));
        assert_eq!(pairs(" ").unwrap(), vec![]);
        for bad in [
            "JUSTANAME",
            "=x",
            "AIQ_ISSUE=1",
            "ait_session=x",
            "GATE_X=1",
        ] {
            assert!(pairs(bad).is_err(), "{bad}");
        }
    }
}
