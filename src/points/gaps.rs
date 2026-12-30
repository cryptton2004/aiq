//! Promises a review said a parent issue does not keep yet (`gap:` lines).
//! A parent never closes over one quietly: before its last open child is
//! finished aiq files one check issue under it, which holds it open. What
//! that cannot cover (a parent closed by hand, a gap raised once the check
//! issue exists, a filing ait refuses) is put to the owner as a point.

use super::kv_point;
use crate::ait::{self, Ait};
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::{ait_limits, events, git, proof};
use rusqlite::params;
use serde_json::{Value, json};

/// The first line of a check issue's body, before its parent's id: how
/// aiq knows the issue again.
const MARK: &str = "aiq check: promises reviews said are missing from ";
/// Filings ait may refuse before the gaps go to the owner instead.
const TRIES: i64 = 3;
/// How long closing a check issue waits for a publication to end.
const PUBLISH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A gap held against a parent, not yet settled.
struct Gap {
    seq: i64,
    from: String,
    text: String,
}

fn check_key(parent: &str) -> String {
    format!("gap_check:{parent}")
}

/// The parent a gap found while reviewing `issue` holds open, or `None`
/// when it goes to the owner: no parent, one already closed, or one whose
/// check issue was filed before.
pub fn held_by(ait: &Ait, repo: &Repo, issue: &str) -> Result<Option<String>> {
    let show = ait.show(issue)?;
    let Some(p) = show["issue"]["parent"].as_str().filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    if closed(&ait.show(p)?["issue"]) {
        return Ok(None);
    }
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, &check_key(p))?
        .is_none()
        .then(|| p.to_string()))
}

fn closed(issue: &Value) -> bool {
    ait::finished(issue) || issue["state"] == "dropped"
}

/// The gaps that hold a parent (`parent`, or any when `None`) and are not
/// settled, oldest first, with the parent of each.
fn pending(repo: &Repo, parent: Option<&str>) -> Result<Vec<(String, Gap)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT json_extract(e.data, '$.holds'), e.seq, COALESCE(e.issue, ''),
                    COALESCE(json_extract(e.data, '$.point'), '')
             FROM events e
             LEFT JOIN kv d ON d.project = e.project AND d.key = 'point:' || e.seq
             LEFT JOIN kv o ON o.project = e.project AND o.key = 'gap_owner:' || e.seq
             WHERE e.project = ?1 AND e.kind = 'review' AND e.to_state = 'point'
             AND json_extract(e.data, '$.holds') IS NOT NULL
             AND (?2 IS NULL OR json_extract(e.data, '$.holds') = ?2)
             AND d.key IS NULL AND o.key IS NULL ORDER BY e.seq",
        )
        .db()?;
    st.query_map(params![repo.project, parent], |r| {
        Ok((
            r.get(0)?,
            Gap {
                seq: r.get(1)?,
                from: r.get(2)?,
                text: r.get(3)?,
            },
        ))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// How many promises hold each open parent: those waiting for its last
/// child, and those its check issue covers.
pub fn holding(repo: &Repo) -> Result<std::collections::BTreeMap<String, i64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT json_extract(e.data, '$.holds'), COUNT(*) FROM events e
             LEFT JOIN kv d ON d.project = e.project AND d.key = 'point:' || e.seq
             LEFT JOIN kv o ON o.project = e.project AND o.key = 'gap_owner:' || e.seq
             LEFT JOIN kv k ON k.project = e.project
                  AND k.key = 'gap_check:' || json_extract(e.data, '$.holds')
             WHERE e.project = ?1 AND e.kind = 'review' AND e.to_state = 'point'
             AND json_extract(e.data, '$.holds') IS NOT NULL AND o.key IS NULL
             AND (d.key IS NULL OR d.value = k.value) GROUP BY 1",
        )
        .db()?;
    st.query_map(params![repo.project], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()
}

/// The children of `parent` as ait lists them, reviews left out.
fn children(ait: &Ait, parent: &str) -> Result<Vec<Value>> {
    let v = ait.fresh(&["list", "--parent", parent, "--all", "--limit", "1000"])?;
    Ok(v["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["type"] != "review")
        .cloned()
        .collect())
}

/// Called before `id` is finished or dropped: when it is its parent's last
/// open child and gaps hold that parent, the check issue is filed first. An
/// error means `id` must not be finished yet; the next tick tries again.
pub fn before_close(ait: &Ait, repo: &Repo, id: &str) -> Result<()> {
    let all = pending(repo, None)?;
    if all.is_empty() {
        return Ok(());
    }
    let show = ait.show(id)?;
    let Some(p) = show["issue"]["parent"].as_str() else {
        return Ok(());
    };
    if !all.iter().any(|(h, _)| h == p) {
        return Ok(());
    }
    check(ait, repo, p, Some(id))
}

/// Every parent with gaps, each scheduling tick: one that closed anyway
/// puts its gaps to the owner, and one left with no open child (its last
/// was closed in ait) gets its check issue.
pub fn sweep(ait: &Ait, repo: &Repo, _: &Config) -> Result<Vec<Value>> {
    let mut parents: Vec<String> = pending(repo, None)?.into_iter().map(|(p, _)| p).collect();
    parents.sort();
    parents.dedup();
    for p in &parents {
        let issue = ait.fresh(&["show", p])?["issue"].clone();
        if issue["state"] == "dropped" {
            // Nothing is promised any more.
            let c = db::open()?;
            for (_, g) in pending(repo, Some(p))? {
                db::kv_set(&c, &repo.project, &kv_point(g.seq), "dropped")?;
            }
        } else if closed(&issue) {
            let how = issue["state"].as_str().unwrap_or("closed");
            to_owner(
                repo,
                p,
                &format!("{p} is {how} although a review said this is missing"),
            )?;
        } else {
            check(ait, repo, p, None)?;
        }
    }
    Ok(Vec::new())
}

/// Files the check issue of `parent`, unless a child other than `closing`
/// is still open. One pass at a time, in any process: everything is read
/// under the lock, which a crash releases.
fn check(ait: &Ait, repo: &Repo, parent: &str, closing: Option<&str>) -> Result<()> {
    let _one = super::lock(repo, "gaps.lock", "the check issue of a parent")?;
    let gaps: Vec<Gap> = pending(repo, Some(parent))?
        .into_iter()
        .map(|(_, g)| g)
        .collect();
    if gaps.is_empty() {
        return Ok(());
    }
    let kids = children(ait, parent)?;
    let found = half_filed(ait, parent, &kids)?;
    let mine = found.as_ref().map(|(id, _)| id.as_str());
    if kids.iter().any(|k| {
        let id = k["id"].as_str();
        !closed(k) && id != closing && id != mine
    }) {
        return Ok(());
    }
    let c = db::open()?;
    if let Some(id) = db::kv_get(&c, &repo.project, &check_key(parent))? {
        return late(repo, parent, &id);
    }
    let e = match file(ait, parent, &gaps, found) {
        Ok(id) => {
            // One found half filed may be older than some of the gaps.
            let crit = ait.fresh(&["show", &id])?["criteria"].clone();
            let asked = |g: &Gap| {
                let line = criterion(g);
                crit.as_array()
                    .into_iter()
                    .flatten()
                    .any(|k| k["text"] == line.as_str())
            };
            let (covered, rest): (Vec<Gap>, Vec<Gap>) = gaps.into_iter().partition(asked);
            settle(repo, parent, &id, &covered)?;
            return if rest.is_empty() {
                Ok(())
            } else {
                late(repo, parent, &id)
            };
        }
        // A tracker that is busy or away refuses everything: wait.
        Err(e) if e.retryable => return Err(e),
        Err(e) => e,
    };
    let key = format!("gap_tries:{parent}");
    let n = db::kv_get(&c, &repo.project, &key)?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
        + 1;
    db::kv_set(&c, &repo.project, &key, &n.to_string())?;
    if n < TRIES {
        return Err(e);
    }
    let mut why = format!("ait refused the check issue under {parent}: {}", e.message);
    // One that was filed but never got ready would hold the parent for ever.
    if let Some((id, _)) = half_filed(ait, parent, &children(ait, parent)?)? {
        let reason = "aiq could not make it ready: its gaps went to the owner";
        if ait
            .call(&["state", &id, "dropped", "--reason", reason, "--force"])
            .is_err()
        {
            why.push_str(&format!("; {id} is still open and holds {parent}: drop it"));
        }
    }
    to_owner(repo, parent, &why)
}

/// Puts gaps the check issue `id` does not ask about to the owner.
fn late(repo: &Repo, parent: &str, id: &str) -> Result<()> {
    let why = format!("reported after {id} was filed to check {parent}");
    to_owner(repo, parent, &why)
}

/// The check issue among `kids` that an earlier pass filed and may not have
/// recorded, and whether it still has to be made ready.
fn half_filed(ait: &Ait, parent: &str, kids: &[Value]) -> Result<Option<(String, bool)>> {
    let title = title(parent);
    for k in kids {
        let id = k["id"].as_str().unwrap_or("");
        if k["title"] == title.as_str() && k["state"] != "dropped" && marked(&ait.show(id)?, parent)
        {
            return Ok(Some((id.to_string(), k["state"] == "planned")));
        }
    }
    Ok(None)
}

fn title(parent: &str) -> String {
    format!("Check what reviews said is still missing from {parent}")
}

/// Files the check issue, planned first and ready last, or finishes one
/// `found` half filed. Returns its id.
fn file(ait: &Ait, parent: &str, gaps: &[Gap], found: Option<(String, bool)>) -> Result<String> {
    let (id, planned) = match found {
        Some(f) => f,
        None => {
            let mut crit: Vec<String> = Vec::new();
            for g in gaps {
                let line = criterion(g);
                if !crit.contains(&line) {
                    crit.push(line);
                }
            }
            let from: String = gaps
                .iter()
                .map(|g| format!("\n- {} (review of {})", one_line(&g.text), g.from))
                .collect();
            let body = format!(
                "{MARK}{parent}\n\nReviews of {parent}'s other issues said these parts of its \
                 outcome did not hold yet:\n{from}\n\nCheck each on main. Build what is still \
                 missing. Where main already keeps one, cite the test that proves it as the \
                 criterion's evidence (`test:<key>`). When main keeps them all, finish with no \
                 commit: aiq closes this issue once the last green gate of main passed every \
                 cited test.\n"
            );
            let crit = crit.join("\n");
            let mut more = vec!["--body", &body, "--criteria", &crit, "--state", "planned"];
            let needs = crate::frame_plan::parent_needs(&ait.show(parent)?);
            if let Some(n) = &needs {
                more.extend(["--needs", n.as_str()]);
            }
            let v = ait::add_child(ait, parent, &title(parent), &more)?;
            (v["issue"]["id"].as_str().unwrap_or("").to_string(), true)
        }
    };
    if planned {
        ait.note(&id, "origin: agent reviews' `gap:` lines")?;
        ait.state(&id, "ready", "filed by aiq before its parent could close")?;
    }
    Ok(id)
}

/// The criterion that asks for gap `g`, as ait keeps it.
fn criterion(g: &Gap) -> String {
    let line = format!("Holds on main, proved by a test: {}", one_line(&g.text));
    ait_limits::cut(&line, ait_limits::TEXT_MAX)
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn settle(repo: &Repo, parent: &str, id: &str, gaps: &[Gap]) -> Result<()> {
    let c = db::open()?;
    db::write(&c, |c| {
        for g in gaps {
            db::kv_set(c, &repo.project, &kv_point(g.seq), id)?;
        }
        db::kv_set(c, &repo.project, &check_key(parent), id)?;
        events::append_on(
            c,
            repo,
            Some(parent),
            "gap",
            "filed",
            json!({"issue": id, "gaps": gaps.iter().map(|g| &g.text).collect::<Vec<_>>()}),
        )
    })
}

/// Puts the gaps still held against `parent` to the owner, with `why`.
fn to_owner(repo: &Repo, parent: &str, why: &str) -> Result<()> {
    let gaps = pending(repo, Some(parent))?;
    let c = db::open()?;
    db::write(&c, |c| {
        for (_, g) in &gaps {
            db::kv_set(c, &repo.project, &format!("gap_owner:{}", g.seq), why)?;
        }
        events::append_on(
            c,
            repo,
            Some(parent),
            "gap",
            "owner",
            json!({"reason": why, "gaps": gaps.iter().map(|(_, g)| &g.text).collect::<Vec<_>>()}),
        )
    })
}

/// Whether `show`'s body starts with the mark of `parent`'s check issue.
fn marked(show: &Value, parent: &str) -> bool {
    show["issue"]["body"]
        .as_str()
        .and_then(|b| b.lines().next())
        .and_then(|l| l.strip_prefix(MARK))
        .is_some_and(|p| p.trim() == parent)
}

/// Whether `show` is the check issue aiq recorded for its parent. The mark
/// alone proves nothing: any issue can carry the text.
fn is_check(repo: &Repo, show: &Value) -> Result<bool> {
    let issue = &show["issue"];
    let (Some(id), Some(p)) = (issue["id"].as_str(), issue["parent"].as_str()) else {
        return Ok(false);
    };
    let c = db::open()?;
    let filed = db::kv_get(&c, &repo.project, &check_key(p))?;
    Ok(filed.as_deref() == Some(id) && marked(show, p))
}

/// Whether `show` is a check issue whose worker ended well (`job` is its
/// record) and changed nothing.
pub fn unbuilt(repo: &Repo, cfg: &Config, show: &Value, job: &Value) -> Result<bool> {
    let cut = job["why"]
        .as_str()
        .is_some_and(|w| w.starts_with(crate::worker::SUBAGENT_CUT));
    if cut || !is_check(repo, show)? {
        return Ok(false);
    }
    let id = show["issue"]["id"].as_str().unwrap_or("");
    let full = format!("refs/heads/{}", crate::reconcile::task_branch(cfg, id));
    match git::commit(&repo.root, &full)? {
        Some(tip) => git::is_ancestor(&repo.root, &tip, &repo.main_ref(cfg)),
        None => Ok(true),
    }
}

/// Closes such a check issue as the worker's session `me` when main keeps
/// every promise already, or says why that is not proven.
pub fn finish(
    me: &Ait,
    repo: &Repo,
    cfg: &Config,
    job: i64,
    show: &Value,
) -> Result<std::result::Result<Value, String>> {
    // Main cannot move between the proof and the close.
    let _held = crate::landed::lock_wait(repo, PUBLISH_WAIT)?;
    let main = match kept(repo, cfg, show)? {
        Ok(m) => m,
        Err(w) => return Ok(Err(w)),
    };
    let id = show["issue"]["id"].as_str().unwrap_or("");
    let why = format!("holds on main at {main}: every criterion's test passed there");
    let g = show["claim"]["generation"].to_string();
    me.call(&["done", id, "--summary", &why, "--gen", &g])?;
    let data = json!({"job": job, "main": main});
    events::append(repo, Some(id), "gap", "kept", data)?;
    crate::reconcile::cleanup(repo, cfg, id, true);
    Ok(Ok(
        json!({"issue": id, "job": job, "state": "done", "reason": why}),
    ))
}

/// For a check issue built with no commit: the main commit that already
/// keeps every promise, or why that is not proven. Each criterion must cite
/// a test, and the full green gate of main's tree must have passed it.
fn kept(repo: &Repo, cfg: &Config, show: &Value) -> Result<std::result::Result<String, String>> {
    let mut main = crate::publish::main_sha(repo, cfg)?;
    let mut tree = crate::mainred::tree_of(repo, &main)?;
    // Between two full runs, main's last fully gated commit answers.
    if !crate::jobs::proven(repo, cfg, &tree)?
        && let Some(v) = crate::fullrun::verified(repo, &main)?
    {
        tree = crate::mainred::tree_of(repo, &v)?;
        main = v;
    }
    let c = db::open()?;
    let Some(gate) = db::gate_get(&c, &repo.project, &tree)?.filter(|g| g.result == "green") else {
        return Ok(Err(
            "it changed nothing, and main as it is now has no green gate to prove its criteria"
                .to_string(),
        ));
    };
    let crit = show["criteria"].as_array().cloned().unwrap_or_default();
    for k in &crit {
        let ev = k["evidence"].as_str().unwrap_or("");
        let tests = proof::keys(ev, "test");
        let why = if tests.is_empty() {
            Some("it cites no test".to_string())
        } else {
            tests
                .iter()
                .find_map(|t| proof::test_refusal(t, &gate.passed))
        };
        if let Some(w) = why {
            return Ok(Err(format!(
                "it changed nothing, and criterion {} is not proven on main: {w}",
                k["n"]
            )));
        }
    }
    Ok(if crit.is_empty() {
        Err("it changed nothing and has no criteria to prove".to_string())
    } else {
        Ok(main)
    })
}

/// The review brief's section on the parent's outcome, so that a reviewer
/// can tell a missing promise from one a sibling still builds.
pub fn section(ait: &Ait, id: &str, parent: &Value) -> Result<String> {
    let p = parent["issue"]["id"].as_str().unwrap_or("");
    let body = parent["issue"]["body"].as_str().unwrap_or("").trim();
    if body.is_empty() {
        return Ok(String::new());
    }
    let mut t = format!("\n## What {p} promises\n\n");
    let lines: Vec<&str> = body.lines().collect();
    t.push_str(&lines[..lines.len().min(PROMISE_LINES)].join("\n"));
    if lines.len() > PROMISE_LINES {
        t.push_str(&format!(
            "\n(the first {PROMISE_LINES} of {} lines)",
            lines.len()
        ));
    }
    t.push_str("\n\nIts other issues, which may still build the rest:\n\n");
    let mut any = false;
    for k in children(ait, p)? {
        let kid = k["id"].as_str().unwrap_or("");
        if kid != id && k["state"] != "dropped" {
            any = true;
            t.push_str(&format!(
                "- {kid} ({}): {}\n",
                k["state"].as_str().unwrap_or(""),
                k["title"].as_str().unwrap_or("")
            ));
        }
    }
    if !any {
        t.push_str("- none\n");
    }
    Ok(t)
}

/// The most lines of a parent's body a review brief shows.
const PROMISE_LINES: usize = 40;
