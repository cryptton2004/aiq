//! What a red of one member alone means for it: a gate of itself, or the
//! reruns that settled a batch's red on it ([`super::settle`]). Main, the
//! machine and known flaky tests are ruled out before it is charged.

use super::{Member, fresh, red_sig, settle};
use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::integrate::{self, waiting};
use crate::jobs;
use crate::redgate::{Class, Diagnosis};
use serde_json::Value;
use std::rc::Rc;

/// The red of `m` on `main`.
pub struct Red<'a> {
    pub m: &'a Rc<Member>,
    pub main: &'a str,
    /// The gated tree: the member's own, or the batch's.
    pub tree: &'a str,
    /// Reruns proved it, no gate of the member alone.
    pub proven: bool,
    pub msg: String,
    pub class: Class,
    pub failed: Vec<String>,
    pub explained: bool,
    pub diag: Diagnosis,
}

/// Judges `red`; its row goes to `rows`. False when the pass ends here
/// because main itself is red (the rest waits too).
pub fn judge(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    red: Red,
    todo: &mut Vec<Rc<Member>>,
    rows: &mut Vec<Value>,
) -> Result<bool> {
    let Red {
        m,
        main,
        tree,
        proven,
        mut msg,
        mut class,
        failed,
        explained,
        diag,
    } = red;
    // A commit submitted meanwhile is gated instead: this red says nothing
    // about it.
    if !fresh::judged(ait, repo, cfg, m, todo, rows)? {
        return Ok(true);
    }
    // The same tests failed on an earlier real run of this same change: no
    // second free retry (crate::repro).
    let one = [m.id.clone()];
    if class != Class::Branch
        && crate::repro::eligible(&class)
        && crate::redgate::others(&diag, &one).is_none()
        && crate::repro::again(repo, &m.id, &m.auth.tip, &failed)?
    {
        msg = format!(
            "the same tests failed again on the same commit of {} ({}): {msg}",
            m.id,
            failed.join(", ")
        );
        class = Class::Branch;
    }
    let run = crate::repro::job(repo)?;
    if let Some(why) = crate::mainred::after_red(
        ait,
        repo,
        cfg,
        &m.id,
        &m.auth.tip,
        main,
        tree,
        explained,
        matches!(class, Class::Branch | Class::Suspect(..)),
        &red_sig(&diag),
        proven.then_some(failed.as_slice()),
    )? {
        // Nobody is charged. Main itself is red: the rest waits too. Main
        // not asked yet: the red may be this one's, which is gated alone
        // from now on, and the rest goes on.
        rows.push(waiting(&m.id, "waiting", &why));
        if !crate::mainred::settled(repo)? {
            fresh::mark_alone(repo, m)?;
            return Ok(true);
        }
        rows.extend(todo.drain(..).map(|r| waiting(&r.id, "waiting", &why)));
        return Ok(false);
    }
    // Main may have been gated for that: minutes, again.
    if !fresh::judged(ait, repo, cfg, m, todo, rows)? {
        return Ok(true);
    }
    // Main is not to blame, so a flaky test here is a flake.
    crate::flaky::bug::after_red(ait, repo, cfg, &failed)?;
    if !proven {
        let tip = [(m.id.clone(), m.auth.tip.clone())];
        crate::repro::seen(repo, &tip, &failed, &class, run)?;
    }
    if class != Class::Branch
        && let Some(row) =
            crate::redgate::not_charged(repo, &m.id, &m.auth.tip, tree, &msg, &class)?
    {
        // The machine or a known flake, not the branch.
        rows.push(row);
        return Ok(true);
    }
    let msg = if matches!(class, Class::TimedOut(_)) {
        crate::timeout::twice(&msg)
    } else {
        msg
    };
    let red = crate::repeat::Red {
        failed: &failed,
        tip: &m.auth.tip,
        main,
    };
    let row = integrate::rework_red(ait, repo, cfg, &m.id, &msg, &red)?;
    if !proven {
        jobs::charged(repo, tree)?;
    }
    settle::answered(repo, m, true)?;
    rows.push(row);
    Ok(true)
}
