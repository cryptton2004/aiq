//! Which submission a review judged. A submission is one `submitted` note
//! of a claim, at its commit (or the merge a refine job made on top of it):
//! the same commit submitted again is a new one. The reviews aiq adds are
//! recorded with theirs (kv `reviews:<ID>`), and once one is recorded, only
//! the current submission's own review speaks for it. A review with no
//! record is a person's: it must pass and is never dropped.

use crate::ait::{Ait, finished};
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::failcause::Cause;
use crate::integrate::submitted;
use crate::jobs::end::{End, end};
use crate::proof::Submitted;
use crate::reconcile::short;
use crate::{events, git, queue};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

/// How long adding a review waits for another process that adds one.
const WAIT: Duration = Duration::from_secs(20);

/// What names `s`, as records and jobs keep it.
pub fn key(s: &Submitted) -> String {
    format!("{}.{}", note(s), s.sha)
}

/// [`key`] without the commit, which a refine job's merge replaces.
pub fn note(s: &Submitted) -> String {
    format!("{}.{}", s.generation, s.note)
}

fn kv(id: &str) -> String {
    format!("reviews:{id}")
}

/// Review id -> `{"for": <submission>, "own": <aiq added it>}`.
type Records = Map<String, Value>;

fn records_on(c: &Connection, repo: &Repo, id: &str) -> Result<Records> {
    Ok(db::kv_get(c, &repo.project, &kv(id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn change(repo: &Repo, id: &str, f: impl FnOnce(&mut Records)) -> Result<()> {
    let c = db::open()?;
    db::write(&c, |c| {
        let mut r = records_on(c, repo, id)?;
        f(&mut r);
        db::kv_set(c, &repo.project, &kv(id), &Value::Object(r).to_string())
    })
}

/// The review of the current submission of `id`: the one it has, or a new
/// one (`true` when aiq closed it at once, risk-low). `reuse`: an open
/// review nobody recorded is taken as this submission's.
pub fn review(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    reuse: bool,
) -> Result<(Value, bool)> {
    let _one = lock(repo)?;
    // Read behind the lock: another process may have just added it.
    let show = ait.fresh(&["show", id, "--notes", "1000"])?;
    let sub = submitted(repo, &show)?.ok_or_else(|| {
        AiqError::new(
            "REFUSED",
            format!("{id} has no `submitted <sha>` note to review"),
        )
    })?;
    crate::stack::submitted(repo, id, &sub.sha)?;
    let now = key(&sub);
    let known = records_on(&*db::open()?, repo, id)?;
    let all = ait.fresh(&["list", "--parent", id, "--type", "review", "--all"])?;
    let low = crate::dispatch::risk_low(&show);
    let live: Vec<&Value> = all["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["state"] != "dropped")
        .collect();
    let of = |r: &Value| known.get(r["id"].as_str().unwrap_or(""));
    if let Some(r) = live
        .iter()
        .find(|r| of(r).is_some_and(|k| k["for"] == now.as_str()))
    {
        return Ok((json!({"issue": r}), low));
    }
    if reuse && let Some(r) = live.iter().find(|r| of(r).is_none() && !finished(r)) {
        let rid = r["id"].as_str().unwrap_or("").to_string();
        change(repo, id, |k| {
            k.insert(rid, json!({"for": now, "own": false}));
        })?;
        return Ok((json!({"issue": r}), low));
    }
    let (rev, low) = crate::launch::add_review(ait, cfg, id, &show)?;
    crate::jobs::fault("before_review_record");
    if let Some(rid) = rev["issue"]["id"].as_str() {
        change(repo, id, |k| {
            k.insert(rid.to_string(), json!({"for": now, "own": true}));
        })?;
    }
    Ok((rev, low))
}

fn lock(repo: &Repo) -> Result<queue::Lock> {
    let until = Instant::now() + WAIT;
    loop {
        match queue::file_lock(repo, "reviews.lock", "another aiq is adding a review") {
            Err(e) if e.code == "BUSY" && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

/// A refine job merged main into the submitted commit (`first` is what the
/// builder submitted) and changed nothing else (`same`): the reviews of the
/// submission it had speak for the merge too. One step, so no reader sees
/// the merge without its reviews.
pub fn refined(repo: &Repo, id: &str, show: &Value, merged: &str, same: bool) -> Result<()> {
    let was = submitted(repo, show)?;
    let first = crate::proof::submitted(show);
    let (first, made) = first.map(|s| (note(&s), s.sha)).unwrap_or_default();
    crate::stack::submitted(repo, id, merged)?;
    let c = db::open()?;
    db::write(&c, |c| {
        if let Some(s) = was.filter(|_| same) {
            let (old, mut s) = (key(&s), s);
            s.sha = merged.to_string();
            let mut r = records_on(c, repo, id)?;
            for k in r.values_mut().filter(|k| k["for"] == old.as_str()) {
                k["for"] = json!(key(&s));
            }
            db::kv_set(c, &repo.project, &kv(id), &Value::Object(r).to_string())?;
        }
        db::kv_set(
            c,
            &repo.project,
            &format!("refined:{id}"),
            &format!("{made} {merged} {first}"),
        )
    })
}

/// Whether `sub` still needs a review of its own, given the live `reviews`
/// of `id`. Never for an issue whose reviews have no record: they were
/// made by hand, or before aiq kept records.
pub fn unreviewed(repo: &Repo, id: &str, sub: &Submitted, reviews: &[Value]) -> Result<bool> {
    let known = records_on(&*db::open()?, repo, id)?;
    let now = key(sub);
    Ok(!known.is_empty()
        && !reviews.iter().any(|r| {
            known
                .get(r["id"].as_str().unwrap_or(""))
                .is_some_and(|k| k["for"] == now.as_str())
        }))
}

/// Whether review `rid` is one aiq added for an earlier submission of
/// `parent` than `sub`.
pub fn older(repo: &Repo, parent: &str, rid: &str, sub: &Submitted) -> Result<bool> {
    let known = records_on(&*db::open()?, repo, parent)?;
    Ok(known
        .get(rid)
        .is_some_and(|k| k["own"] == true && k["for"] != key(sub).as_str()))
}

/// How the open reviews `open` of `id` read in the reason it waits for them.
pub fn waits_for(repo: &Repo, id: &str, sub: &Submitted, open: &[&str]) -> Result<String> {
    let mut out = Vec::new();
    for r in open {
        out.push(if older(repo, id, r, sub)? {
            format!("{r} (superseded: aiq drops it, or run ait state {r} dropped)")
        } else {
            r.to_string()
        });
    }
    Ok(format!("open reviews: {}", out.join(", ")))
}

fn superseded(sub: &Submitted) -> String {
    format!("superseded by the submission {}", short(&sub.sha))
}

/// The open reviews aiq added for an earlier submission of an issue in
/// review, once the current one has its own: a waiting one is dropped; the
/// job of a running one is stopped, and its collection drops it.
pub fn sweep(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for issue in ait.in_review()? {
        let id = issue["id"].as_str().unwrap_or("");
        let c = db::open()?;
        if records_on(&c, repo, id)?.is_empty() {
            continue;
        }
        let reviews = ait.reviews(id)?;
        if reviews.iter().all(finished) {
            continue;
        }
        let Some(sub) = submitted(repo, &ait.show(id)?)? else {
            continue;
        };
        if unreviewed(repo, id, &sub, &reviews)? {
            continue;
        }
        for r in reviews.iter().filter(|r| !finished(r)) {
            let rid = r["id"].as_str().unwrap_or("");
            if !older(repo, id, rid, &sub)? {
                continue;
            }
            rows.extend(crate::isolate::one(repo, "review-drop", rid, || {
                if let Some((job, log)) = running(&c, repo, rid)? {
                    std::fs::write(crate::controls::stop_file(&log), superseded(&sub))?;
                    return Ok(Some(json!({"issue": rid, "kind": "verify", "parent": id,
                        "job": job, "state": "stopping", "reason": superseded(&sub)})));
                }
                drop_review(ait, repo, cfg, id, rid, &sub).map(Some)
            })?);
        }
    }
    Ok(rows)
}

/// The open job of review `rid` and its log.
fn running(c: &Connection, repo: &Repo, rid: &str) -> Result<Option<(i64, String)>> {
    c.query_row(
        "SELECT id, COALESCE(json_extract(data, '$.log'), '') FROM jobs
         WHERE project = ?1 AND kind = 'verify' AND issue = ?2
         AND state IN ('starting', 'running', 'exited') ORDER BY id DESC LIMIT 1",
        params![repo.project, rid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .db()
}

fn drop_review(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    parent: &str,
    rid: &str,
    sub: &Submitted,
) -> Result<Value> {
    let why = superseded(sub);
    let claim = ait.show(rid)?["claim"].clone();
    // One of aiq's own sessions may still hold it (a blocked review does).
    let holder = claim["session"]
        .as_str()
        .filter(|s| claim["status"] == "live" && crate::guard::is_agent(cfg, s));
    match holder {
        Some(s) => ait.as_session(s).state(rid, "dropped", &why)?,
        None => ait.state(rid, "dropped", &why)?,
    }
    crate::claims::release_dropped(ait, repo, cfg, rid)?;
    events::append(
        repo,
        Some(rid),
        "verify",
        "superseded",
        json!({"parent": parent, "sha": sub.sha, "reason": why}),
    )?;
    Ok(
        json!({"issue": rid, "kind": "verify", "parent": parent, "state": "superseded",
        "reason": why}),
    )
}

/// The ended review job `job` (data `d`) read another submission than the
/// current one: its verdict counts for nothing (its remarks are kept
/// already). aiq's own review of the older one is dropped; any other is
/// given back, to read the current one. `None` when it read the current
/// one, or none is there to compare.
pub fn outdated(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    (job, rid, session, generation): (i64, &str, &str, &str),
    d: &Value,
) -> Result<Option<Value>> {
    let parent = d["parent"].as_str().unwrap_or("");
    let Some(read) = d["submission"].as_str() else {
        return Ok(None);
    };
    let show = ait.fresh(&["show", parent, "--notes", "1000"])?;
    let Some(sub) = submitted(repo, &show)?.filter(|_| show["issue"]["state"] == "in_review")
    else {
        return Ok(None);
    };
    if key(&sub) == read {
        return Ok(None);
    }
    let why = superseded(&sub);
    let row = if older(repo, parent, rid, &sub)? {
        // Kept until the current submission has a review of its own.
        if unreviewed(repo, parent, &sub, &ait.reviews(parent)?)? {
            review(ait, repo, cfg, parent, false)?;
        }
        drop_review(ait, repo, cfg, parent, rid, &sub)?
    } else {
        ait.as_session(session)
            .call(&["release", rid, "--gen", generation])?;
        json!({"issue": rid, "kind": "verify", "parent": parent, "state": "released",
            "reason": format!("{why}; it reads that one next")})
    };
    end(job, End::Interrupted(Cause::Superseded, &why))?;
    let mut row = row;
    row["job"] = json!(job);
    Ok(Some(row))
}

fn queued_key(sha: &str) -> String {
    format!("queued:{sha}")
}

/// Keeps which submissions the gated merge `sha` lands: `(issue, its
/// submission, its branch's tip)`.
pub fn queued(repo: &Repo, sha: &str, members: &[(&str, &Submitted, &str)]) -> Result<()> {
    let v: Vec<Value> = members
        .iter()
        .map(|(id, s, tip)| json!({"issue": id, "for": key(s), "tip": tip}))
        .collect();
    let c = db::open()?;
    db::kv_set(&c, &repo.project, &queued_key(sha), &json!(v).to_string())
}

/// The merge `sha` left the queue.
pub fn unqueued(repo: &Repo, sha: &str) -> Result<()> {
    db::open()?
        .execute(
            "DELETE FROM kv WHERE project = ?1 AND key = ?2",
            params![repo.project, queued_key(sha)],
        )
        .db()?;
    Ok(())
}

/// Why the gated merge `sha` may not land any more: a submission it was
/// gated with has changed, or its reviews no longer hold.
pub fn gone(repo: &Repo, cfg: &Config, sha: &str) -> Result<Option<String>> {
    let kept = db::kv_get(&*db::open()?, &repo.project, &queued_key(sha))?;
    let members: Vec<Value> = kept
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    // Queued by an aiq that kept no record: its merges say whose they are,
    // and the submitted commit must be in them.
    let named = if members.is_empty() {
        merged_issues(repo, cfg, sha)?
    } else {
        Vec::new()
    };
    let ait = Ait::new(repo, cfg)?;
    crate::memo::fresh(|| {
        for m in &members {
            let id = m["issue"].as_str().unwrap_or("");
            match crate::integrate::authority(&ait, repo, cfg, id)? {
                Ok(a) if m["for"] == key(&a.sub).as_str() && m["tip"] == a.tip.as_str() => {
                    let crit = crate::integrate::criteria(&a.show);
                    if let Some(why) = crate::proofkinds::changed_since_review(repo, id, &crit)? {
                        return Ok(Some(format!("{id} changed after its gate: {why}")));
                    }
                }
                Ok(_) => return Ok(Some(format!("{id} was submitted again after its gate"))),
                Err(why) => return Ok(Some(format!("{id} changed after its gate: {why}"))),
            }
        }
        for id in &named {
            match crate::integrate::authority(&ait, repo, cfg, id)? {
                Ok(a) if git::is_ancestor(&repo.root, &a.tip, sha)? => {}
                Ok(_) => return Ok(Some(format!("{id} was submitted again after its gate"))),
                Err(why) => return Ok(Some(format!("{id} changed after its gate: {why}"))),
            }
        }
        Ok(None)
    })
}

/// Whether aiq queued `sha` itself, for an entry that may be older than the
/// mark of an owner's own landing.
pub fn by_aiq(repo: &Repo, cfg: &Config, sha: &str) -> Result<bool> {
    let kept = db::kv_get(&*db::open()?, &repo.project, &queued_key(sha))?;
    Ok(kept.is_some() || !merged_issues(repo, cfg, sha)?.is_empty())
}

/// The issues whose merges, as aiq makes them, `sha` brings to main.
fn merged_issues(repo: &Repo, cfg: &Config, sha: &str) -> Result<Vec<String>> {
    let range = format!("{}..{sha}", repo.main_ref(cfg));
    let format = "--format=%(trailers:key=Issue-ID,valueonly)";
    let out = git::ok(
        &repo.root,
        &["log", "--first-parent", "--merges", format, &range],
    )?;
    let ids = out.lines().map(str::trim).filter(|l| !l.is_empty());
    Ok(ids.map(str::to_string).collect())
}
