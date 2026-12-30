//! Protected paths (design §14.4): a change to the referee (aiq's config,
//! the gate's scripts, `protected_paths`) waits for the owner.
//!
//! - **An allow sticks to the content.** `aiq allow <ID>` approves the
//!   protected paths' diff as it is now: a fingerprint of the lines
//!   landing it would change in those paths (line numbers left out). A rerun, a
//!   rebase or a rework that leaves that diff as it was needs no new allow;
//!   a different protected diff asks again (the 2026-12-03 DOC-9-10 case:
//!   one line of a protected script, allowed, then held again after an
//!   unrelated red moved its tip).
//! - **An honest recommendation.** The Waits view recommends from the
//!   change itself: a small change that leaves the referee alone (aiq's
//!   config, the gate and holdout scripts) is recommended to land; a change
//!   to the referee, or a large one, recommends nothing and says to read the
//!   diff. Never a fixed "Send it back".

use crate::config::{Config, Repo};
use crate::db;
use crate::error::{AiqError, Result};
use crate::{git, glob, own};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// The protected globs: `protected_paths` if set, else aiq's config. In
/// both cases aiq's config and the files in the repository that the
/// referee's commands name ([`named`]) are always added (§16, item 17). Prompts and packs are
/// not protected.
pub fn protected_globs(cfg: &Config, root: &Path) -> Vec<String> {
    let mut out: Vec<String> = cfg
        .values
        .get("protected_paths")
        .map(|g| {
            g.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    // aiq's own config stays protected whatever the list says.
    if !out
        .iter()
        .any(|g| crate::glob::matches(g, "tools/aiq/default.cfg"))
    {
        out.push("tools/aiq/*.cfg".to_string());
    }
    let mut add = |p: String| {
        if !out.iter().any(|g| crate::glob::matches(g, &p)) {
            out.push(p);
        }
    };
    for key in referee_keys(cfg) {
        named(cfg, &key, root).inside.into_iter().for_each(&mut add);
    }
    out
}

/// The commands whose files decide whether other work may land.
pub fn referee_keys(cfg: &Config) -> Vec<String> {
    [
        "gate",
        "holdout",
        "recheck",
        "pregate",
        "evidence_check",
        "gate_fingerprint",
    ]
    .into_iter()
    .map(str::to_string)
    .chain(
        cfg.values
            .keys()
            .filter(|k| k.starts_with(crate::checks::PREFIX))
            .cloned(),
    )
    .collect()
}

/// The files a command names.
#[derive(Debug, Default, PartialEq)]
pub struct Named {
    /// In the repository, as its own paths (`/`).
    pub inside: Vec<String>,
    /// Outside it, as written; aiq cannot protect them.
    pub outside: Vec<String>,
}

/// The files the command `key` names, by a relative or an absolute path:
/// every word with a slash (an option's value after `=` too), and a word
/// without one that is a file in the repository's root. Folders are left
/// out; links are not followed. Of a `check.<name>` command only its own
/// files are named ([`own_files`]), not the ones it is given to look at.
pub fn named(cfg: &Config, key: &str, root: &Path) -> Named {
    let mut n = Named::default();
    let words = cfg
        .values
        .get(key)
        .and_then(|l| crate::proc::split(l).ok())
        .unwrap_or_default();
    for w in &words {
        let w = match w.strip_prefix('-') {
            Some(o) => o.split_once('=').map_or("", |(_, v)| v),
            None => w.as_str(),
        };
        let slash = w.contains('/') || w.contains('\\');
        if w.is_empty() || w.contains("://") || (!slash && !root.join(w).is_file()) {
            continue;
        }
        let (list, p) = match within(w, root) {
            Some(p) if p.is_empty() || root.join(&p).is_dir() => continue,
            Some(p) => (&mut n.inside, p),
            None if Path::new(w).is_dir() => continue,
            None => (&mut n.outside, w.to_string()),
        };
        if !list.contains(&p) {
            list.push(p);
        }
    }
    if key.starts_with(crate::checks::PREFIX) {
        own_files(&mut n.inside);
    }
    n
}

/// Keeps the first file (the check's script) and those in its folder or
/// below it. The others are the project's work the check reads: protecting
/// them would hold every change to them for the owner.
fn own_files(files: &mut Vec<String>) {
    let folder = |f: &String| f.rsplit_once('/').map(|(d, _)| format!("{d}/"));
    let Some(first) = files.first().map(folder) else {
        return;
    };
    let mut at = 0;
    files.retain(|f| {
        at += 1;
        at == 1
            || match &first {
                Some(d) => f.starts_with(d.as_str()),
                None => !f.contains('/'),
            }
    });
}

/// `w` as a path from `root`, or `None` when it leads outside.
fn within(w: &str, root: &Path) -> Option<String> {
    let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_string();
    let p = norm(w);
    let r = norm(&root.to_string_lossy());
    let rel = if Path::new(w).is_absolute() || p.starts_with('/') {
        let head = p.get(..r.len())?;
        let same = if cfg!(windows) {
            head.eq_ignore_ascii_case(&r)
        } else {
            head == r
        };
        p[r.len()..].strip_prefix('/').filter(|_| same)?
    } else if p.as_bytes().get(1) == Some(&b':') {
        // `C:x`: from that drive's current folder, wherever that is.
        return None;
    } else {
        p.as_str()
    };
    let mut parts: Vec<&str> = Vec::new();
    for s in rel.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

/// The protected paths landing `tip` on main would change.
pub fn hits(repo: &Repo, cfg: &Config, id: &str, tip: &str) -> Result<Vec<String>> {
    hits_in(repo, cfg, &sides(repo, cfg, id, tip)?)
}

/// What landing `tip`, the work of `id`, changes on main as it is now.
pub fn sides(repo: &Repo, cfg: &Config, id: &str, tip: &str) -> Result<[String; 2]> {
    let main = repo.main_ref(cfg);
    let below = crate::stack::shas(&crate::stack::below(repo, id, &main, tip)?);
    own::landing(&repo.root, &main, &below, tip)
}

fn hits_in(repo: &Repo, cfg: &Config, [from, to]: &[String; 2]) -> Result<Vec<String>> {
    let globs = protected_globs(cfg, &repo.root);
    let r = git::run(
        &repo.root,
        &["diff", "--name-only", "-z", "--no-renames", from, to, "--"],
    )?;
    if !r.ok {
        return Err(AiqError::git(format!("git diff failed: {}", r.stderr)));
    }
    Ok(git::split_z(&r.stdout)
        .into_iter()
        .filter(|p| globs.iter().any(|g| glob::matches(g, p)))
        .collect())
}

/// The changed lines of `paths` between two commits or trees, without hunk
/// positions or blob ids, so a rebase that moves them keeps them.
fn changed(repo: &Repo, [from, to]: &[String; 2], paths: &[String]) -> Result<String> {
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-renames",
        "--no-ext-diff",
        "-U0",
        from,
        to,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    let r = git::run(&repo.root, &args)?;
    if !r.ok {
        return Err(AiqError::git(format!("git diff failed: {}", r.stderr)));
    }
    Ok(String::from_utf8_lossy(&r.stdout)
        .lines()
        .filter(|l| !l.starts_with("@@") && !l.starts_with("index "))
        .map(|l| format!("{}\n", l.trim_end_matches('\r')))
        .collect())
}

/// Whether the allow `was` covers what landing `tip` would change (`now`):
/// the same changed lines, or, where main has got some of them since, only
/// lines the allow was given for. For that the branch must still make the
/// change that was allowed, against main as it was then (or since a common
/// ancestor, as aiq compared before allows kept `main`).
fn covers(repo: &Repo, cfg: &Config, tip: &str, was: &Value, now: &str) -> Result<bool> {
    let Some(print) = was["print"].as_str() else {
        return Ok(false);
    };
    if print == crate::sha256::hex(now.as_bytes()) {
        return Ok(true);
    }
    let then = match was["main"].as_str() {
        Some(m) if git::commit(&repo.root, m)?.is_some() => {
            let below: Vec<String> =
                serde_json::from_value(was["below"].clone()).unwrap_or_default();
            own::landing(&repo.root, m, &below, tip)?
        }
        Some(_) => return Ok(false),
        None => own::since(&repo.root, &repo.main_ref(cfg), tip)?,
    };
    let allowed = changed(repo, &then, &hits_in(repo, cfg, &then)?)?;
    if print != crate::sha256::hex(allowed.as_bytes()) {
        return Ok(false);
    }
    let (now, allowed) = (by_file(now), by_file(&allowed));
    Ok(now
        .iter()
        .all(|(l, n)| allowed.get(l).is_some_and(|a| n <= a)))
}

/// How often each line of a diff is in it, by the file it is of.
fn by_file(diff: &str) -> BTreeMap<(&str, &str), usize> {
    let mut out = BTreeMap::new();
    let mut file = "";
    for l in diff.lines() {
        if l.starts_with("diff --git ") {
            file = l;
        }
        *out.entry((file, l)).or_insert(0) += 1;
    }
    out
}

fn key(id: &str) -> String {
    format!("allow:{id}")
}

/// Why the change may not ship without the owner: a path it changes matches
/// the protected globs, unless the owner allowed this protected diff.
pub fn check(repo: &Repo, cfg: &Config, id: &str, tip: &str) -> Result<Option<String>> {
    let sides = sides(repo, cfg, id, tip)?;
    let hit = hits_in(repo, cfg, &sides)?;
    if hit.is_empty() {
        return Ok(None);
    }
    let c = db::open()?;
    let allowed = db::kv_get(&c, &repo.project, &key(id))?.unwrap_or_default();
    // An older aiq's allow held the tip itself.
    if allowed == tip {
        return Ok(None);
    }
    let was: Value = serde_json::from_str(&allowed).unwrap_or(Value::Null);
    if covers(repo, cfg, tip, &was, &changed(repo, &sides, &hit)?)? {
        return Ok(None);
    }
    let again = if was.is_null() {
        ""
    } else {
        "; it changed since you allowed it"
    };
    Ok(Some(format!(
        "protected path {}{again} (the owner ships it with: aiq allow {id})",
        hit.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
    )))
}

/// Where an issue held at a protected path stands now, as integration
/// would see it.
#[derive(Debug, PartialEq)]
pub enum Standing {
    /// Integration would still hold it (the reason).
    Held(String),
    /// Allowed, and nothing else stops it: the next gate takes it.
    Allowed,
    /// aiq cannot tell (no branch, the branch moved, a git or tracker
    /// error): shown, with the reason, never hidden.
    Unknown(String),
}

/// Checks a protected hold again against the current authorized tip, with
/// integration's own check (legacy allows included). An allowed change
/// leaves Waits on me at once instead of waiting for integration to write
/// a newer note (one change was allowed twice, seven minutes apart,
/// 2026-12-04).
pub fn standing(ait: &crate::ait::Ait, repo: &Repo, cfg: &Config, id: &str) -> Standing {
    let auth = match crate::integrate::authority(ait, repo, cfg, id) {
        Ok(Ok(a)) => a,
        Ok(Err(why)) => return Standing::Unknown(why),
        Err(e) => return Standing::Unknown(e.message),
    };
    match check(repo, cfg, id, &auth.tip) {
        Ok(Some(why)) => Standing::Held(why),
        Ok(None) => Standing::Allowed,
        Err(e) => Standing::Unknown(e.message),
    }
}

/// Whether the owner has allowed `id` at all (any allow on record).
pub fn has_allow(repo: &Repo, id: &str) -> Result<bool> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, &key(id))?.is_some())
}

/// `aiq allow <ID>`: approves task/<ID>'s protected diff as it is now.
pub fn allow(repo: &Repo, cfg: &Config, id: &str) -> Result<Value> {
    let branch = crate::reconcile::task_branch(cfg, id);
    let tip = git::commit(&repo.root, &format!("refs/heads/{branch}"))?
        .ok_or_else(|| AiqError::new("NOT_FOUND", format!("no branch {branch}")))?;
    let main = crate::publish::main_sha(repo, cfg)?;
    let below = crate::stack::shas(&crate::stack::below(repo, id, &main, &tip)?);
    let sides = own::landing(&repo.root, &main, &below, &tip)?;
    let hit = hits_in(repo, cfg, &sides)?;
    let p = crate::sha256::hex(changed(repo, &sides, &hit)?.as_bytes());
    let c = db::open()?;
    db::kv_set(
        &c,
        &repo.project,
        &key(id),
        &json!({"tip": tip, "main": main, "below": below, "print": p, "paths": hit}).to_string(),
    )?;
    Ok(json!({"issue": id, "tip": tip, "paths": hit, "print": p}))
}

/// The protected paths `id`'s branch changes, with lines added and removed.
fn numstat(repo: &Repo, cfg: &Config, id: &str, big: u64) -> Result<Vec<(String, u64)>> {
    let branch = crate::reconcile::task_branch(cfg, id);
    let Some(tip) = git::commit(&repo.root, &format!("refs/heads/{branch}"))? else {
        return Ok(Vec::new());
    };
    let sides = sides(repo, cfg, id, &tip)?;
    let hit = hits_in(repo, cfg, &sides)?;
    if hit.is_empty() {
        return Ok(Vec::new());
    }
    let [from, to] = &sides;
    let mut args = vec!["diff", "--numstat", "--no-renames", from, to, "--"];
    args.extend(hit.iter().map(String::as_str));
    let r = git::run(&repo.root, &args)?;
    Ok(String::from_utf8_lossy(&r.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let add = f.next()?.parse::<u64>().unwrap_or(big);
            let del = f.next()?.parse::<u64>().unwrap_or(big);
            Some((f.next()?.to_string(), add + del))
        })
        .collect())
}

/// What aiq recommends for a protected-path hold: `Some(true)` land it,
/// `None` no recommendation; and why, in one line.
pub fn advice(repo: &Repo, cfg: &Config, id: &str) -> Result<(Option<bool>, String)> {
    let small = cfg.num("protected_land_lines")?;
    // A binary file's change has no line count: never small.
    let files = numstat(repo, cfg, id, small + 1)?;
    let lines: u64 = files.iter().map(|(_, n)| n).sum();
    let mut referee: Vec<String> = Vec::new();
    let scripts: Vec<String> = referee_keys(cfg)
        .iter()
        .flat_map(|k| named(cfg, k, &repo.root).inside)
        .collect();
    for (p, _) in &files {
        let own = glob::matches("tools/aiq/*.cfg", p);
        let script = scripts.iter().any(|s| glob::matches(s, p));
        if own || script {
            referee.push(p.clone());
        }
    }
    let n = files.len();
    let s = if lines == 1 { "" } else { "s" };
    Ok(if !referee.is_empty() {
        (
            None,
            format!(
                "It changes the referee itself ({}): read the diff before you decide.",
                referee.join(", ")
            ),
        )
    } else if n > 0 && lines <= small {
        (
            Some(true),
            format!(
                "Recommended: {lines} changed line{s} in {n} protected file(s), none of them the gate or aiq's config."
            ),
        )
    } else {
        (
            None,
            format!(
                "{lines} changed line{s} in {n} protected file(s): read the diff before you decide."
            ),
        )
    })
}
