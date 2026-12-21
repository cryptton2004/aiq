//! What aiq may build or plan now: the one answer every reader asks
//! (dispatch, planning, the idle alarm, demand, `aiq approve`), 2026-12-14.
//!
//! ait offers only issues its approvals file covers (`ait next`, `ait next
//! --frame`). The owner's go in aiq (`aiq approve <ID>`, Build it, a
//! delegation, or the go of the issue's parent) used to change nothing for
//! an issue that file did not cover: ait never offered it, so it was never
//! built, planned or even listed. Now:
//!
//! - **Building:** ait's offer, plus every ready issue `ait next --explain
//!   --all` holds back *only* for approval (needs done, unclaimed, a type
//!   aiq builds, room under ait's WIP limits) that has the owner's go.
//! - **Planning:** ait's `--frame` offer, plus every unclaimed idea or
//!   planned issue ait does not offer that has the owner's go.
//! - Both in priority order: ait's own order first, the added issues after
//!   ait's issues of the same priority.
//! - **Listing:** with `list_tooling`, an uncovered tooling issue without
//!   the go is recorded for Waits on me (`tooling::waits`), never offered.
//!   Agent ideas nobody promoted are left out, so the list does not flood.
//!   Uncovered issues that are not tooling stay held, silently, until the
//!   owner approves them.
//!
//! `ait claim` does not check needs, so this module does (from the
//! blockers ait reports) before an uncovered issue is offered.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashSet;

/// ait's approval codes (`next --explain`): blockers that say only that
/// no approvals-file entry covers the issue (now).
const APPROVAL: &[&str] = &[
    "NOT_APPROVED",
    "FRAME_ONLY",
    "EXCLUDED",
    "EXPIRED",
    "NOT_STARTED",
    "NO_APPROVALS_FILE",
];

/// The uncovered issues whose text is read (`ait show`) per call to see
/// whether they are tooling work.
const SCAN: usize = 100;

/// Held back by nothing but the approvals file.
pub fn only_approval(blockers: &[Value]) -> bool {
    !blockers.is_empty()
        && blockers
            .iter()
            .all(|b| APPROVAL.contains(&b["code"].as_str().unwrap_or("")))
}

/// Issues with the owner's go in aiq: an approval or a delegation.
pub fn approved_ids(repo: &Repo) -> Result<HashSet<String>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT DISTINCT issue FROM events WHERE project = ?1 AND issue IS NOT NULL
             AND ((kind = 'owner' AND to_state = 'approved')
               OR (kind = 'delegate' AND to_state = 'queued'))",
        )
        .db()?;
    st.query_map(params![repo.project], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<HashSet<String>>>()
        .db()
}

fn has_go(go: &HashSet<String>, i: &Value) -> bool {
    let id = i["id"].as_str().unwrap_or("");
    let parent = i["parent"].as_str().unwrap_or("");
    go.contains(id) || (!parent.is_empty() && go.contains(parent))
}

fn rank(i: &Value) -> u8 {
    match i["priority"].as_str() {
        Some(p) if p.len() == 2 && p.starts_with('P') => p.as_bytes()[1],
        _ => b'9',
    }
}

/// `offered` (ait's order) with `added` merged in by priority: within a
/// priority ait's issues first, then the added ones in their order.
pub fn merge(offered: Vec<Value>, added: Vec<Value>) -> Vec<Value> {
    let mut all = offered;
    all.extend(added);
    all.sort_by_key(rank);
    all
}

/// Records an uncovered issue as tooling work waiting for the go, when it
/// is tooling and not an agent idea nobody promoted. `scanned` caps the
/// `ait show` reads.
fn note_tooling(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    i: &Value,
    scanned: &mut usize,
) -> Result<()> {
    let Some(id) = i["id"].as_str() else {
        return Ok(());
    };
    if crate::tooling::label(cfg).is_none() || *scanned >= SCAN {
        return Ok(());
    }
    *scanned += 1;
    let show = ait.show(id)?;
    if crate::tooling::matched(cfg, &repo.root, &show).is_none() {
        return Ok(());
    }
    if i["state"] == "idea" && crate::tooling::held_idea(ait, repo, cfg, id)? {
        return Ok(());
    }
    crate::tooling::waits(repo, cfg, id, &show)?;
    Ok(())
}

/// The ready issues aiq may build now for `prefix`, in order (see the
/// module notes). With `list_tooling`, uncovered tooling work is recorded
/// for Waits on me.
pub fn build(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    prefix: Option<&str>,
    list_tooling: bool,
) -> Result<Vec<Value>> {
    let offered = ait.next(prefix)?;
    let mut args = vec!["next", "--explain", "--all"];
    let mut list = vec!["list", "--state", "ready", "--limit", "1000"];
    if let Some(p) = prefix {
        args.extend(["--prefix", p]);
        list.extend(["--prefix", p]);
    }
    let held: HashSet<String> = ait.call(&args)?["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["offered"] != true)
        .filter(|r| only_approval(r["blockers"].as_array().map_or(&[], |a| a)))
        .filter_map(|r| r["id"].as_str().map(str::to_string))
        .collect();
    if held.is_empty() {
        return Ok(offered);
    }
    let go = approved_ids(repo)?;
    let mut added = Vec::new();
    let mut scanned = 0;
    for i in ait.call(&list)?["issues"].as_array().into_iter().flatten() {
        if !i["id"].as_str().is_some_and(|id| held.contains(id)) || !i["claim"].is_null() {
            continue;
        }
        if has_go(&go, i) {
            added.push(i.clone());
        } else if list_tooling {
            note_tooling(ait, repo, cfg, i, &mut scanned)?;
        }
    }
    Ok(merge(offered, added))
}

/// The idea and planned issues aiq may plan now, in order (see the module
/// notes). With `list_tooling`, uncovered tooling work is recorded.
pub fn frame(ait: &Ait, repo: &Repo, cfg: &Config, list_tooling: bool) -> Result<Vec<Value>> {
    let v = ait.call(&["next", "--frame", "--limit", "100"])?;
    let offered: Vec<Value> = v["issues"].as_array().cloned().unwrap_or_default();
    let seen: HashSet<&str> = offered.iter().filter_map(|i| i["id"].as_str()).collect();
    let go = approved_ids(repo)?;
    let mut added = Vec::new();
    let mut scanned = 0;
    let all = ait.call(&["list", "--state", "idea,planned", "--limit", "1000"])?;
    for i in all["issues"].as_array().into_iter().flatten() {
        let Some(id) = i["id"].as_str() else {
            continue;
        };
        if seen.contains(id) || !i["claim"].is_null() || i["type"] == "review" {
            continue;
        }
        if has_go(&go, i) {
            added.push(i.clone());
        } else if list_tooling {
            note_tooling(ait, repo, cfg, i, &mut scanned)?;
        }
    }
    Ok(merge(offered, added))
}

/// Framed once (by aiq or by hand): its children carry the work.
fn framed(ait: &Ait, show: &Value) -> Result<bool> {
    let noted = show["notes"].as_array().into_iter().flatten().any(|n| {
        n["body"]
            .as_str()
            .is_some_and(|b| b.starts_with("framed into "))
    });
    let id = show["issue"]["id"].as_str().unwrap_or("");
    Ok(noted
        || ait.call(&["list", "--parent", id, "--all"])?["issues"]
            .as_array()
            .is_some_and(|a| a.iter().any(|k| k["state"] != "dropped")))
}

/// What happens to `id` now that it has the owner's go: `("build", [])`,
/// `("plan", [])`, `("waits", [what it still waits for])` or `("none",
/// [why])` for an issue already past building.
pub fn prospect(ait: &Ait, repo: &Repo, cfg: &Config, id: &str) -> Result<(String, Vec<String>)> {
    let show = ait.show(id)?;
    let i = &show["issue"];
    let state = i["state"].as_str().unwrap_or("");
    let mut waits = Vec::new();
    if matches!(state, "done" | "released" | "dropped" | "in_review") {
        return Ok(("none".into(), vec![format!("it is {state} already")]));
    }
    if matches!(state, "blocked" | "decision") {
        let why = i["reason"].as_str().unwrap_or("");
        waits.push(format!("its {state} state to be resolved ({why})"));
    }
    if show["claim"]["status"] == "live" {
        let who = show["claim"]["session"].as_str().unwrap_or("someone");
        waits.push(format!("the claim {who} holds on it"));
    }
    if let Some(q) = crate::frame::open_question(&show) {
        waits.push(format!(
            "the answer to its open question ({})",
            crate::output::line(&q, 120)
        ));
    }
    match state {
        "ready" => {
            if matches!(i["type"].as_str(), Some("review" | "milestone" | "release")) {
                return Ok((
                    "none".into(),
                    vec![format!(
                        "a {} is not built",
                        i["type"].as_str().unwrap_or("")
                    )],
                ));
            }
            let x = ait.call(&["next", "--explain", id])?;
            for b in x["blockers"].as_array().into_iter().flatten() {
                let code = b["code"].as_str().unwrap_or("");
                if !APPROVAL.contains(&code) && code != "CLAIMED" {
                    waits.push(b["message"].as_str().unwrap_or(code).to_string());
                }
            }
            // ait's own blockers are listed above; the wait note and a
            // parent's children are aiq's.
            if let Some(w) = crate::waits::note_wait(ait, repo, cfg, id, &show)? {
                waits.push(w);
            }
            if let Some(w) = crate::deps::children(ait, &show) {
                waits.push(w);
            }
            Ok(verdict("build", waits))
        }
        "idea" | "planned" => {
            if framed(ait, &show)? {
                return Ok((
                    "none".into(),
                    vec!["it is framed already: its children carry the work".into()],
                ));
            }
            if !crate::frame::idle_enabled(cfg) {
                waits.push("planning, which is off (frame_when_idle)".into());
            }
            Ok(verdict("plan", waits))
        }
        _ => Ok(verdict("waits", waits)),
    }
}

fn verdict(then: &str, waits: Vec<String>) -> (String, Vec<String>) {
    if waits.is_empty() {
        (then.into(), waits)
    } else {
        ("waits".into(), waits)
    }
}

/// The sentence `aiq approve` says about what happens next.
pub fn sentence(id: &str, then: &str, waits: &[String]) -> String {
    match then {
        "build" => format!("{id} will be built when a worker is free"),
        "plan" => format!("{id} will be planned when a worker is free"),
        "none" => format!("{id} is approved; nothing to start: {}", waits.join("; ")),
        _ => format!("{id} is approved; it still waits for {}", waits.join("; ")),
    }
}

/// The answer's JSON fields.
pub fn fields(then: &str, waits: &[String]) -> Value {
    json!({"then": then, "waits_for": waits})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_approvals_file_holds_it() {
        let b =
            |codes: &[&str]| -> Vec<Value> { codes.iter().map(|c| json!({"code": c})).collect() };
        assert!(only_approval(&b(&["NOT_APPROVED"])));
        assert!(only_approval(&b(&["FRAME_ONLY", "EXPIRED"])));
        assert!(!only_approval(&b(&["NEEDS", "NOT_APPROVED"])));
        assert!(!only_approval(&b(&["CLAIMED", "NOT_APPROVED"])));
        assert!(!only_approval(&b(&["WIP_LIMIT", "NOT_APPROVED"])));
        assert!(!only_approval(&b(&[])), "offered: nothing to add");
    }

    #[test]
    fn added_issues_follow_ait_within_their_priority() {
        let i = |id: &str, p: &str| json!({"id": id, "priority": p});
        let offered = vec![i("A", "P1"), i("B", "P2"), i("C", "P2")];
        let added = vec![i("X", "P2"), i("Y", "P0"), i("Z", "P3")];
        let ids: Vec<String> = merge(offered, added)
            .iter()
            .map(|v| v["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["Y", "A", "B", "C", "X", "Z"]);
    }

    #[test]
    fn the_go_of_the_issue_or_its_parent_counts() {
        let go: HashSet<String> = ["F".to_string()].into();
        assert!(has_go(&go, &json!({"id": "F"})));
        assert!(has_go(&go, &json!({"id": "K", "parent": "F"})));
        assert!(!has_go(&go, &json!({"id": "K", "parent": "G"})));
        assert!(!has_go(&go, &json!({"id": "K", "parent": null})));
    }

    #[test]
    fn the_sentence_says_what_happens_next() {
        assert_eq!(
            sentence("A-1", "build", &[]),
            "A-1 will be built when a worker is free"
        );
        assert_eq!(
            sentence("A-1", "waits", &["needs A-0 (ready) first".into()]),
            "A-1 is approved; it still waits for needs A-0 (ready) first"
        );
    }
}
