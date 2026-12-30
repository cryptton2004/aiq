//! A red gate as integration reads it: its reason and whose fault it was,
//! from its output, the project's gate history and the rerun of its failed
//! tests ([`super::rerun`]), which wins where it could decide.

use super::{Outcome, Tree, rerun};
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::redgate::Class;
use rusqlite::params;

/// Whether the gate of `tree` ran on this PC (an agent's is named).
fn local_gate(repo: &Repo, tree: &str) -> Result<bool> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, &format!("gate_place:{tree}"))?.is_none_or(|m| m.is_empty()))
}

/// A red gate as integration reads it: the reason with the failing step and
/// its first error, and whose fault it was (`redgate`).
pub fn red(
    repo: &Repo,
    cfg: &Config,
    t: &Tree,
    code: Option<i32>,
    hung: bool,
    failed: &[String],
    log: &std::path::Path,
) -> Result<Outcome> {
    let minutes = cfg.num("gate_timeout_minutes")?;
    let results = log.parent().map(|d| d.join("results"));
    let strip = repo.gate_worktree(cfg).to_string_lossy().to_string();
    let diag = crate::redgate::diagnose(log, results.as_deref(), &strip);
    let flaky = crate::measures::flaky_tests(&repo.project)?;
    let hung = hung && code.is_none();
    let mut class = if hung {
        Class::Hung
    } else {
        let words = crate::redwords::configured(&cfg.get("environment_words", ""));
        let reported = crate::diagnose::reported(results.as_deref());
        crate::redgate::classify_with(
            &diag,
            failed,
            &flaky,
            code.is_none(),
            &words,
            reported.as_deref(),
        )
    };
    // The failed tests were run again on the same tree: that says more than
    // any rule below, which guess from one run.
    let again = rerun::kept(repo, t.tree)?;
    if matches!(class, Class::Branch | Class::Flake(..)) {
        match again {
            rerun::Word::Failed => class = Class::Branch,
            rerun::Word::Passed => {
                class = Class::Flake(failed.to_vec(), crate::redgate::signature(&diag.errors));
            }
            rerun::Word::None => {}
        }
    }
    let settled = again == rerun::Word::Passed && matches!(class, Class::Flake(..));
    let changed = changed_paths(repo, t);
    // The failure names a file this change touched (a test whose input is
    // the whole tree, 2026-12-07): the branch's, never a flake.
    let named = crate::redgate::names_changed(&diag.evidence, &changed);
    if !settled && matches!(class, Class::Flake(..)) && named.is_some() {
        class = Class::Branch;
    }
    if !settled
        && let Some(b) = crate::broken::class(repo, cfg, t, failed, named.is_some(), &class)?
    {
        class = b;
    }
    // The gate ran through a memory peak on this PC: the machine's, once
    // per tip (crate::crashpeak).
    if class == Class::Branch
        && named.is_none()
        && local_gate(repo, t.tree)?
        && let Some(why) = crate::crashpeak::machine(
            repo,
            t,
            failed,
            &diag,
            crate::gatemem::floor_mb(cfg)?,
            || passing_on_main(repo, cfg, failed, &changed),
        )?
    {
        class = Class::Environment(why);
    }
    if class == Class::Branch {
        if let Some(why) = crate::redgate::others(&diag, t.members) {
            class = Class::Others(why);
        } else if named.is_none()
            && again == rerun::Word::None
            && crate::redgate::suspect(
                failed,
                &passing_on_main(repo, cfg, failed, &changed)?,
                code.is_none(),
            )
        {
            class = Class::Suspect(failed.to_vec(), crate::redgate::signature(&diag.errors));
        } else if code.is_none() && failed.is_empty() && diag.step.is_none() {
            // Stopped at the time limit with nothing else wrong: slow, not
            // yet the branch's (gated once more, alone, before a charge).
            class = Class::TimedOut(minutes);
        }
    }
    let head = if hung {
        let m = cfg.num("gate_hang_minutes")?;
        format!("the gate hung (no CPU use for {m} minutes) and aiq stopped it")
    } else {
        crate::redgate::red_text(&diag, code, failed, minutes)
    };
    // A gate stopped at its limit through a peak says what else was there.
    let peak = if matches!(class, Class::TimedOut(_)) && local_gate(repo, t.tree)? {
        crate::gatemem::peak_during(&repo.project, t.tree, crate::gatemem::floor_mb(cfg)?)?
    } else {
        None
    };
    let peak = peak.map_or(String::new(), |p| format!(" ({p})"));
    let msg = format!(
        "{head}{peak}; main is unchanged; the gate's log is {}",
        log.display()
    );
    Ok(Outcome::Red {
        msg,
        diag,
        class,
        failed: failed.to_vec(),
        explained: named.is_some(),
    })
}

/// The paths the gated change touches (main to the merged tree).
pub fn changed_paths(repo: &Repo, t: &Tree) -> Vec<String> {
    let range = format!("{}..{}", t.main, t.merge);
    crate::git::run(
        &repo.root,
        &["diff", "--name-only", "-z", "--no-renames", &range],
    )
    .ok()
    .filter(|r| r.ok)
    .map(|r| crate::git::split_z(&r.stdout))
    .unwrap_or_default()
}

/// Of the `failed` tests, those that passed on one of main's last
/// `flaky_main_gates` green gates and that name no file the gated change
/// touches (`changed`).
fn passing_on_main(
    repo: &Repo,
    cfg: &Config,
    failed: &[String],
    changed: &[String],
) -> Result<Vec<String>> {
    let gates = cfg.num("flaky_main_gates")?;
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT passed_keys FROM gates WHERE project = ?1 AND result = 'green'
             ORDER BY finished DESC LIMIT ?2",
        )
        .db()?;
    let passed: Vec<String> = st
        .query_map(params![repo.project, gates as i64], |r| {
            r.get::<_, String>(0)
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?
        .iter()
        .map(|p| crate::passed::decode(&c, &repo.project, p))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    Ok(failed
        .iter()
        .filter(|f| passed.contains(f) && !crate::mainred::touches(f, changed))
        .cloned()
        .collect())
}
