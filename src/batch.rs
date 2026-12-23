//! Batches (design §4, slice S4): up to `batch_max` reviewed issues land in
//! one gate.
//!
//! - **Building:** the members, in ait's order, are merged one after another
//!   onto main as a chain of one proof merge per issue; the last merge's
//!   tree is what the gate runs on and what main receives. A member that
//!   conflicts with main is sent back for rework; one that conflicts only
//!   with an earlier member waits for the next round, and nothing is
//!   written on it.
//! - **Splitting:** when a batch is not green, the member the failure points
//!   at ([`culprit`]), else the oldest, is gated alone on main. Green, it is
//!   published at once and the rest is batched again; red, it is refused and
//!   the rest goes on together.
//!   An issue is charged only for a red gate of itself alone, never for a
//!   batch's result.
//! - **Alone after its own red:** an issue whose own gate went red and was
//!   charged is gated alone until it goes green; the rest batch without it.
//! - **Publishing:** all or nothing, as one move of main onto the chain.

pub mod culprit;
pub mod fresh;
pub mod next;

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::gate::{self, Candidate};
use crate::integrate::{self, Member, waiting};
use crate::reconcile;
use crate::{events, git, jobs, proof};
use rusqlite::params;
use serde_json::{Value, json};
use std::rc::Rc;

/// Whether `id`'s last gate of itself alone went red and was charged to
/// it, with no green gate (or cached green) of it since. Such an issue is
/// gated alone until it goes green: a batch red says nothing about any one
/// member, but a charged solo red does, and batching it again only takes
/// healthy members down with it (one issue rode in four red batches in one
/// morning, 2026-12-04).
pub fn red_alone(repo: &Repo, id: &str) -> Result<bool> {
    let c = db::open()?;
    let solo = json!([id]).to_string();
    let red: Option<i64> = c
        .query_row(
            "SELECT MAX(finished) FROM gate_runs
             WHERE project = ?1 AND members = ?2 AND result = 'red' AND charged = 1 AND void = 0",
            params![repo.project, solo],
            |r| r.get(0),
        )
        .db()?;
    let Some(at) = red else {
        return Ok(false);
    };
    Ok(!fresh::green_since(&c, repo, id, at)?)
}

/// One member's merge in the chain.
pub struct Link {
    pub m: Rc<Member>,
    pub tree: String,
    pub merge: String,
}

/// Lands `members` (oldest first). Returns one row per member. An error
/// in one round ends the landing there: the rows of rounds already done
/// stay as they are, and the round's members get an error row (an event
/// too when their gate had gone green).
pub fn land(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    members: Vec<Member>,
    max: usize,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut cur = Round::default();
    if let Err(e) = rounds(ait, repo, cfg, members, max, &mut rows, &mut cur) {
        for id in &cur.ids {
            let mut r = json!({"issue": id, "state": "error", "reason": e.message, "next": e.next});
            if cur.green {
                r["gated"] = json!(true);
                crate::outcome::row(repo, cfg, &r)?;
            }
            rows.push(r);
        }
    }
    Ok(rows)
}

/// The first flake-only red of the batch tree `tree`: its cached red goes
/// and the tree is marked, together (a restart cannot lose one), so its
/// next gate runs afresh. False when the tree had its retry already.
fn flake_regate(repo: &Repo, ids: &[String], tree: &str, tests: &[String]) -> Result<bool> {
    let c = db::open()?;
    let first = db::write(&c, |c| {
        let first = c
            .execute(
                "INSERT INTO kv(project, key, value) VALUES (?1, ?2, '1')
                 ON CONFLICT(project, key) DO NOTHING",
                params![repo.project, format!("flake_regate:{tree}")],
            )
            .db()?
            == 1;
        if first {
            jobs::forget(c, &repo.project, tree)?;
            let data = json!({"members": ids, "tree": tree, "tests": tests});
            events::append_on(c, repo, None, "batch", "flake-regate", data)?;
        }
        Ok(first)
    })?;
    Ok(first)
}

/// A red's step and error text, folded, for comparing with other issues'.
pub fn red_sig(d: &crate::redgate::Diagnosis) -> String {
    let step = d.step.clone().unwrap_or_default();
    if step.is_empty() && d.errors.is_empty() {
        return String::new();
    }
    format!("{step}\n{}", crate::redgate::signature(&d.errors))
}

/// The round in progress: its members, and whether its gate went green.
#[derive(Default)]
struct Round {
    ids: Vec<String>,
    green: bool,
}

/// Records what a gated member's row says (after a green gate): a hold or a
/// refusal ends its green state (their own events say why); any other
/// outcome is written once ([`crate::outcome`]).
fn note(repo: &Repo, cfg: &Config, rows: &[Value]) -> Result<()> {
    for r in rows.iter().filter(|r| r["gated"] == true) {
        let id = r["issue"].as_str().unwrap_or("");
        match r["state"].as_str().unwrap_or("") {
            "held" | "refused" | "blocked" | "published" | "done" => {
                crate::outcome::settled(repo, id)?
            }
            _ => crate::outcome::row(repo, cfg, r)?,
        }
    }
    Ok(())
}

fn rounds(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    members: Vec<Member>,
    max: usize,
    rows: &mut Vec<Value>,
    cur: &mut Round,
) -> Result<()> {
    let first: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    let mut todo: Vec<Rc<Member>> = members.into_iter().map(Rc::new).collect();
    let mut seen = Vec::new();
    let mut moved = 0;
    let mut solo = false;
    // The member the last split pointed at, until its own gate answers.
    let mut suspect: Option<(String, Value)> = None;
    let mut gates = 0;
    let mut later = false;
    while !todo.is_empty() {
        if gates > 0
            && let Some(id) = next::overtaken(ait, repo, cfg, &first)?
        {
            let why = format!("{id} is gated next (aiq gate-next): the next tick takes the rest");
            rows.extend(todo.drain(..).map(|r| waiting(&r.id, "waiting", &why)));
            break;
        }
        let wait = fresh::drain(repo, cfg)?;
        if later || todo.iter().any(|m| m.read.elapsed() > fresh::STALE) {
            fresh::members(ait, repo, cfg, &mut todo, rows)?;
        }
        later = true;
        if let Some(why) = wait {
            rows.extend(todo.drain(..).map(|r| waiting(&r.id, "waiting", &why)));
        }
        if todo.is_empty() {
            break;
        }
        // Each of these is gated alone, in its turn; the rest batch without.
        let mut alone: Vec<String> = Vec::new();
        for m in &todo {
            if fresh::alone(repo, m)? {
                alone.push(m.id.clone());
            }
        }
        let marks = next::order(repo, &mut todo)?;
        let main = reconcile::read_main(repo, cfg, &mut seen)?;
        let first_alone = todo
            .first()
            .is_some_and(|m| alone.contains(&m.id) || marks.contains(&m.id));
        let (round, cap): (Vec<Rc<Member>>, usize) = if solo || first_alone {
            (todo.drain(..1).collect(), 1)
        } else {
            let (batch, rest): (Vec<Rc<Member>>, Vec<Rc<Member>>) = todo
                .drain(..)
                .partition(|m| !alone.contains(&m.id) && !marks.contains(&m.id));
            todo = rest;
            (batch, max)
        };
        *cur = Round::default();
        let links = build(ait, repo, cfg, &main, &round, cap, rows)?;
        if links.is_empty() {
            solo = false;
            continue;
        }
        let ids: Vec<String> = links.iter().map(|l| l.m.id.clone()).collect();
        let mut cited: Vec<String> = Vec::new();
        for l in &links {
            for k in &l.m.cited {
                if !cited.contains(k) {
                    cited.push(k.clone());
                }
            }
        }
        let Some(last) = links.last() else {
            continue;
        };
        cur.ids = ids.clone();
        let joined = ids.join("+");
        let t = jobs::Tree {
            id: &joined,
            members: &ids,
            main: &main,
            tip: &last.m.auth.tip,
            tree: &last.tree,
            merge: &last.merge,
            cited: &cited,
            scope: jobs::scope::wanted(repo, cfg, &ids, &main, &last.merge)?,
            fresh: false,
        };
        let outcome = jobs::gate_tree(repo, cfg, &t)?;
        if let jobs::Outcome::Waiting(why) = &outcome {
            // No room for a gate now: the batch stays whole and waits.
            rows.extend(ids.iter().map(|id| waiting(id, "waiting", why)));
            rows.extend(todo.drain(..).map(|r| waiting(&r.id, "waiting", why)));
            break;
        }
        gates += 1;
        next::gated(repo, &ids, &marks)?;
        // The candidate by what was gated, not by its merge's sha.
        let cand = format!("{joined}|{main}|{}", last.tree);
        // This gate is the members' newest word: an older green goes.
        crate::outcome::retire(repo, &ids, &cand)?;
        // The tracker check failed on issues outside the gate: no member's
        // fault, and every gate would fail the same way. Every gate waits
        // (crate::envhold), nothing is split, main is not gated for it.
        if let jobs::Outcome::Red {
            class: crate::redgate::Class::Others(what),
            diag,
            ..
        } = &outcome
            && let Some(named) = crate::redgate::others_ids(diag, &ids)
        {
            let why = crate::envhold::tracker(ait, repo, &ids, &last.tree, &named, what)?;
            for id in &ids {
                rows.push(json!({"issue": id, "state": "waiting", "gated": true,
                    "cause": "gate-environment", "reason": format!("{why}; not charged")}));
            }
            rows.extend(todo.drain(..).map(|r| waiting(&r.id, "waiting", &why)));
            break;
        }
        if links.len() > 1 && !matches!(outcome, jobs::Outcome::Green { .. }) {
            // Only known-flaky tests failed (after the gate's own rerun): no
            // member is to blame, so splitting only multiplies gates. The
            // same batch is gated once more, for real; a second such red of
            // this tree splits.
            if let jobs::Outcome::Red {
                class: crate::redgate::Class::Flake(tests, _),
                ..
            } = &outcome
                && flake_regate(repo, &ids, &last.tree, tests)?
            {
                crate::flaky::bug::after_red(ait, repo, cfg, tests)?;
                let mut again: Vec<Rc<Member>> = links.iter().map(|l| l.m.clone()).collect();
                again.append(&mut todo);
                todo = again;
                solo = false;
                continue;
            }
            // A batch red is evidence for each member at its own tip
            // (crate::repro): the same red on one of them later is a repeat.
            // The machine's (a peak) is no member's, and spends no retry.
            if let jobs::Outcome::Red { failed, class, .. } = &outcome
                && !matches!(class, crate::redgate::Class::Environment(_))
            {
                let tips: Vec<(String, String)> = links
                    .iter()
                    .map(|l| (l.m.id.clone(), l.m.auth.tip.clone()))
                    .collect();
                crate::repro::seen(repo, &tips, failed, class, crate::repro::job(repo)?)?;
            }
            // Split: the likely culprit alone, else the oldest; then the rest.
            let pick = match &outcome {
                jobs::Outcome::Red {
                    diag,
                    class,
                    failed,
                    ..
                } => culprit::find(repo, cfg, &links, &main, diag, class, failed)?,
                _ => None,
            };
            let why = match &outcome {
                jobs::Outcome::Red { msg, .. } | jobs::Outcome::EvidenceFailed(msg) => msg.clone(),
                jobs::Outcome::Green { .. } | jobs::Outcome::Waiting(_) => String::new(),
            };
            // Said once per tree: a cached red splits the batch again on
            // every tick while its solo gate waits for memory (2026-12-16).
            let c = db::open()?;
            db::write(&c, |c| {
                let first = c
                    .execute(
                        "INSERT INTO kv(project, key, value) VALUES (?1, ?2, '1')
                         ON CONFLICT(project, key) DO NOTHING",
                        params![repo.project, format!("batch_split:{}", last.tree)],
                    )
                    .db()?;
                if first == 1 {
                    let how = pick.as_ref().map(|p| p.how.clone());
                    let data = json!({"members": ids, "tree": last.tree, "reason": why,
                        "first": how});
                    events::append_on(c, repo, None, "batch", "split", data)?;
                }
                Ok(())
            })?;
            let mut again: Vec<Rc<Member>> = links.iter().map(|l| l.m.clone()).collect();
            if let Some(p) = pick {
                let m = again.remove(p.at);
                if p.how["by"] == "tests" {
                    fresh::mark_alone(repo, &m)?;
                }
                suspect = Some((m.id.clone(), p.how));
                again.insert(0, m);
            }
            again.append(&mut todo);
            todo = again;
            solo = true;
            continue;
        }
        solo = false;
        match outcome {
            // Settled above: the batch waits.
            jobs::Outcome::Waiting(_) => {}
            jobs::Outcome::EvidenceFailed(msg) => {
                rows.push(integrate::hold(ait, repo, &last.m.id, &msg, true)?);
            }
            jobs::Outcome::Red {
                mut msg,
                mut class,
                failed,
                explained,
                diag,
            } => {
                let m = &last.m;
                // A commit submitted meanwhile is gated instead: this red
                // says nothing about it.
                if !fresh::judged(ait, repo, cfg, m, &mut todo, rows)? {
                    continue;
                }
                // The same tests failed on an earlier real run of this same
                // change: no second free retry (crate::repro).
                let one = [m.id.clone()];
                if class != crate::redgate::Class::Branch
                    && crate::repro::eligible(&class)
                    && crate::redgate::others(&diag, &one).is_none()
                    && crate::repro::again(repo, &m.id, &m.auth.tip, &failed)?
                {
                    msg = format!(
                        "the same tests failed again on the same commit of {} ({}): {msg}",
                        m.id,
                        failed.join(", ")
                    );
                    class = crate::redgate::Class::Branch;
                }
                let run = crate::repro::job(repo)?;
                if let Some(why) = crate::mainred::after_red(
                    ait,
                    repo,
                    cfg,
                    &m.id,
                    &m.auth.tip,
                    &main,
                    &last.tree,
                    explained,
                    matches!(
                        class,
                        crate::redgate::Class::Branch | crate::redgate::Class::Suspect(..)
                    ),
                    &red_sig(&diag),
                )? {
                    // Nobody is charged. Main itself is red: the rest waits
                    // too. Main not asked yet: the red may be this one's,
                    // which is gated alone from now on, and the rest goes on.
                    rows.push(waiting(&m.id, "waiting", &why));
                    if !crate::mainred::settled(repo)? {
                        fresh::mark_alone(repo, m)?;
                        continue;
                    }
                    rows.extend(todo.drain(..).map(|r| waiting(&r.id, "waiting", &why)));
                    break;
                }
                // Main may have been gated for that: minutes, again.
                if !fresh::judged(ait, repo, cfg, m, &mut todo, rows)? {
                    continue;
                }
                // Main is not to blame, so a flaky test here is a flake.
                crate::flaky::bug::after_red(ait, repo, cfg, &failed)?;
                let tip = [(m.id.clone(), m.auth.tip.clone())];
                crate::repro::seen(repo, &tip, &failed, &class, run)?;
                if class != crate::redgate::Class::Branch
                    && let Some(row) = crate::redgate::not_charged(
                        repo,
                        &m.id,
                        &m.auth.tip,
                        &last.tree,
                        &msg,
                        &class,
                    )?
                {
                    // The machine or a known flake, not the branch.
                    rows.push(row);
                    continue;
                }
                let msg = if matches!(class, crate::redgate::Class::TimedOut(_)) {
                    crate::timeout::twice(&msg)
                } else {
                    msg
                };
                let red = crate::repeat::Red {
                    failed: &failed,
                    tip: &m.auth.tip,
                    main: &main,
                };
                let row = integrate::rework_red(ait, repo, cfg, &m.id, &msg, &red)?;
                jobs::charged(repo, &last.tree)?;
                culprit::answered(repo, &mut suspect, &ids, true)?;
                rows.push(row);
            }
            jobs::Outcome::Green { passed, flaky } => {
                cur.green = true;
                culprit::answered(repo, &mut suspect, &ids, false)?;
                crate::flaky::bug::after_red(ait, repo, cfg, &flaky)?;
                crate::outcome::green(repo, &ids, &cand, &last.merge, &main)?;
                let tips: Vec<(String, String)> = links
                    .iter()
                    .map(|l| (l.m.id.clone(), l.m.auth.tip.clone()))
                    .collect();
                crate::flaky::confirm(repo, &tips, &last.tree, &passed)?;
                match crate::batch_finish::finish(
                    ait, repo, cfg, &links, &main, &passed, &mut seen,
                )? {
                    Some(r) => {
                        note(repo, cfg, &r)?;
                        // The healthy members of a batch another one stopped
                        // are gated again at once, without it.
                        let (back, done): (Vec<Value>, Vec<Value>) =
                            r.into_iter().partition(|r| r["again"] == true);
                        rows.extend(done);
                        let mut again: Vec<Rc<Member>> = links
                            .iter()
                            .filter(|l| back.iter().any(|r| r["issue"] == l.m.id.as_str()))
                            .map(|l| l.m.clone())
                            .collect();
                        again.append(&mut todo);
                        todo = again;
                    }
                    None => {
                        moved += 1;
                        let back: Vec<Rc<Member>> = links.iter().map(|l| l.m.clone()).collect();
                        if moved >= 3 {
                            let r: Vec<Value> = back
                                .iter()
                                .map(|m| {
                                    crate::batch_finish::gated(waiting(
                                        &m.id,
                                        "waiting",
                                        "main moved during the gate 3 times; the next tick tries again",
                                    ))
                                })
                                .collect();
                            note(repo, cfg, &r)?;
                            rows.extend(r);
                        } else {
                            let mut again = back;
                            again.append(&mut todo);
                            todo = again;
                        }
                    }
                }
            }
        }
        *cur = Round::default();
    }
    Ok(())
}

/// The chain of at most `max` merges for `round` on `main`. Members that
/// cannot join get their row in `rows`.
pub fn build(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    main: &str,
    round: &[Rc<Member>],
    max: usize,
    rows: &mut Vec<Value>,
) -> Result<Vec<Link>> {
    let mut links: Vec<Link> = Vec::new();
    for m in round {
        if links.len() >= max {
            rows.push(waiting(
                &m.id,
                "waiting",
                &format!("the batch is full (batch_max = {max}): it goes next"),
            ));
            continue;
        }
        let tip = &m.auth.tip;
        if git::is_ancestor(&repo.root, tip, main)? {
            rows.push(waiting(
                &m.id,
                "waiting",
                "main already has the task tip, without an Issue-ID merge: the owner decides",
            ));
            continue;
        }
        let base = links.last().map_or(main, |l| l.merge.as_str());
        let tree = match gate::candidate(&repo.root, base, tip)? {
            Candidate::Tree(t) => t,
            Candidate::Conflict(paths) => {
                let with_main = if links.is_empty() {
                    Some(paths.clone())
                } else {
                    match gate::candidate(&repo.root, main, tip)? {
                        Candidate::Conflict(p) => Some(p),
                        Candidate::Tree(_) => None,
                    }
                };
                rows.push(match with_main {
                    Some(paths) => {
                        let branch = reconcile::task_branch(cfg, &m.id);
                        let msg = format!(
                            "{branch} conflicts with main ({}): resolve on the branch, re-verify, submit again",
                            list(&paths)
                        );
                        // The refinery first (S6): a light job resolves it.
                        match crate::refine::on_conflict(ait, repo, cfg, &m.id, tip, main, &paths)? {
                            Some(r) => r,
                            None => integrate::rework(ait, repo, cfg, &m.id, "conflict", &msg, false)?,
                        }
                    }
                    None => {
                        let earlier: Vec<&str> = links.iter().map(|l| l.m.id.as_str()).collect();
                        waiting(
                            &m.id,
                            "waiting",
                            &format!(
                                "it conflicts with {} in this batch ({}): it goes in the next round",
                                earlier.join(", "),
                                list(&paths)
                            ),
                        )
                    }
                });
                continue;
            }
        };
        let title = m.auth.show["issue"]["title"].as_str().unwrap_or("");
        let crit = integrate::criteria(&m.auth.show);
        let body = proof::proof(&crit, &m.auth.reviews);
        let subject = format!("Merge {}: {title}", m.id);
        let trailer = format!("Issue-ID: {}", m.id);
        let merge = gate::commit(&repo.root, &tree, base, tip, [&subject, &body, &trailer])?;
        links.push(Link {
            m: m.clone(),
            tree,
            merge,
        });
    }
    Ok(links)
}

fn list(paths: &[String]) -> String {
    paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
}
