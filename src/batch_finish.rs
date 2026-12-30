//! After a green gate (design §4): every member's authority and evidence
//! are read again against the gate's results, then the chain is published
//! as one move of main. Split from `batch` to keep files short.

use crate::ait::Ait;
use crate::batch::Link;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::integrate::{self, waiting};
use crate::{events, jobs, proof, queue, reconcile};
use serde_json::{Value, json};
use std::time::Duration;

/// How long the publish right after a green gate waits for the publish
/// lock another drain holds for a moment.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// After a green gate: every member's authority and evidence are read again
/// against this gate's results, then the chain is published. `None` when
/// main moved first, so the caller gates again. A row with `again` is of a
/// member that held while another did not: the caller gates it again.
pub fn finish(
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
    // What the gate's run changed (a new submission, a review) is read
    // anew, never from before it (crate::memo).
    crate::memo::forget();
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
        // With `test_keys` set, names were checked exactly at submit: no
        // guessing here, and a key the gate did not pass goes straight back
        // to its builder (no evidence job, which could trade a test for a
        // weaker proof).
        if crate::listkeys::command(cfg).is_some() {
            let held = crate::listkeys::unheld(&crit, passed, "this gate passed");
            let ns: Vec<String> = held.iter().map(|(n, _)| n.clone()).collect();
            crate::listkeys::remember(repo, id, &ns)?;
            let mut bad: Vec<String> = held.into_iter().map(|(_, t)| t).collect();
            bad.extend(integrate::bad_commit_keys(repo, id, &l.m.auth.tip, &crit)?);
            if !bad.is_empty() {
                let msg = format!(
                    "the evidence does not hold after the gate: {}. Cite each test exactly as \
                     the gate's passed list writes it; main is unchanged",
                    bad.join("; ")
                );
                rows.push(integrate::rework(
                    ait,
                    repo,
                    cfg,
                    id,
                    "evidence-keys",
                    &msg,
                    true,
                )?);
                stopped.push(id.clone());
            }
            continue;
        }
        let mut bad: Vec<String> = Vec::new();
        let mut fixes: Vec<(String, crate::testkeys::Resolved)> = Vec::new();
        for c in &crit {
            let n = c["n"].to_string();
            let r = crate::testkeys::resolve(&n, c["evidence"].as_str().unwrap_or(""), passed);
            bad.extend(r.unheld.iter().map(crate::testkeys::Unheld::text));
            if !r.repointed.is_empty() {
                // A re-point is written only when what ait will store reads
                // back as the proof checked here: it fits whole, and each
                // of its test keys is one test the gate passed.
                if let Some(why) = stored_differs(&r.evidence, passed) {
                    bad.push(format!("criterion {n}: {why}"));
                }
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
            "the batch did not publish because {} changed or did not hold; it is gated again without them",
            stopped.join(", ")
        );
        for l in links.iter().filter(|l| !stopped.contains(&l.m.id)) {
            let mut r = gated(waiting(&l.m.id, "waiting", &why));
            r["again"] = json!(true);
            rows.push(r);
        }
        return Ok(Some(rows));
    }
    if reconcile::read_main(repo, cfg, seen)? != main {
        return Ok(None);
    }
    publish(ait, repo, cfg, links)
}

/// Why `evidence`, as ait would store it, is not the proof checked against
/// `passed`, or `None`.
fn stored_differs(evidence: &str, passed: &[String]) -> Option<String> {
    use crate::ait_limits::{TEXT_MAX, fit_evidence, fits};
    if !fits(evidence) {
        return Some(format!(
            "its re-pointed keys do not fit ait's {TEXT_MAX} characters"
        ));
    }
    let stored = fit_evidence(evidence, TEXT_MAX);
    let off: Vec<&str> = proof::keys(&stored, "test")
        .into_iter()
        .filter(|k| !matches!(proof::test_match(k, passed), proof::TestMatch::Passed(_)))
        .collect();
    let spaced = !crate::testkeys::spaced(&stored).is_empty();
    (spaced || !off.is_empty()).then(|| {
        format!(
            "its re-pointed text would not read back as the passed tests ({})",
            if spaced {
                stored.clone()
            } else {
                off.join(", ")
            }
        )
    })
}

/// Writes the re-pointed evidence (`ait criteria --check --force`) and
/// notes what changed.
pub fn repoint(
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

pub fn gated(mut row: Value) -> Value {
    row["gated"] = json!(true);
    row
}

/// Queues the chain's last merge and drains the queue under one hold of the
/// publish lock (no other caller can drain it in between). The publication
/// itself is recorded by the drain ([`crate::landed`]). `None` when main
/// moved first or the gate changed (the merge was dropped), so the caller
/// gates again.
fn publish(ait: &Ait, repo: &Repo, cfg: &Config, links: &[Link]) -> Result<Option<Vec<Value>>> {
    let Some(last) = links.last() else {
        return Ok(Some(Vec::new()));
    };
    jobs::fail("before_publish")?;
    let pass = {
        let held = crate::landed::lock_wait(repo, LOCK_WAIT)?;
        let members: Vec<_> = links
            .iter()
            .map(|l| (l.m.id.as_str(), &l.m.auth.sub, l.m.auth.tip.as_str()))
            .collect();
        crate::submission::queued(repo, &last.merge, &members)?;
        queue::add(repo, &last.merge, false)?;
        crate::landed::drain(repo, cfg, &held, "gate")?
    };
    let results = pass["results"].as_array().cloned().unwrap_or_default();
    let mine = results
        .iter()
        .find(|r| r["sha"] == last.merge.as_str())
        .cloned()
        .unwrap_or(json!({}));
    let mut rows = Vec::new();
    match mine["state"].as_str().unwrap_or("") {
        "published" | "done" => {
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
