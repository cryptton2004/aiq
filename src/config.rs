//! The repository aiq serves and its config file.
//!
//! The config is `key = value` lines (`#` starts a comment), read from
//! `--config`, else `AIQ_CONFIG`, else `tools/aiq/default.cfg` in the main
//! worktree. A missing file means every default. Unknown keys are refused so
//! a typo never passes silently.

use crate::error::{AiqError, Result};
use crate::git;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_CONFIG: &str = "tools/aiq/default.cfg";

/// A value set on the dashboard (kv `setting:<key>`), with the time it
/// ends (kv `setting_until:<key>`, ms) when it was set for a while.
#[derive(Debug, Clone, PartialEq)]
pub struct Override {
    pub value: String,
    pub until: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Where the values came from, or `None` for all defaults.
    pub file: Option<PathBuf>,
    /// The values in force: the file's, with the dashboard's on top.
    pub values: BTreeMap<String, String>,
    /// The file's own values.
    pub file_values: BTreeMap<String, String>,
    /// The dashboard's values still in force.
    pub dashboard: BTreeMap<String, Override>,
    pub main_branch: String,
    /// The worktree folder pattern, `{repo}` replaced; relative to the root.
    pub worktrees: String,
}

/// The repository: its common git dir and the main worktree's folder (the
/// folder that holds `.git`, which is the owner's checkout).
#[derive(Debug, Clone)]
pub struct Repo {
    pub common_dir: PathBuf,
    pub root: PathBuf,
    pub name: String,
    /// Its name in the project registry, else the folder name.
    pub project: String,
    /// The ait program registered for it (`aiq project add --ait`).
    pub ait: Option<PathBuf>,
}

impl Repo {
    pub fn discover(start: &Path) -> Result<Repo> {
        let r = git::run(
            start,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        if !r.ok {
            return Err(AiqError::config(format!(
                "not inside a git repository ({}): {}",
                start.display(),
                r.stderr
            ))
            .next("run aiq from the repository, or pass --repo <path>"));
        }
        let common_dir = PathBuf::from(r.out());
        let bare = git::ok(&common_dir, &["rev-parse", "--is-bare-repository"])?;
        if bare == "true" || common_dir.file_name().is_none_or(|n| n != ".git") {
            return Err(AiqError::config(
                "aiq needs a normal repository whose main worktree holds .git (not a bare repository)",
            ));
        }
        let root = common_dir
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| AiqError::config("the repository has no main worktree folder"))?;
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "repo".to_string());
        let mut repo = Repo {
            common_dir,
            project: name.clone(),
            root,
            name,
            ait: None,
        };
        repo.register()?;
        Ok(repo)
    }

    /// Takes the project's name and ait from the registry as it is now
    /// (the folder's own name when it is not registered).
    pub fn register(&mut self) -> Result<()> {
        let registered = crate::home::find(&self.root)?;
        self.project = registered
            .as_ref()
            .map_or_else(|| self.name.clone(), |p| p.name.clone());
        self.ait = registered.and_then(|p| p.ait);
        Ok(())
    }

    /// `<git-common-dir>/aiq`, created on first use.
    pub fn state_dir(&self) -> Result<PathBuf> {
        let d = self.common_dir.join("aiq");
        std::fs::create_dir_all(&d)?;
        Ok(d)
    }

    pub fn main_ref(&self, cfg: &Config) -> String {
        format!("refs/heads/{}", cfg.main_branch)
    }

    pub fn worktrees_dir(&self, cfg: &Config) -> PathBuf {
        let p = cfg.worktrees.replace("{repo}", &self.name);
        git::abs(&self.root, &p)
    }

    pub fn gate_worktree(&self, cfg: &Config) -> PathBuf {
        self.worktrees_dir(cfg).join("gate")
    }
}

impl Config {
    pub fn load(repo: &Repo, explicit: Option<&str>) -> Result<Config> {
        let env = std::env::var("AIQ_CONFIG")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let (path, required) = match explicit.map(str::to_string).or(env) {
            Some(p) => (git::abs(&repo.root, &p), true),
            None => (repo.root.join(DEFAULT_CONFIG), false),
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => Some(t),
            // Missing from the owner's checkout but committed: main's copy
            // (`aiq status` warns that the file is missing).
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => {
                git::run(&repo.root, &["show", &format!("HEAD:{DEFAULT_CONFIG}")])
                    .ok()
                    .filter(|r| r.ok)
                    .map(|r| String::from_utf8_lossy(&r.stdout).into_owned())
            }
            Err(e) => {
                return Err(AiqError::config(format!(
                    "cannot read config {}: {e}",
                    path.display()
                )));
            }
        };
        let file_values = match &text {
            Some(t) => parse(t, &path)?,
            None => BTreeMap::new(),
        };
        // Settings the owner changes from the dashboard (aiq.db) win over
        // the file until they are reset or their time ends; every change
        // there is an event.
        let dashboard = overrides(&repo.project, crate::events::now_i64())?;
        Config::layered(file_values, dashboard, text.map(|_| path))
    }

    fn layered(
        file_values: BTreeMap<String, String>,
        dashboard: BTreeMap<String, Override>,
        file: Option<PathBuf>,
    ) -> Result<Config> {
        let mut values = file_values.clone();
        for (k, o) in &dashboard {
            values.insert(k.clone(), o.value.clone());
        }
        let mut c = Config::from_values(values, file)?;
        c.file_values = file_values;
        c.dashboard = dashboard;
        Ok(c)
    }

    /// Drops the dashboard values whose time has ended (`now` ms), back to
    /// the file's: for a run that keeps its last good config while the
    /// file does not read.
    pub fn drop_expired(&mut self, now: i64) {
        let ended: Vec<String> = self
            .dashboard
            .iter()
            .filter(|(_, o)| o.until.is_some_and(|u| now >= u))
            .map(|(k, _)| k.clone())
            .collect();
        for k in ended {
            self.dashboard.remove(&k);
            match self.file_values.get(&k) {
                Some(v) => self.values.insert(k, v.clone()),
                None => self.values.remove(&k),
            };
        }
    }

    pub fn from_values(values: BTreeMap<String, String>, file: Option<PathBuf>) -> Result<Config> {
        let main_branch = values
            .get("main_branch")
            .cloned()
            .unwrap_or_else(|| "main".to_string());
        if main_branch.is_empty()
            || main_branch.starts_with('-')
            || main_branch.contains(char::is_whitespace)
            || main_branch.contains("..")
        {
            return Err(AiqError::config(format!(
                "main_branch '{main_branch}' is not a branch name"
            )));
        }
        let worktrees = values
            .get("worktrees")
            .cloned()
            .unwrap_or_else(|| "../{repo}.worktrees".to_string());
        if worktrees.is_empty() {
            return Err(AiqError::config("worktrees must not be empty"));
        }
        for (k, v) in values.iter().filter(|(k, _)| k.starts_with("effort.")) {
            let v = v.trim().to_lowercase();
            if v != "engine" && !crate::effort::LEVELS.contains(&v.as_str()) {
                return Err(AiqError::config(format!(
                    "{k} = {v}: the effort must be one of {} or engine",
                    crate::effort::LEVELS.join(", ")
                ))
                .next(format!("set {k} = medium")));
            }
        }
        for (k, v) in values.iter().filter(|(k, _)| k.starts_with("skills.")) {
            crate::skills::check(k, v)?;
        }
        Ok(Config {
            file,
            file_values: values.clone(),
            values,
            dashboard: BTreeMap::new(),
            main_branch,
            worktrees,
        })
    }
}

impl Config {
    /// A config read from `text`, for unit tests elsewhere.
    #[cfg(test)]
    pub fn from_text(text: &str) -> Result<Config> {
        Config::from_values(parse(text, Path::new("t.cfg"))?, None)
    }

    /// The keys whose values differ between `self` and `newer` (set,
    /// changed or removed), in key order.
    pub fn changed(&self, newer: &Config) -> Vec<String> {
        let mut keys: Vec<String> = self
            .values
            .keys()
            .chain(newer.values.keys())
            .filter(|k| self.values.get(*k) != newer.values.get(*k))
            .cloned()
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// A whole-number key, or its shipped default (settings.rs) when it
    /// is not set.
    pub fn num(&self, key: &str) -> Result<u64> {
        let v = match self.values.get(key) {
            Some(v) => v.as_str(),
            None => crate::settings::default_of(key)?,
        };
        v.parse::<u64>()
            .map_err(|_| AiqError::config(format!("{key} = {v} is not a whole number")))
    }

    /// An on/off key: a key on by default is on unless it is `off`; one
    /// off by default is on only when it is `on`.
    pub fn on(&self, key: &str) -> bool {
        let default = crate::settings::default_of(key).unwrap_or("");
        match self.values.get(key) {
            None => default == "on",
            Some(v) if default == "on" => v != "off",
            Some(v) => v == "on",
        }
    }

    pub fn get(&self, key: &str, default: &str) -> String {
        self.values
            .get(key)
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }
}

/// The dashboard's values for `project` still in force at `now` (ms),
/// read with their end times in one query.
pub fn overrides(project: &str, now: i64) -> Result<BTreeMap<String, Override>> {
    use crate::db::Db;
    let c = crate::db::open()?;
    let mut st = c
        .prepare(
            "SELECT key, value FROM kv WHERE project = ?1
             AND (key LIKE 'setting:%' OR key LIKE 'setting\\_until:%' ESCAPE '\\')",
        )
        .db()?;
    let rows: Vec<(String, String)> = st
        .query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let mut until = BTreeMap::new();
    let mut out = BTreeMap::new();
    for (k, v) in &rows {
        if let Some(key) = k.strip_prefix("setting_until:") {
            until.insert(key.to_string(), v.parse::<i64>().ok());
        }
    }
    for (k, v) in rows {
        let Some(key) = k.strip_prefix("setting:") else {
            continue;
        };
        if v.is_empty() || !crate::settings::known(key) {
            continue;
        }
        let until = until.get(key).copied().flatten();
        if until.is_some_and(|u| now >= u) {
            continue;
        }
        out.insert(key.to_string(), Override { value: v, until });
    }
    Ok(out)
}

fn parse(text: &str, path: &Path) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for (i, raw) in text.lines().enumerate() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let at = || format!("{}:{}", path.display(), i + 1);
        let (k, v) = l
            .split_once('=')
            .ok_or_else(|| AiqError::config(format!("{}: expected 'key = value'", at())))?;
        let (k, v) = (k.trim(), v.trim());
        if !crate::settings::known(k) && crate::settings::retired(k).is_none() {
            return Err(AiqError::config(format!("{}: unknown key '{k}'", at())));
        }
        if values.insert(k.to_string(), v.to_string()).is_some() {
            return Err(AiqError::config(format!("{}: '{k}' is set twice", at())));
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(text: &str) -> Result<Config> {
        Config::from_values(parse(text, Path::new("t.cfg"))?, None)
    }

    #[test]
    fn defaults_when_empty() {
        let c = cfg("").unwrap();
        assert_eq!(c.main_branch, "main");
        assert_eq!(c.worktrees, "../{repo}.worktrees");
    }

    #[test]
    fn reads_values_and_comments() {
        let c = cfg("# x\nmain_branch = trunk\nengine.claude = claude -p\n").unwrap();
        assert_eq!(c.main_branch, "trunk");
        assert_eq!(c.values["engine.claude"], "claude -p");
    }

    #[test]
    fn names_the_keys_a_reload_changed() {
        let old = cfg("boot_budget = 33000\nworkers = 2\ngoal = g\n").unwrap();
        let new = cfg("boot_budget = 35000\nworkers = 2\nburst_max = 3\n").unwrap();
        assert_eq!(old.changed(&new), ["boot_budget", "burst_max", "goal"]);
        assert!(new.changed(&new.clone()).is_empty());
    }

    #[test]
    fn defaults_come_from_the_table() {
        let c = cfg("frame_when_idle = yes\n").unwrap();
        assert_eq!(c.num("review_diff_lines").unwrap(), 800);
        assert_eq!(c.num("gate_timeout_minutes").unwrap(), 45);
        assert!(c.on("frame_when_idle"));
        assert!(!c.on("auto_promote"));
        assert!(c.num("no_such_key").is_err());
    }

    #[test]
    fn an_ended_lift_goes_back_to_the_file() {
        let file = parse("review_diff_lines = 900\n", Path::new("t.cfg")).unwrap();
        let mut dash = BTreeMap::new();
        for (k, v) in [("review_diff_lines", "5000"), ("batch_max", "9")] {
            dash.insert(
                k.to_string(),
                Override {
                    value: v.to_string(),
                    until: Some(100),
                },
            );
        }
        let mut c = Config::layered(file, dash, None).unwrap();
        assert_eq!(c.num("review_diff_lines").unwrap(), 5000);
        c.drop_expired(99);
        assert_eq!(c.num("batch_max").unwrap(), 9);
        c.drop_expired(100);
        assert_eq!(c.num("review_diff_lines").unwrap(), 900);
        assert_eq!(c.num("batch_max").unwrap(), 5);
        assert!(c.dashboard.is_empty());
    }

    #[test]
    fn refuses_unknown_and_duplicate_keys() {
        assert!(
            cfg("mian_branch = x")
                .unwrap_err()
                .message
                .contains("unknown key")
        );
        assert!(
            cfg("first_build_ceiling = off").is_ok(),
            "a retired key only warns"
        );
        assert!(
            cfg("workers = 1\nworkers = 2")
                .unwrap_err()
                .message
                .contains("twice")
        );
        assert!(cfg("no equals sign").is_err());
        assert!(cfg("main_branch = -x").is_err());
    }
}
