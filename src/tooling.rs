//! Tooling work waits for the owner's go before it is built (2026-12-14).
//!
//! In two weeks 28 of 268 built issues changed protected paths (the gate,
//! its scripts, aiq's config) and were held after build, review and gate
//! for `aiq allow`: 238 hours of waiting, and most of it work the factory
//! had filed for itself. Such work now waits *before* it is built:
//!
//! - **Which issues.** One labelled `tooling_label` (default `tooling`;
//!   empty or `off` turns this off), or whose title, body or criteria name
//!   a path a protected glob matches (the same globs as the after-gate
//!   hold). The text match is a prediction: the item shows the path.
//! - **Not built or planned** until the owner's go: `aiq approve <ID>` or
//!   Build it (an `owner` `approved` event, once), a delegation of the
//!   issue, or the go of its parent. The go also counts as the owner's
//!   promotion for agent work. Work already built once (a rework, a resume)
//!   and aiq's own main-red bug never wait. Its build still meets the
//!   protected-path hold before its gate: the go is for spending workers on
//!   the work, the allow for its diff.
//! - **Waits on me** lists each one still waiting (a `tooling` `waiting`
//!   event, written once per issue when dispatch or planning passes it by,
//!   checked again when the page is read).
//! - Children and ideas aiq files that name a protected path get the label,
//!   so the planner's wording alone never decides.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use crate::output::Output;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

/// The label that marks tooling work, or `None` when the rule is off.
pub fn label(cfg: &Config) -> Option<String> {
    let l = cfg.get("tooling_label", "tooling").trim().to_string();
    (!l.is_empty() && l != "off").then_some(l)
}

/// The path-like words of `text` (they hold `/` or `\`), as repository
/// paths: `\` turned into `/`, quotes and punctuation around them dropped.
fn paths(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || "`'\"()[]{}<>,;|".contains(c))
        .filter(|w| (w.contains('/') || w.contains('\\')) && !w.contains("://"))
        .map(|w| {
            let w = w.replace('\\', "/");
            let w = w.trim_end_matches(['.', ':', '!', '?']);
            let w = w.split(':').next().unwrap_or(w);
            w.trim_start_matches("./").to_string()
        })
        .filter(|w| !w.is_empty() && !w.starts_with('/') && !w.contains(".."))
        .collect()
}

/// The first protected path `texts` name: a path a glob matches, a folder
/// (`dir/`) a glob lies under, or a file at the root a glob names exactly
/// (`AGENTS.md`).
pub fn names_protected(globs: &[String], texts: &[&str]) -> Option<String> {
    let root: Vec<&String> = globs
        .iter()
        .filter(|g| !g.contains(['/', '*', '?']) && g.contains('.'))
        .collect();
    texts.iter().find_map(|t| {
        paths(t)
            .into_iter()
            .find(|p| {
                globs.iter().any(|g| {
                    crate::glob::matches(g, p) || (p.ends_with('/') && g.starts_with(p.as_str()))
                })
            })
            .or_else(|| {
                t.split(|c: char| c.is_whitespace() || "`'\"()[]{}<>,;|".contains(c))
                    .map(|w| w.trim_end_matches(['.', ':', '!', '?']))
                    .find(|w| root.iter().any(|g| g.as_str() == *w))
                    .map(str::to_string)
            })
    })
}

/// Why `show` (an `ait show`) is tooling work, or `None`.
pub fn matched(cfg: &Config, root: &Path, show: &Value) -> Option<String> {
    let label = label(cfg)?;
    let i = &show["issue"];
    if i["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|l| l.as_str() == Some(label.as_str()))
    {
        return Some(format!("labelled {label}"));
    }
    let mut texts = vec![
        i["title"].as_str().unwrap_or(""),
        i["body"].as_str().unwrap_or(""),
    ];
    for c in show["criteria"].as_array().into_iter().flatten() {
        texts.push(c["text"].as_str().unwrap_or(""));
        texts.push(c["evidence"].as_str().unwrap_or(""));
    }
    let globs = crate::integrate::protected_globs(cfg, root);
    names_protected(&globs, &texts).map(|p| format!("names the protected path {p}"))
}

/// The `--labels` words for an issue aiq files from `texts`: the tooling
/// label when they name a protected path.
pub fn labels_for(cfg: &Config, root: &Path, texts: &[&str]) -> Vec<String> {
    let globs = crate::integrate::protected_globs(cfg, root);
    match label(cfg) {
        Some(l) if names_protected(&globs, texts).is_some() => vec!["--labels".into(), l],
        _ => Vec::new(),
    }
}

/// An agent's idea nobody promoted or approved: not planned yet.
pub fn held_idea(ait: &Ait, repo: &Repo, cfg: &Config, id: &str) -> Result<bool> {
    Ok(crate::guard::unpromoted_idea(ait, cfg, id)?.is_some() && !approved(repo, id)?)
}

/// The owner's go for `id`: an approval, or a delegation (the owner's
/// order is the approval).
pub fn approved(repo: &Repo, id: &str) -> Result<bool> {
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND issue = ?2
             AND ((kind = 'owner' AND to_state = 'approved')
               OR (kind = 'delegate' AND to_state = 'queued'))",
            params![repo.project, id],
            |r| r.get(0),
        )
        .db()?;
    Ok(n > 0)
}

/// Work aiq already started once (a rework or resume keeps its go), or
/// aiq's own filing (its main-red bug).
fn started_before(repo: &Repo, id: &str, show: &Value) -> Result<bool> {
    let aiq_own = show["notes"].as_array().into_iter().flatten().any(|n| {
        n["body"]
            .as_str()
            .is_some_and(|b| b.starts_with("origin: aiq "))
    });
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND issue = ?2 AND kind = 'build'",
            params![repo.project, id],
            |r| r.get(0),
        )
        .db()?;
    Ok(aiq_own || n > 0)
}

/// Why `id` may not be built or planned yet: tooling work without the
/// owner's go (its own, a delegation, or its parent's). Records it once
/// for Waits on me.
pub fn waits(repo: &Repo, cfg: &Config, id: &str, show: &Value) -> Result<Option<String>> {
    let Some(why) = matched(cfg, &repo.root, show) else {
        return Ok(None);
    };
    let parent = show["issue"]["parent"].as_str().unwrap_or("");
    if approved(repo, id)?
        || (!parent.is_empty() && approved(repo, parent)?)
        || started_before(repo, id, show)?
    {
        return Ok(None);
    }
    let c = db::open()?;
    let seen: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE project = ?1 AND issue = ?2
             AND kind = 'tooling' AND to_state = 'waiting'",
            params![repo.project, id],
            |r| r.get(0),
        )
        .db()?;
    if seen == 0 {
        events::append(repo, Some(id), "tooling", "waiting", json!({"why": why}))?;
    }
    Ok(Some(format!(
        "tooling work waits for the owner's go ({why}). NEXT: aiq approve {id}"
    )))
}

/// The tooling issues waiting for the owner's go, oldest first:
/// `(id, why, at_ms)`. The caller keeps those still open.
pub fn waiting(repo: &Repo) -> Result<Vec<(String, String, i64)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT e.issue, COALESCE(json_extract(e.data, '$.why'), ''), MIN(e.at_ms)
             FROM events e WHERE e.project = ?1 AND e.kind = 'tooling' AND e.to_state = 'waiting'
             AND e.issue IS NOT NULL AND NOT EXISTS (SELECT 1 FROM events o
               WHERE o.project = e.project AND o.issue = e.issue
               AND ((o.kind = 'owner' AND o.to_state IN ('approved', 'dropped'))
                 OR (o.kind = 'delegate' AND o.to_state = 'queued')))
             GROUP BY e.issue ORDER BY MIN(e.at_ms), e.issue",
        )
        .db()?;
    st.query_map(params![repo.project], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// `aiq approve <ID>` and Build it: the owner's go, recorded once (a
/// second answer changes nothing and counts no second touch). Refused
/// inside a worker.
pub fn approve(ait: &Ait, repo: &Repo, cfg: &Config, id: &str) -> Result<Value> {
    if std::env::var("AIQ_JOB_TOKEN").is_ok_and(|v| !v.is_empty()) {
        return Err(AiqError::new(
            "REFUSED",
            "aiq approve is the owner's: a worker never approves work",
        ));
    }
    let show = ait.show(id)?;
    let why = matched(cfg, &repo.root, &show);
    let already = approved(repo, id)?;
    if !already {
        events::append(
            repo,
            Some(id),
            "owner",
            "approved",
            json!({"reason": "the owner's go", "matched": why}),
        )?;
    }
    let (then, waits) = crate::offer::prospect(ait, repo, cfg, id)?;
    let mut v = json!({"issue": id, "approved": true, "already": already, "matched": why,
        "text": crate::offer::sentence(id, &then, &waits)});
    if let (Some(o), Value::Object(f)) = (v.as_object_mut(), crate::offer::fields(&then, &waits)) {
        o.extend(f);
    }
    Ok(v)
}

/// A planning job's output: its `aiq:` lines are recorded for the owner,
/// and one with no child but `aiq:` lines notes the parent framed into no
/// issue (so it is not planned again) instead of blocking it.
pub fn proposed(
    ait: &Ait,
    repo: &Repo,
    id: &str,
    job: i64,
    text: &str,
    no_children: bool,
) -> Result<Option<Value>> {
    let lines = aiq_lines(text);
    crate::points::record_aiq(repo, id, job, &lines)?;
    let asks_owner = text
        .lines()
        .any(|l| l.trim().to_lowercase().starts_with("owner:"));
    if lines.is_empty() || !no_children || asks_owner {
        return Ok(None);
    }
    ait.note(
        id,
        &format!("framed into no issue: frame job {job} proposed its needs for aiq"),
    )?;
    events::append(
        repo,
        Some(id),
        "frame",
        "proposed",
        json!({"job": job, "aiq": lines.len()}),
    )?;
    Ok(Some(
        json!({"issue": id, "kind": "frame", "job": job, "state": "proposed",
        "reason": "its needs belong in aiq: nothing filed"}),
    ))
}

pub fn cmd_approve(repo: &Repo, cfg: &Config, id: &str) -> Result<Output> {
    if id.trim().is_empty() {
        return Err(AiqError::usage("one issue id: aiq approve <ID>"));
    }
    let ait = Ait::new(repo, cfg)?;
    let v = approve(&ait, repo, cfg, id)?;
    let mut text = v["text"].as_str().unwrap_or("").to_string();
    if v["matched"].is_string() {
        text.push_str("; a change to protected paths still waits for `aiq allow` after its gate");
    }
    if v["already"] == true {
        text.push_str(" (approved before; nothing new recorded)");
    }
    Ok(Output::new(v, text))
}

/// The paragraph planning and retro briefs carry: what waits for the owner,
/// and how to propose what aiq itself should do.
pub fn brief(cfg: &Config, root: &Path) -> String {
    if label(cfg).is_none() {
        return String::new();
    }
    let globs = crate::integrate::protected_globs(cfg, root).join(", ");
    format!(
        "\n## Tooling waits for the owner\n\nWork that changes the gate, its checks or aiq's \
         config (the protected paths: {globs}) is not built until the owner approves it, so \
         propose it only when the evidence above calls for it, and name the files it would \
         change. A need that is not specific to this project (rechecks, flaky tests, review \
         inputs, gate time, CI results) belongs in aiq, not here: write it as \
         `aiq: <title> | <why>` instead of a child or an idea. aiq files nothing for those \
         lines; the owner reads them.\n"
    )
}

/// The `aiq: <title> | <why>` lines of a planning or retro job's output.
pub fn aiq_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k.trim().eq_ignore_ascii_case("aiq") && !v.trim().is_empty())
                .then(|| v.trim().to_string())
        })
        .take(5)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn globs() -> Vec<String> {
        ["tools/aiq/*.cfg", "ci/checks/*.sh", "ci/lib/"]
            .map(String::from)
            .to_vec()
    }

    #[test]
    fn a_named_protected_path_is_tooling() {
        let g = globs();
        let hit = |t: &str| names_protected(&g, &[t]);
        assert_eq!(
            hit("Speed up `ci/checks/gate.sh`."),
            Some("ci/checks/gate.sh".into())
        );
        assert_eq!(
            hit(r"edit ci\checks\gate.sh:42 please"),
            Some("ci/checks/gate.sh".into())
        );
        assert_eq!(
            hit("see ./tools/aiq/default.cfg"),
            Some("tools/aiq/default.cfg".into())
        );
        assert_eq!(hit("all of ci/lib/"), Some("ci/lib/".into()));
        assert_eq!(hit("in tools/aiq/"), Some("tools/aiq/".into()));
        // Words that only look like paths, and paths no glob protects.
        assert_eq!(hit("input/output and 3/4 of src/app/cart.rs"), None);
        assert_eq!(hit("https://example.com/ci/checks/x.sh"), None);
        assert_eq!(hit("../ci/checks/x.sh or /ci/checks/x.sh"), None);
        assert_eq!(hit("no paths at all"), None);
    }

    #[test]
    fn a_protected_root_file_is_matched_by_its_exact_name() {
        let g = vec!["AGENTS.md".to_string(), "ci/checks/*.sh".to_string()];
        let hit = |t: &str| names_protected(&g, &[t]);
        assert_eq!(hit("tighten AGENTS.md rules"), Some("AGENTS.md".into()));
        assert_eq!(hit("docs/AGENTS.md.bak and MYAGENTS.md"), None);
    }

    #[test]
    fn the_label_can_be_switched_off() {
        let on = Config::from_text("").unwrap();
        assert_eq!(label(&on), Some("tooling".into()));
        for v in ["off", "", " off "] {
            let c = Config::from_text(&format!("tooling_label = {v}\n")).unwrap();
            assert_eq!(label(&c), None, "{v:?}");
        }
        let custom = Config::from_text("tooling_label = infra\n").unwrap();
        assert_eq!(label(&custom), Some("infra".into()));
    }

    #[test]
    fn aiq_lines_are_read_and_capped() {
        let t = "idea: A | b\naiq: Recheck failed tests | three reds\nAIQ:  \nAiq: X | y\n";
        assert_eq!(
            aiq_lines(t),
            vec!["Recheck failed tests | three reds", "X | y"]
        );
        let many = "aiq: a\n".repeat(9);
        assert_eq!(aiq_lines(&many).len(), 5);
    }
}
