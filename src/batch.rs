//! Batches (design §4, slice S4): up to `batch_max` reviewed issues land in
//! one gate.
//!
//! - **Building:** the members, in ait's order, are merged one after another
//!   onto main as a chain of one proof merge per issue; the last merge's
//!   tree is what the gate runs on and what main receives. A member that
//!   conflicts with main is sent back for rework; one that conflicts only
//!   with an earlier member waits for the next round, and nothing is
//!   written on it.
//! - **Splitting:** a batch that is not green is split, not bisected: its
//!   oldest member is gated alone on main. Green, it is published at once
//!   and the rest is batched again; red, it is refused and the rest goes on.
//!   An issue is charged only for a red gate of itself alone, never for a
//!   batch's result.
//! - **Alone after its own red:** an issue whose own gate went red and was
//!   charged is gated alone until it goes green; the rest batch without it.
//! - **Publishing:** all or nothing, as one move of main onto the chain.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::gate::{self, Candidate};
use crate::integrate::{self, Member, waiting};
use crate::reconcile;
use crate::{events, git, jobs, proof, queue};
use rusqlite::params;
use serde_json::{Value, json};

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
            "SELECT MAX(finished) FROM gates
             WHERE project = ?1 AND members = ?2 AND result = 'red' AND charged = 1",
            params![repo.project, solo],
            |r| r.get(0),
        )
        .db()?;
    let Some(at) = red else {
        return Ok(false);
    };
    let green: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'gate'
             AND to_state IN ('green', 'cached') AND at_ms > ?2
             AND EXISTS (SELECT 1 FROM json_each(events.data, '$.members') WHERE value = ?3)",
            params![repo.project, at, id],
            |r| r.get(0),
        )
        .db()?;
    Ok(green == 0)
}

/// One member's merge in the chain.
struct Link<'a> {
    m: &'a Member,
    tree: String,
    merge: String,
}

/// Lands `members` (oldest first). Returns one row per member.
pub fn land(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    members: &[Member],
    max: usize,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut todo: Vec<&Member> = members.iter().collect();
    let mut seen = Vec::new();
    let mut moved = 0;
    let mut solo = false;
    // Members whose own gate went red and was charged, with no green since:
    // each is gated alone, in its turn, and the rest batch without it.
    let mut alone: Vec<String> = Vec::new();
    for m in members {
        if red_alone(repo, &m.id)? {
            alone.push(m.id.clone());
        }
    }
    while !todo.is_empty() {
        let main = reconcile::read_main(repo, cfg, &mut seen)?;
        let first_alone = todo.first().is_some_and(|m| alone.contains(&m.id));
        let (round, cap): (Vec<&Member>, usize) = if solo || first_alone {
            (todo.drain(..1).collect(), 1)
        } else {
            let (batch, rest): (Vec<&Member>, Vec<&Member>) =
                todo.drain(..).partition(|m| !alone.contains(&m.id));
            todo = rest;
            (batch, max)
        };
        let links = build(ait, repo, cfg, &main, &round, cap, &mut rows)?;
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
        let joined = ids.join("+");
        let t = jobs::Tree {
            id: &joined,
            members: &ids,
            main: &main,
            tip: &last.m.auth.tip,
            tree: &last.tree,
            merge: &last.merge,
            cited: &cited,
        };
        let outcome = jobs::gate_tree(repo, cfg, &t)?;
        if links.len() > 1 && !matches!(outcome, jobs::Outcome::Green { .. }) {
            // Split: the oldest alone, then the rest.
            let why = match &outcome {
                jobs::Outcome::Red { msg, .. } | jobs::Outcome::EvidenceFailed(msg) => msg.clone(),
                jobs::Outcome::Green { .. } => String::new(),
            };
            events::append(
                repo,
                None,
                "batch",
                "split",
                json!({"members": ids, "tree": last.tree, "reason": why}),
            )?;
            let mut again: Vec<&Member> = links.iter().map(|l| l.m).collect();
            again.append(&mut todo);
            todo = again;
            solo = true;
            continue;
        }
        solo = false;
        match outcome {
            jobs::Outcome::EvidenceFailed(msg) => {
                rows.push(integrate::hold(ait, repo, &last.m.id, &msg, true)?);
            }
            jobs::Outcome::Red {
                msg, class, failed, ..
            } => {
                let m = last.m;
                if let Some(why) = crate::mainred::after_red(
                    ait,
                    repo,
                    cfg,
                    &m.id,
                    &m.auth.tip,
                    &main,
                    &last.tree,
                )? {
                    // Main itself is red: nobody is charged, and the rest waits.
                    rows.push(waiting(&m.id, "waiting", &why));
                    rows.extend(todo.drain(..).map(|r| waiting(&r.id, "waiting", &why)));
                    break;
                }
                if class != crate::redgate::Class::Branch
                    && let Some(row) = crate::redgate::not_charged(
                        repo,
                        cfg,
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
                let red = crate::repeat::Red {
                    failed: &failed,
                    tip: &m.auth.tip,
                    main: &main,
                };
                let row = integrate::rework_red(ait, repo, cfg, &m.id, &msg, &red)?;
                jobs::charged(repo, &last.tree)?;
                rows.push(row);
            }
            jobs::Outcome::Green { passed } => {
                match finish(ait, repo, cfg, &links, &main, &passed, &mut seen)? {
                    Some(r) => rows.extend(r),
                    None => {
                        moved += 1;
                        let back: Vec<&Member> = links.iter().map(|l| l.m).collect();
                        if moved >= 3 {
                            rows.extend(back.iter().map(|m| {
                                waiting(
                                    &m.id,
                                    "waiting",
                                    "main moved during the gate 3 times; the next tick tries again",
                                )
                            }));
                        } else {
                            let mut again = back;
                            again.append(&mut todo);
                            todo = again;
                        }
                    }
                }
            }
        }
    }
    Ok(rows)
}

/// The chain of at most `max` merges for `round` on `main`. Members that
/// cannot join get their row in `rows`.
fn build<'a>(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    main: &str,
    round: &[&'a Member],
    max: usize,
    rows: &mut Vec<Value>,
) -> Result<Vec<Link<'a>>> {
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
        links.push(Link { m, tree, merge });
    }
    Ok(links)
}

fn list(paths: &[String]) -> String {
    paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
}

/// After a green gate: every member's authority and evidence are read again
/// against this gate's results, then the chain is published. `None` when
/// main moved first, so the caller gates again.
fn finish(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    links: &[Link],
    main: &str,
    passed: &[String],
    seen: &mut Vec<String>,
) -> Result<Option<Vec<Value>>> {
    let mut rows = Vec::new();
    let mut stopped: Vec<String> = Vec::new();
    for l in links {
        let id = &l.m.id;
        let now = match integrate::authority(ait, repo, cfg, id)? {
            Ok(a) if a.sub == l.m.auth.sub && a.tip == l.m.auth.tip => a,
            Ok(_) => {
                rows.push(gated(waiting(
                    id,
                    "waiting",
                    "it was submitted again during the gate",
                )));
                stopped.push(id.clone());
                continue;
            }
            Err(why) => {
                let why = format!("changed during the gate: {why}");
                rows.push(gated(waiting(id, "waiting", &why)));
                stopped.push(id.clone());
                continue;
            }
        };
        let crit = integrate::criteria(&now.show);
        if let Some(why) = proof::criteria_refusal(&crit) {
            let msg = format!("{id} is not proven: {why}");
            rows.push(integrate::hold(ait, repo, id, &msg, true)?);
            stopped.push(id.clone());
            continue;
        }
        let mut bad: Vec<String> = Vec::new();
        let mut fixes: Vec<(String, crate::testkeys::Resolved)> = Vec::new();
        for c in &crit {
            let n = c["n"].to_string();
            let r = crate::testkeys::resolve(&n, c["evidence"].as_str().unwrap_or(""), passed);
            bad.extend(r.unheld.iter().map(crate::testkeys::Unheld::text));
            if !r.repointed.is_empty() {
                fixes.push((n, r));
            }
        }
        bad.extend(integrate::bad_commit_keys(repo, id, &l.m.auth.tip, &crit)?);
        if bad.is_empty() && !fixes.is_empty() {
            // Only the spelling of a key was off and exactly one passed test
            // reads the same: aiq re-points it, with no model and no hold.
            repoint(ait, repo, id, &fixes)?;
        }
        if !bad.is_empty() {
            let msg = format!(
                "the evidence does not hold after the gate: {}. Main is unchanged",
                bad.join("; ")
            );
            rows.push(integrate::hold(ait, repo, id, &msg, true)?);
            stopped.push(id.clone());
        }
    }
    if !stopped.is_empty() {
        // All or nothing: the others are gated again without those.
        let why = format!(
            "the batch did not publish because {} changed or did not hold; it is gated again next tick",
            stopped.join(", ")
        );
        for l in links.iter().filter(|l| !stopped.contains(&l.m.id)) {
            rows.push(gated(waiting(&l.m.id, "waiting", &why)));
        }
        return Ok(Some(rows));
    }
    if reconcile::read_main(repo, cfg, seen)? != main {
        return Ok(None);
    }
    publish(ait, repo, cfg, links)
}

/// Writes the re-pointed evidence (`ait criteria --check --force`) and
/// notes what changed.
fn repoint(
    ait: &Ait,
    repo: &Repo,
    id: &str,
    fixes: &[(String, crate::testkeys::Resolved)],
) -> Result<()> {
    let mut list = Vec::new();
    for (n, r) in fixes {
        ait.call(&[
            "criteria",
            id,
            "--check",
            n,
            "--evidence",
            &r.evidence,
            "--force",
        ])?;
        list.extend(r.repointed.iter().map(|(a, b)| format!("{n}: {a} -> {b}")));
    }
    ait.note(
        id,
        &format!(
            "evidence re-pointed by aiq to the gate's names: {}",
            list.join("; ")
        ),
    )?;
    events::append(
        repo,
        Some(id),
        "evidence",
        "repointed",
        json!({"keys": list, "by": "aiq"}),
    )?;
    Ok(())
}

fn gated(mut row: Value) -> Value {
    row["gated"] = json!(true);
    row
}

/// Queues the chain's last merge and runs the queue. `None` when main moved
/// first (the merge was dropped), so the caller gates again.
fn publish(ait: &Ait, repo: &Repo, cfg: &Config, links: &[Link]) -> Result<Option<Vec<Value>>> {
    let Some(last) = links.last() else {
        return Ok(Some(Vec::new()));
    };
    {
        let _lock = queue::lock(repo)?;
        queue::add(repo, &last.merge)?;
    }
    let pass = queue::tick(repo, cfg)?;
    let results = pass["results"].as_array().cloned().unwrap_or_default();
    let mine = results
        .iter()
        .find(|r| r["sha"] == last.merge.as_str())
        .cloned()
        .unwrap_or(json!({}));
    let mut rows = Vec::new();
    match mine["state"].as_str().unwrap_or("") {
        "published" | "done" => {
            for l in links {
                events::append(
                    repo,
                    Some(&l.m.id),
                    "publish",
                    "published",
                    json!({"merge": l.merge, "batch": links.len()}),
                )?;
            }
            jobs::fault("after_publish");
            for l in links {
                let mut r = reconcile::complete(ait, repo, cfg, &l.m.id, &l.merge)?;
                r["state"] = json!("published");
                r["gated"] = json!(true);
                if links.len() > 1 {
                    r["batch"] = json!(links.iter().map(|l| l.m.id.as_str()).collect::<Vec<_>>());
                }
                rows.push(r);
            }
        }
        "dropped" => return Ok(None),
        _ => {
            for l in links {
                events::append(
                    repo,
                    Some(&l.m.id),
                    "publish",
                    "queued",
                    json!({"merge": l.merge, "batch": links.len()}),
                )?;
                let mut r = gated(waiting(
                    &l.m.id,
                    "queued",
                    "gated green; its merge waits in the publish queue and lands by itself",
                ));
                queue::merge(&mut r, json!({"held": mine}));
                r["merge"] = json!(l.merge);
                rows.push(r);
            }
        }
    }
    let others: Vec<Value> = results
        .into_iter()
        .filter(|r| r["sha"] != last.merge.as_str())
        .collect();
    if !others.is_empty()
        && let Some(r) = rows.first_mut()
    {
        r["queue"] = json!(others);
    }
    Ok(Some(rows))
}
