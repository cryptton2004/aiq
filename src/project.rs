//! `aiq project add|list` (the registry in `AIQ_HOME`, design §12) and
//! `aiq allow <ID>` (the owner ships a change to a protected path).

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::home;
use crate::output::Output;
use serde_json::json;
use std::path::Path;

pub mod capacity;

/// `aiq project add|list|remove|pause|resume`.
pub fn cmd(a: &crate::args::Args) -> Result<Output> {
    let what = "add <path> | list | remove <name> | pause <name> [--reason r] | resume <name>";
    let sub = a.exactly_at_least(1, what)?;
    match sub[0].as_str() {
        "add" => {
            a.allow(&["name", "weight", "ait"])?;
            let p = a.exactly(2, "add <path>")?[1].clone();
            cmd_add(
                &std::path::PathBuf::from(p),
                a.opt("name"),
                a.opt("weight"),
                a.opt("ait"),
            )
        }
        "list" => {
            a.allow(&[])?;
            a.exactly(1, "list")?;
            cmd_list()
        }
        "remove" => {
            a.allow(&[])?;
            cmd_remove(&a.exactly(2, "remove <name>")?[1])
        }
        "pause" => {
            a.allow(&["reason"])?;
            cmd_hold(
                &a.exactly(2, "pause <name>")?[1],
                Some(a.opt("reason").unwrap_or("by the owner")),
            )
        }
        "resume" => {
            a.allow(&[])?;
            cmd_hold(&a.exactly(2, "resume <name>")?[1], None)
        }
        other => Err(AiqError::usage(format!("unknown 'project {other}'"))),
    }
}

/// Whether `aiq run` serves a project this tick: it stops serving one
/// that was removed, and skips the ticks of one that is paused.
#[derive(Debug, PartialEq)]
pub enum Standing {
    Active,
    Paused(String),
    Removed,
}

pub fn standing(name: &str) -> Result<Standing> {
    if !home::projects()?.iter().any(|p| p.name == name) {
        return Ok(Standing::Removed);
    }
    let c = db::open()?;
    Ok(
        match db::kv_get(&c, name, "project_paused")?.filter(|r| !r.is_empty()) {
            Some(r) => Standing::Paused(r),
            None => Standing::Active,
        },
    )
}

/// `aiq project remove <name>`: out of the registry, so the running `aiq
/// run` stops serving it at its next tick (no restart). Refused while a
/// job of it is running. Its history in aiq.db, its config, its ait and
/// its repository are left as they are; `aiq project add` brings it back.
fn cmd_remove(name: &str) -> Result<Output> {
    root_of(name)?;
    let c = db::open()?;
    let running: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND state IN ('starting', 'running')",
            rusqlite::params![name],
            |r| r.get(0),
        )
        .db()?;
    if running > 0 {
        return Err(AiqError::new(
            "REFUSED",
            format!("{name} has {running} job(s) running; removing it now would orphan them"),
        )
        .next(format!(
            "aiq pause --project {name}, wait for its jobs to end, then aiq project remove {name}"
        )));
    }
    home::unregister(name)?;
    db::kv_set(&c, name, "project_paused", "")?;
    Ok(Output::new(
        json!({"project": name, "removed": true}),
        format!("removed {name}: aiq run stops serving it at its next tick (its history is kept)"),
    ))
}

/// `aiq project pause <name> [--reason r]` / `aiq project resume <name>`:
/// the whole project stops (no builds, reviews, gates or publishes) or
/// starts again, at the running `aiq run`'s next tick. Running jobs end on
/// their own and are collected after the resume. `aiq pause` stops only
/// new workers.
fn cmd_hold(name: &str, reason: Option<&str>) -> Result<Output> {
    let root = root_of(name)?;
    let c = db::open()?;
    db::kv_set(&c, name, "project_paused", reason.unwrap_or(""))?;
    let repo = Repo::discover(&root)?;
    crate::events::append(
        &repo,
        None,
        "setting",
        if reason.is_some() {
            "paused"
        } else {
            "resumed"
        },
        json!({"setting": "project_paused", "reason": reason.unwrap_or("")}),
    )?;
    Ok(Output::new(
        json!({"project": name, "project_paused": reason}),
        match reason {
            Some(r) => {
                format!("{name} is paused ({r}): aiq run skips it until aiq project resume {name}")
            }
            None => format!("{name} is served again"),
        },
    ))
}

/// `aiq project add <path> [--name n] [--weight w] [--ait <program>|off]`.
/// Adding a registered folder again updates it; what is not given is kept.
pub fn cmd_add(
    path: &Path,
    name: Option<&str>,
    weight: Option<&str>,
    ait: Option<&str>,
) -> Result<Output> {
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
    let change = match ait {
        None => home::AitChange::Keep,
        Some("off") => home::AitChange::Clear,
        // The ait aiq ships, whatever the config or AIT_EXE say.
        Some("bundled") => home::AitChange::Set(std::path::PathBuf::from("bundled")),
        Some(a) => home::AitChange::Set(ait_program(a)?),
    };
    home::register(&name, &repo.root, weight, change)?;
    // Read back, so the answer shows the ait this project now uses.
    let repo = Repo::discover(&repo.root)?;
    let (words, from) = crate::ait::resolve(&repo, &cfg)?;
    Ok(Output::new(
        json!({"project": name, "path": repo.root, "config": cfg.file,
               "ait": words.join(" "), "ait_from": from}),
        format!(
            "registered {name} = {}\nait: {} (from {from})",
            repo.root.display(),
            words.join(" ")
        ),
    ))
}

/// The `--ait` program as an absolute path (a relative one is from the
/// folder the command runs in), refused unless it is a file.
fn ait_program(a: &str) -> Result<std::path::PathBuf> {
    let p = std::path::PathBuf::from(a);
    let p = if p.is_relative() {
        // Components, so `tools/ait.exe` is kept with the platform's slashes.
        std::env::current_dir()?.join(p.components().collect::<std::path::PathBuf>())
    } else {
        p
    };
    if !p.is_file() {
        return Err(AiqError::new(
            "NOT_FOUND",
            format!("--ait {a}: no such file ({})", p.display()),
        )
        .next("pass the path of ait.exe, for example --ait E:\\tools\\ait\\ait.exe"));
    }
    Ok(p)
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
            // The ait each project uses, and from where; a project whose
            // repository or config cannot be read says why instead.
            let ait = Repo::discover(&p.path)
                .and_then(|r| Config::load(&r, None).map(|c| (r, c)))
                .and_then(|(r, c)| crate::ait::resolve(&r, &c));
            let (ait, from) = match ait {
                Ok((w, from)) => (json!(w.join(" ")), json!(from)),
                Err(e) => (serde_json::Value::Null, json!(e.message)),
            };
            t.push_str(&format!(
                "  ait: {} ({})\n",
                ait.as_str().unwrap_or("?"),
                from.as_str().unwrap_or("")
            ));
            let held = db::open()
                .and_then(|c| db::kv_get(&c, &p.name, "project_paused"))
                .ok()
                .flatten()
                .filter(|r| !r.is_empty());
            json!({"name": p.name, "path": p.path, "weight": p.weight,
                   "ait": ait, "ait_from": from, "paused": held})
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

/// Lets task/<ID>'s protected-path changes through, as they are now: a
/// rerun or a rebase with the same protected diff needs no new allow.
pub fn cmd_allow(repo: &Repo, cfg: &Config, id: &str) -> Result<Output> {
    let v = crate::protected::allow(repo, cfg, id)?;
    let tip = v["tip"].as_str().unwrap_or("").to_string();
    crate::events::append(
        repo,
        Some(id),
        "allow",
        "allowed",
        json!({"tip": tip, "paths": v["paths"]}),
    )?;
    Ok(Output::new(
        v,
        format!(
            "{id} may change its protected paths as they are at {}; it lands on the next tick \
             (a different protected change asks again)",
            tip.get(..10).unwrap_or(&tip)
        ),
    ))
}

/// kv project for machine-wide settings (no project is named `*`).
const MACHINE: &str = "*";

/// `aiq workers [<n>|off]`: the machine-wide cap on worker processes, over
/// every project (design §12). Each project's own `workers` still applies.
pub fn cmd_workers(to: Option<&str>) -> Result<Output> {
    if let Some(v) = to {
        set_machine_cap(v, None)?;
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

/// Sets the machine-wide cap (`<n>` or `off`), with a `setting` event in
/// every registered project and in `from` (the one whose dashboard set it),
/// so a cap shows on each one's charts and log.
pub fn set_machine_cap(v: &str, from: Option<&Repo>) -> Result<()> {
    let v = match v.trim() {
        "off" | "" => String::new(),
        n => n
            .parse::<u64>()
            .map_err(|_| AiqError::usage("workers takes a whole number or off"))?
            .to_string(),
    };
    let shown = if v.is_empty() { "off" } else { v.as_str() };
    let mut names: Vec<String> = home::projects()?.into_iter().map(|p| p.name).collect();
    if let Some(r) = from.filter(|r| !names.contains(&r.project)) {
        names.push(r.project.clone());
    }
    let c = db::open()?;
    // The cap and its events land together, or neither does.
    db::write(&c, |tx| {
        db::kv_set(tx, MACHINE, "workers", &v)?;
        for name in &names {
            tx.execute(
                "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
                 VALUES (?1, ?2, NULL, 'setting', 'machine_workers', ?3)",
                rusqlite::params![
                    crate::events::now_i64(),
                    name,
                    json!({"setting": format!("machine workers = {shown}"), "until_ms": null})
                        .to_string()
                ],
            )
            .db()?;
        }
        Ok(())
    })
}

pub fn machine_cap() -> Result<Option<usize>> {
    let c = db::open()?;
    Ok(db::kv_get(&c, MACHINE, "workers")?.and_then(|v| v.parse::<usize>().ok()))
}

/// The worker slots this project may use ([`crate::capacity`]), and the
/// reason when a machine-wide limit binds and no agent adds slots.
pub fn worker_slots(repo: &Repo, own: usize) -> Result<(usize, Option<String>)> {
    let c = crate::project::capacity::of(repo, own)?;
    Ok((c.slots, c.busy_reason().filter(|_| c.remote == 0)))
}
