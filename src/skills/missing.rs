//! Skills a role names that this PC does not have: said once when that
//! changes, and kept as one line for the owner until they are found or no
//! longer named.

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::waits_text::fact;
use crate::{db, events};
use serde_json::{Value, json};

fn key(kind: &str) -> String {
    format!("skills_missing:{kind}")
}

/// Records what a job of `kind` just did not find.
pub fn note(repo: &Repo, kind: &str, issue: &str, missing: &[String]) -> Result<()> {
    let c = db::open()?;
    let now = missing.join(",");
    if db::kv_get(&c, &repo.project, &key(kind))?.unwrap_or_default() == now {
        return Ok(());
    }
    db::kv_set(&c, &repo.project, &key(kind), &now)?;
    let what = if missing.is_empty() {
        "found"
    } else {
        "missing"
    };
    let data = json!({"kind": kind, "skills": missing});
    events::append(
        repo,
        (!issue.is_empty()).then_some(issue),
        "skills",
        what,
        data,
    )?;
    Ok(())
}

/// One entry per kind of job that runs without a skill it names.
pub fn standing(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut out = Vec::new();
    for kind in super::ROLES {
        let named = super::names(cfg, kind);
        let gone: Vec<String> = db::kv_get(&c, &repo.project, &key(kind))?
            .unwrap_or_default()
            .split(',')
            .filter(|s| named.iter().any(|n| n == s))
            .map(str::to_string)
            .collect();
        if !gone.is_empty() {
            let reason = format!(
                "{kind} jobs run without {}: Claude Code on this PC does not have it. NEXT: \
                 install or turn on its plugin, or set skills.{kind} = none",
                gone.join(", ")
            );
            out.push(json!({"kind": kind, "skills": gone, "reason": reason}));
        }
    }
    Ok(out)
}

/// The Waits on me items for them.
pub fn items(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    Ok(standing(repo, cfg)?
        .iter()
        .map(|s| {
            let kind = s["kind"].as_str().unwrap_or("");
            json!({"kind": "Missing skill", "tone": "warn", "id": "", "title": kind,
                "since": "", "ask": s["reason"],
                "headline": format!("{kind} jobs run without a skill they name"),
                "facts": [fact("What happened", s["reason"].as_str().unwrap_or("")),
                    fact("Next step", &format!("Install or turn on the plugin in Claude Code, \
                        or set `skills.{kind} = none`."))],
                "change": "Jobs run without it meanwhile; the item clears once a job finds it.",
                "why": "aiq cannot install a plugin for your account.",
                "options": [{"label": "Open the settings", "link": "#settings"}],
                "cmd": "aiq status"})
        })
        .collect())
}
