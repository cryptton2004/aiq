//! `aiq project add|list` (the registry in `AIQ_HOME`, design §12) and
//! `aiq allow <ID>` (the owner ships a change to a protected path).

use crate::config::{Config, Repo};
use crate::db;
use crate::error::{AiqError, Result};
use crate::home;
use crate::output::Output;
use serde_json::json;
use std::path::Path;

pub fn cmd_add(path: &Path, name: Option<&str>, weight: Option<&str>) -> Result<Output> {
    let repo = Repo::discover(path)?;
    // The project's own config must load before it is registered.
    let cfg = Config::load(&repo, None)?;
    let name = name
        .map(str::to_string)
        .unwrap_or_else(|| repo.name.clone());
    if !home::valid_name(&name) {
        return Err(AiqError::usage(format!(
            "project name '{name}' may use only letters, digits, '-' and '_'"
        )));
    }
    let weight = match weight {
        Some(w) => Some(
            w.parse::<u64>()
                .map_err(|_| AiqError::usage(format!("--weight {w} is not a whole number")))?,
        ),
        None => None,
    };
    home::register(&name, &repo.root, weight)?;
    Ok(Output::new(
        json!({"project": name, "path": repo.root, "config": cfg.file}),
        format!("registered {name} = {}", repo.root.display()),
    ))
}

pub fn cmd_list() -> Result<Output> {
    let list = home::projects()?;
    let mut t = String::new();
    let rows: Vec<_> = list
        .iter()
        .map(|p| {
            t.push_str(&format!(
                "{} {} (weight {})\n",
                p.name,
                p.path.display(),
                p.weight
            ));
            json!({"name": p.name, "path": p.path, "weight": p.weight})
        })
        .collect();
    if rows.is_empty() {
        t.push_str("no projects registered: aiq project add <path>\n");
    }
    Ok(Output::new(
        json!({"home": home::dir()?, "projects": rows}),
        t,
    ))
}

/// The registered project's root, for `--project <name>`.
pub fn root_of(name: &str) -> Result<std::path::PathBuf> {
    home::projects()?
        .into_iter()
        .find(|p| p.name == name)
        .map(|p| p.path)
        .ok_or_else(|| {
            AiqError::new("NOT_FOUND", format!("no project named '{name}'"))
                .next("aiq project list")
        })
}

/// Lets the current tip of `task/<ID>` through the protected-path check.
pub fn cmd_allow(repo: &Repo, cfg: &Config, id: &str) -> Result<Output> {
    let branch = crate::reconcile::task_branch(cfg, id);
    let tip = crate::git::commit(&repo.root, &format!("refs/heads/{branch}"))?
        .ok_or_else(|| AiqError::new("NOT_FOUND", format!("no branch {branch}")))?;
    let c = db::open()?;
    db::kv_set(&c, &repo.project, &format!("allow:{id}"), &tip)?;
    crate::events::append(repo, Some(id), "allow", "allowed", json!({"tip": tip}))?;
    Ok(Output::new(
        json!({"issue": id, "tip": tip}),
        format!(
            "{id} at {} may change protected paths; it lands on the next tick",
            tip.get(..10).unwrap_or(&tip)
        ),
    ))
}
