//! Promises a review said a parent issue does not keep yet (`gap:` lines).
//! A parent never closes over one quietly: before its last open child is
//! finished aiq files one check issue under it, which holds it open. What
//! that cannot cover (a parent closed by hand, a gap raised once the check
//! issue exists, a filing ait refuses) is put to the owner as a point.

use super::kv_point;
use crate::ait::{self, Ait};
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::{events, git, proof};
use rusqlite::params;
use serde_json::{Value, json};

/// The first line of a check issue's body, before its parent's id: how
/// aiq knows the issue again.
const MARK: &str = "aiq check: promises reviews said are missing from ";
/// Filings ait may refuse before the gaps go to the owner instead.
const TRIES: i64 = 3;
/// How long a filing in progress keeps another from starting.
const FILING_MS: i64 = 5 * 60 * 1000;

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
/// is still open.
fn check(ait: &Ait, repo: &Repo, parent: &str, closing: Option<&str>) -> Result<()> {
    let kids = children(ait, parent)?;
    let title = title(parent);
    // Filed by a tick that stopped before it was recorded.
    let mut found = None;
    for k in &kids {
        let id = k["id"].as_str().unwrap_or("");
        if k["title"] == title.as_str() && is_check(&ait.show(id)?) {
            found = Some((id.to_string(), k["state"] == "planned"));
        } else if !closed(k) && Some(id) != closing {
            return Ok(());
        }
    }
    let c = db::open()?;
    if let Some(id) = db::kv_get(&c, &repo.project, &check_key(parent))?
        && !id.starts_with("filing ")
    {
        return to_owner(
            repo,
            parent,
            &format!("reported after {id} was filed to check {parent}"),
        );
    }
    if !claim(repo, parent)? {
        return Err(AiqError::new(
            "BUSY",
            format!("the check issue of {parent} is being filed by another aiq pass"),
        )
        .next("the next aiq tick carries on"));
    }
    let gaps: Vec<Gap> = pending(repo, Some(parent))?
        .into_iter()
        .map(|(_, g)| g)
        .collect();
    if gaps.is_empty() {
        return unclaim(repo, parent);
    }
    match file(ait, parent, &title, &gaps, found) {
        Ok(id) => settle(repo, parent, &id, &gaps),
        Err(e) => {
            unclaim(repo, parent)?;
            // A tracker that is busy or away refuses everything: wait.
            if e.retryable {
                return Err(e);
            }
            let c = db::open()?;
            let key = format!("gap_tries:{parent}");
            let n = db::kv_get(&c, &repo.project, &key)?
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0)
                + 1;
            db::kv_set(&c, &repo.project, &key, &n.to_string())?;
            if n < TRIES {
                return Err(e);
            }
            to_owner(
                repo,
                parent,
                &format!("ait refused the check issue under {parent}: {}", e.message),
            )
        }
    }
}

fn title(parent: &str) -> String {
    format!("Check what reviews said is still missing from {parent}")
}

/// Takes the filing for `parent`; false while another pass has it.
fn claim(repo: &Repo, parent: &str) -> Result<bool> {
    let c = db::open()?;
    let now = events::now_i64();
    db::write(&c, |c| {
        let key = check_key(parent);
        let was = db::kv_get(c, &repo.project, &key)?;
        let free = match was.as_deref().map(|w| w.strip_prefix("filing ")) {
            None => true,
            Some(Some(at)) => at.parse::<i64>().map_or(true, |at| now - at > FILING_MS),
            // Filed already: nothing new holds this parent.
            Some(None) => false,
        };
        if free {
            db::kv_set(c, &repo.project, &key, &format!("filing {now}"))?;
        }
        Ok(free)
    })
}

fn unclaim(repo: &Repo, parent: &str) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "DELETE FROM kv WHERE project = ?1 AND key = ?2 AND value LIKE 'filing %'",
        params![repo.project, check_key(parent)],
    )
    .db()?;
    Ok(())
}

/// Files the check issue, planned first and ready last, or finishes one
/// `found` half filed. Returns its id.
fn file(
    ait: &Ait,
    parent: &str,
    title: &str,
    gaps: &[Gap],
    found: Option<(String, bool)>,
) -> Result<String> {
    let (id, planned) = match found {
        Some(f) => f,
        None => {
            let mut crit: Vec<String> = Vec::new();
            for g in gaps {
                let line = format!("Holds on main, proved by a test: {}", one_line(&g.text));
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
            let v = ait::add_child(ait, parent, title, &more)?;
            (v["issue"]["id"].as_str().unwrap_or("").to_string(), true)
        }
    };
    if planned {
        ait.note(&id, "origin: agent reviews' `gap:` lines")?;
        ait.state(&id, "ready", "filed by aiq before its parent could close")?;
    }
    Ok(id)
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

fn is_check(show: &Value) -> bool {
    show["issue"]["body"]
        .as_str()
        .is_some_and(|b| b.starts_with(MARK))
}

/// Whether `show` is a check issue whose worker ended well (`job` is its
/// record) and changed nothing.
pub fn unbuilt(repo: &Repo, cfg: &Config, show: &Value, job: &Value) -> Result<bool> {
    let cut = job["why"]
        .as_str()
        .is_some_and(|w| w.starts_with(crate::worker::SUBAGENT_CUT));
    if cut || !is_check(show) {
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
