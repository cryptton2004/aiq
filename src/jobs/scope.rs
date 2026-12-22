//! Which scope a gate before merging gets: affected tests only, when the
//! project asked for it (`gate_scope`), main has a full green run to build
//! on, and the change edits nothing that can reach every test.

use super::Scope;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::{git, glob};

/// The scope of the gate of `merge` onto `main`.
pub fn wanted(repo: &Repo, cfg: &Config, ids: &[String], main: &str, merge: &str) -> Result<Scope> {
    if cfg.get("gate_scope", "full") != "affected"
        || crate::fullrun::verified(repo, main)?.is_none()
    {
        return Ok(Scope::Full);
    }
    // Affected tests missed what it broke once.
    for id in ids {
        if crate::revert::was(repo, id)? {
            return Ok(Scope::Full);
        }
    }
    let r = git::run(
        &repo.root,
        &["diff", "--name-only", "-z", "--no-renames", main, merge],
    )?;
    // A change that cannot be read gets the whole gate.
    if !r.ok {
        return Ok(Scope::Full);
    }
    let globs = wide(repo, cfg);
    let hit = git::split_z(&r.stdout)
        .iter()
        .any(|p| globs.iter().any(|g| glob::matches(g, p)));
    Ok(if hit { Scope::Full } else { Scope::Affected })
}

/// Paths whose change needs every test: `gate_full_paths`, and the
/// protected paths (aiq's config, the gate's own scripts).
fn wide(repo: &Repo, cfg: &Config) -> Vec<String> {
    let mut globs = crate::protected::protected_globs(cfg, &repo.root);
    globs.extend(
        cfg.get("gate_full_paths", "")
            .split(',')
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(str::to_string),
    );
    globs
}
