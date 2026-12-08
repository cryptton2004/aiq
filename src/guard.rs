//! Agents do not authorize their own work (design §14.2; slice S6).
//!
//! - An issue an agent session filed (`<prefix>build-`, `verify-`, `refine-`, `retro`,
//!   `evidence-`, `frame-`) and that an agent session moved to ready is not
//!   built: only the owner promotes agent work, unless `auto_promote = on`.
//!   aiq's own filings (the integrator's main-red bug) are not agent work.
//! - `ideas_per_day` (default 10) caps the ideas agent sessions file per
//!   project in 24 hours; aiq drops the extra ones, with the reason.
//!
//! ait's activity log is the origin record: who added an issue and who
//! moved it.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::events;
use serde_json::{Value, json};

const AGENT_KINDS: [&str; 6] = [
    "build-",
    "verify-",
    "evidence-",
    "frame-",
    "refine-",
    "retro",
];

pub fn is_agent(cfg: &Config, session: &str) -> bool {
    let prefix = cfg.get("session_prefix", "aiq-");
    session
        .strip_prefix(prefix.as_str())
        .is_some_and(|rest| AGENT_KINDS.iter().any(|k| rest.starts_with(k)))
}

/// Why `id` may not be built: agent work no owner promoted.
pub fn unpromoted(ait: &Ait, cfg: &Config, id: &str) -> Result<Option<String>> {
    if cfg.on("auto_promote") {
        return Ok(None);
    }
    let v = ait.call(&["activity", "--issue", id, "--limit", "500"])?;
    let evs = v["events"].as_array().cloned().unwrap_or_default();
    let Some(add) = evs.iter().find(|e| e["action"] == "add") else {
        return Ok(None);
    };
    let by = add["session"].as_str().unwrap_or("");
    if !is_agent(cfg, by) {
        return Ok(None);
    }
    let promoted_by = evs
        .iter()
        .rfind(|e| e["action"] == "state" && e["details"]["to"] == "ready")
        .or(Some(add))
        .and_then(|e| e["session"].as_str())
        .unwrap_or("");
    if is_agent(cfg, promoted_by) {
        return Ok(Some(format!(
            "{by} filed it and {promoted_by} made it ready: agent work is built only once the owner promotes it"
        )));
    }
    Ok(None)
}

/// Why an idea or planned issue may not be framed: an agent filed it and
/// only agents have moved it since.
pub fn unpromoted_idea(ait: &Ait, cfg: &Config, id: &str) -> Result<Option<String>> {
    if cfg.on("auto_promote") {
        return Ok(None);
    }
    let v = ait.call(&["activity", "--issue", id, "--limit", "500"])?;
    let evs = v["events"].as_array().cloned().unwrap_or_default();
    let by = evs
        .iter()
        .find(|e| e["action"] == "add")
        .and_then(|e| e["session"].as_str())
        .unwrap_or("");
    if !is_agent(cfg, by) {
        return Ok(None);
    }
    let owner_moved = evs
        .iter()
        .any(|e| e["action"] == "state" && !is_agent(cfg, e["session"].as_str().unwrap_or("")));
    Ok((!owner_moved).then(|| format!("{by} filed it: the owner promotes agent ideas")))
}

/// Drops the ideas agent sessions filed beyond `ideas_per_day` in 24 h.
pub fn cap_ideas(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let max = cfg.num("ideas_per_day")? as usize;
    let v = ait.call(&["activity", "--since", "24h", "--limit", "5000"])?;
    let filed: Vec<(String, String)> = v["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["action"] == "add" && e["details"]["state"] == "idea")
        .filter_map(|e| {
            let s = e["session"].as_str()?;
            is_agent(cfg, s).then(|| (e["issue"].as_str().unwrap_or("").to_string(), s.to_string()))
        })
        .collect();
    let mut rows = Vec::new();
    for (id, by) in filed.iter().skip(max) {
        if ait.show(id)?["issue"]["state"] != "idea" {
            continue;
        }
        let why = format!("over ideas_per_day ({max}): filed by {by}");
        ait.state(id, "dropped", &why)?;
        events::append(
            repo,
            Some(id),
            "guard",
            "dropped",
            json!({"by": by, "max": max}),
        )?;
        rows.push(json!({"issue": id, "state": "dropped", "reason": why}));
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_sessions() {
        let cfg = Config {
            file: None,
            values: Default::default(),
            file_values: Default::default(),
            dashboard: Default::default(),
            main_branch: "main".into(),
            worktrees: "w".into(),
        };
        assert!(is_agent(&cfg, "aiq-build-APP-1"));
        assert!(is_agent(&cfg, "aiq-verify-APP-2"));
        assert!(!is_agent(&cfg, "aiq-integrator"));
        assert!(!is_agent(&cfg, "owner"));
    }
}
