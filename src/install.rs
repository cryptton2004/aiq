//! `aiq install`: checks the config and adds the gate worktree,
//! `<worktrees>/gate`, detached at main. The owner's checkout stays on main
//! and is not touched. Running it again changes nothing.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::git;
use crate::output::Output;
use crate::publish;
use serde_json::json;

pub fn cmd_install(repo: &Repo, cfg: &Config) -> Result<Output> {
    let main = publish::main_sha(repo, cfg)?;
    let gate = repo.gate_worktree(cfg);
    let known = git::worktrees(&repo.root)?
        .into_iter()
        .any(|w| same_dir(&w.path, &gate));
    let created = if known {
        false
    } else {
        if gate.exists() {
            return Err(AiqError::new(
                "REFUSED",
                format!(
                    "{} exists but is not a worktree of this repository",
                    gate.display()
                ),
            )
            .next("move that folder away, or set `worktrees` in the config to another place"));
        }
        if let Some(parent) = gate.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let g = gate.to_string_lossy().to_string();
        git::ok(
            &repo.root,
            &["worktree", "add", "--detach", "--quiet", &g, &main],
        )?;
        true
    };
    repo.state_dir()?;
    let config = cfg.file.as_ref().map(|p| p.to_string_lossy().to_string());
    let registered = crate::home::find(&repo.root)?.map(|p| p.name);
    let task = scheduled_task()?;
    let text = format!(
        "gate worktree: {} ({})\nconfig: {}\nproject: {}\n\nTo start `aiq run` at log on (once per PC, in PowerShell):\n{task}",
        gate.display(),
        if created { "created" } else { "already there" },
        config.as_deref().unwrap_or("none (defaults)"),
        match &registered {
            Some(n) => format!("registered as {n}"),
            None => format!("not registered: aiq project add {}", repo.root.display()),
        }
    );
    Ok(Output::new(
        json!({
            "gate_worktree": gate.to_string_lossy(),
            "created": created,
            "config": config,
            "config_keys": cfg.values.keys().collect::<Vec<_>>(),
            "main": main,
            "project": registered,
            "scheduled_task": task,
        }),
        text,
    ))
}

/// Compares two folder paths after resolving them (git and the config may
/// spell the same folder differently).
fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// The one Task Scheduler registration for `aiq run` (design §5): at log on,
/// as the owner, never a second instance, restarted on failure, no time
/// limit.
fn scheduled_task() -> Result<String> {
    let exe = std::env::current_exe()?;
    let exe = exe.to_string_lossy().replace('\'', "''");
    Ok(format!(
        "Register-ScheduledTask -TaskName 'aiq run' -Trigger (New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME) \
-Action (New-ScheduledTaskAction -Execute '{exe}' -Argument 'run') \
-Settings (New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -RestartCount 999 \
-RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero) -Priority 5)"
    ))
}
