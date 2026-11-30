//! `aiq project add|list` (the registry in `AIQ_HOME`, design §12) and
//! `aiq allow <ID>` (the owner ships a change to a protected path).

use crate::config::{Config, Repo};
use crate::db::{self, Db};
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

/// kv project for machine-wide settings (no project is named `*`).
const MACHINE: &str = "*";

/// `aiq workers [<n>|off]`: the machine-wide cap on worker processes, over
/// every project (design §12). Each project's own `workers` still applies.
pub fn cmd_workers(to: Option<&str>) -> Result<Output> {
    let c = db::open()?;
    if let Some(v) = to {
        let v = match v {
            "off" => String::new(),
            n => n
                .parse::<u64>()
                .map_err(|_| AiqError::usage("workers takes a whole number or off"))?
                .to_string(),
        };
        db::kv_set(&c, MACHINE, "workers", &v)?;
    }
    let cap = machine_cap()?;
    Ok(Output::new(
        json!({"workers": cap}),
        match cap {
            Some(n) => format!("at most {n} workers on this machine, over every project"),
            None => "no machine-wide cap: each project's `workers` applies".to_string(),
        },
    ))
}

fn machine_cap() -> Result<Option<usize>> {
    let c = db::open()?;
    Ok(db::kv_get(&c, MACHINE, "workers")?.and_then(|v| v.parse::<usize>().ok()))
}

/// The worker slots this project may use: its `workers`, lowered by the
/// machine-wide cap less the jobs running in other projects and the slots
/// kept for hungrier projects. The reason is set when the cap binds.
pub fn worker_slots(repo: &Repo, own: usize) -> Result<(usize, Option<String>)> {
    let Some(cap) = machine_cap()? else {
        return Ok((own, None));
    };
    let c = db::open()?;
    let elsewhere: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project != ?1 AND state IN ('starting', 'running')",
            rusqlite::params![repo.project],
            |r| r.get(0),
        )
        .db()?;
    let free = cap.saturating_sub(usize::try_from(elsewhere).unwrap_or(usize::MAX));
    // Fair share (design §12): a slot is kept for each project that waits
    // with less recent worker time for its weight.
    let kept = crate::share::kept_for_others(&repo.project)?;
    let mine = free.saturating_sub(kept.len());
    Ok(if mine < own {
        let why = if kept.is_empty() || free >= own {
            format!("the machine's {cap} workers are busy ({elsewhere} in other projects)")
        } else {
            format!(
                "fair share: {} slot(s) kept for {} (less recent worker time for its weight)",
                kept.len().min(free),
                kept.join(", ")
            )
        };
        (mine, Some(why))
    } else {
        (own, None)
    })
}
