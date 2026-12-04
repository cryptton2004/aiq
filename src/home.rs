//! `AIQ_HOME`, shared by every project aiq serves (design §12): the project
//! registry `projects.cfg`, the database `aiq.db`, the `run.lock` of the one
//! `aiq run`, and its `heartbeat`.
//!
//! `AIQ_HOME` is the environment variable if set, else `%LOCALAPPDATA%\aiq`
//! on Windows, else `$XDG_DATA_HOME/aiq` or `~/.local/share/aiq`.

use crate::error::{AiqError, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub fn dir() -> Result<PathBuf> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let d = if let Some(h) = var("AIQ_HOME") {
        PathBuf::from(h)
    } else if cfg!(windows) {
        PathBuf::from(
            var("LOCALAPPDATA")
                .ok_or_else(|| AiqError::config("neither AIQ_HOME nor LOCALAPPDATA is set"))?,
        )
        .join("aiq")
    } else if let Some(x) = var("XDG_DATA_HOME") {
        PathBuf::from(x).join("aiq")
    } else {
        PathBuf::from(
            var("HOME").ok_or_else(|| AiqError::config("neither AIQ_HOME nor HOME is set"))?,
        )
        .join(".local/share/aiq")
    };
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// One registered project.
#[derive(Debug, Clone)]
pub struct Project {
    pub name: String,
    pub path: PathBuf,
    pub weight: u64,
    /// The ait program this project uses on this machine (`--ait`), which
    /// wins over the config's `ait`, `AIT_EXE` and PATH.
    pub ait: Option<PathBuf>,
}

fn registry_path() -> Result<PathBuf> {
    Ok(dir()?.join("projects.cfg"))
}

/// The registry: `name = <repo path>` lines, `name.weight = n` and
/// `name.ait = <ait program>`.
pub fn projects() -> Result<Vec<Project>> {
    let path = registry_path()?;
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    parse(&text, &path)
}

fn parse(text: &str, path: &Path) -> Result<Vec<Project>> {
    let mut paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut weights: BTreeMap<String, u64> = BTreeMap::new();
    let mut aits: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (i, raw) in text.lines().enumerate() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let bad = || {
            AiqError::config(format!(
                "{}:{}: expected 'name = path'",
                path.display(),
                i + 1
            ))
        };
        let (k, v) = l.split_once('=').ok_or_else(bad)?;
        let (k, v) = (k.trim(), v.trim());
        if let Some(name) = k.strip_suffix(".weight") {
            let w = v.parse::<u64>().map_err(|_| bad())?;
            weights.insert(name.to_string(), w.max(1));
        } else if let Some(name) = k.strip_suffix(".ait") {
            if v.is_empty() {
                return Err(bad());
            }
            aits.insert(name.to_string(), PathBuf::from(v));
        } else if valid_name(k) && !v.is_empty() {
            paths.insert(k.to_string(), PathBuf::from(v));
        } else {
            return Err(bad());
        }
    }
    Ok(paths
        .into_iter()
        .map(|(name, path)| Project {
            weight: weights.get(&name).copied().unwrap_or(1),
            ait: aits.remove(&name),
            name,
            path,
        })
        .collect())
}

pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 40
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What `register` changes in a project's ait: keep it, set it or clear it.
pub enum AitChange {
    Keep,
    Set(PathBuf),
    Clear,
}

/// Adds (or updates) a project in the registry.
pub fn register(name: &str, path: &Path, weight: Option<u64>, ait: AitChange) -> Result<()> {
    let mut list = projects()?;
    if let Some(other) = list
        .iter()
        .find(|p| p.name != name && same_path(&p.path, path))
    {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "{} is already registered as '{}'",
                path.display(),
                other.name
            ),
        ));
    }
    match list.iter_mut().find(|p| p.name == name) {
        Some(p) => {
            p.path = path.to_path_buf();
            if let Some(w) = weight {
                p.weight = w.max(1);
            }
            match ait {
                AitChange::Keep => {}
                AitChange::Set(a) => p.ait = Some(a),
                AitChange::Clear => p.ait = None,
            }
        }
        None => list.push(Project {
            name: name.to_string(),
            path: path.to_path_buf(),
            weight: weight.unwrap_or(1).max(1),
            ait: match ait {
                AitChange::Set(a) => Some(a),
                _ => None,
            },
        }),
    }
    write(&list)
}

/// Takes a project out of the registry; `false` when none had that name.
pub fn unregister(name: &str) -> Result<bool> {
    let mut list = projects()?;
    let before = list.len();
    list.retain(|p| p.name != name);
    if list.len() == before {
        return Ok(false);
    }
    write(&list)?;
    Ok(true)
}

fn write(list: &[Project]) -> Result<()> {
    let mut text = String::from(
        "# aiq projects: name = repository path; name.weight = n; name.ait = ait program\n",
    );
    for p in list {
        text.push_str(&format!("{} = {}\n", p.name, p.path.display()));
        if p.weight != 1 {
            text.push_str(&format!("{}.weight = {}\n", p.name, p.weight));
        }
        if let Some(a) = &p.ait {
            text.push_str(&format!("{}.ait = {}\n", p.name, a.display()));
        }
    }
    let path = registry_path()?;
    let tmp = path.with_extension("cfg.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// The registered project whose repository is at `root`, if any.
pub fn find(root: &Path) -> Result<Option<Project>> {
    Ok(projects()?.into_iter().find(|p| same_path(&p.path, root)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_paths_and_weights() {
        let p = parse(
            "# x\ndemo = E:\\a b\\demo\ndemo.weight = 3\ndemo.ait = E:\\t\\ait.exe\nweb = /w\n",
            Path::new("p"),
        )
        .unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].name, "demo");
        assert_eq!(p[0].path, PathBuf::from("E:\\a b\\demo"));
        assert_eq!(p[0].weight, 3);
        assert_eq!(p[1].weight, 1);
        assert_eq!(p[0].ait, Some(PathBuf::from("E:\\t\\ait.exe")));
        assert_eq!(p[1].ait, None);
        assert!(parse("demo.ait =", Path::new("p")).is_err());
        assert!(parse("bad name = x", Path::new("p")).is_err());
        assert!(parse("demo.weight = x", Path::new("p")).is_err());
    }
}
