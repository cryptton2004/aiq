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

/// Every key the design defines. S1 and S2 use some (docs/COMMANDS.md);
/// the rest are accepted now so a consuming repo can keep one config file.
const KNOWN: &[&str] = &[
    "ait",
    "main_branch",
    "task_branch",
    "worktrees",
    "gate",
    "gate_timeout_minutes",
    "gate_hang_minutes",
    "evidence_check",
    "batch_max",
    "refuse_blocked_same",
    "refuse_blocked_total",
    "workers",
    "peak_hours",
    "lanes",
    "allowed_tools",
    "denied_tools",
    "session_prefix",
    "log_days",
    "tick_seconds",
    "protected_paths",
    "stale_tick_minutes",
    "canary_commit",
    "canary_hours",
    "goal",
    "stall_minutes",
    "stall_tool_minutes",
    "aiq_error_pause_minutes",
    "review_lane_hold",
    "needs_you_max",
    "resume_hours",
    "boot_budget",
    "budget_pause_minutes",
    "prompt_prohibitions_max",
    "review_diff_lines",
    "review_skip",
    "review_rules",
    "review_rules_lines",
    "review_facts",
    "review_facts_lines",
    "review_facts_seconds",
    "bug_prefix",
    "holdout",
    "recheck",
    "pregate",
    "test_keys",
    "auto_promote",
    "ideas_per_day",
    "frame_jobs",
    "frame_when_idle",
    "retro_every",
    "protected_land_lines",
    "flaky_issues",
    "flaky_notice_days",
    "flaky_main_gates",
    "prohibition_trial",
    "impact_trial",
    // Retired (delegations use `workers`); still accepted in old files.
    "burst_max",
    "breaker_failures",
    "breaker_window",
    "ceremony_max",
    "ceremony_min_jobs",
    "gate_wait_minutes",
    "gate_resources",
    "impact",
    "decisions",
    "policy",
    "baseline",
    "lan_allow",
    "tls_cert",
    "tls_key",
    "gate_machines",
    "agent_needs",
    "subagents",
];

/// Key prefixes for families of keys (`engine.claude`, `tier.light`, ...).
const KNOWN_PREFIXES: &[&str] = &[
    "engine.",
    "resume.",
    "clean.",
    "clean-resume.",
    "verify.",
    "pack.",
    "budget.",
    "tier.",
    "prompt.",
    "timeout.",
    "tools.",
    "skills.",
];

/// Keys `aiq serve` may set for a project (kv `setting:<key>`).
pub const DASHBOARD: &[&str] = &[
    "auto_promote",
    "frame_when_idle",
    "workers",
    "peak_hours",
    "needs_you_max",
    "goal",
    "gate",
    "gate_timeout_minutes",
    "gate_hang_minutes",
    "protected_paths",
    "baseline",
    "lan_allow",
    "tls_cert",
    "tls_key",
];

pub const DEFAULT_CONFIG: &str = "tools/aiq/default.cfg";

#[derive(Debug, Clone)]
pub struct Config {
    /// Where the values came from, or `None` for all defaults.
    pub file: Option<PathBuf>,
    pub values: BTreeMap<String, String>,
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
        let registered = crate::home::find(&root)?;
        let project = registered
            .as_ref()
            .map_or_else(|| name.clone(), |p| p.name.clone());
        Ok(Repo {
            common_dir,
            root,
            name,
            project,
            ait: registered.and_then(|p| p.ait),
        })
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
        let mut values = match &text {
            Some(t) => parse(t, &path)?,
            None => BTreeMap::new(),
        };
        // Settings the owner changes from the dashboard (aiq.db) win over
        // the file; every change there is an event.
        let c = crate::db::open()?;
        for key in DASHBOARD {
            if let Some(v) = crate::db::kv_get(&c, &repo.project, &format!("setting:{key}"))?
                .filter(|v| !v.is_empty())
            {
                values.insert(key.to_string(), v);
            }
        }
        Config::from_values(values, text.map(|_| path))
    }

    fn from_values(values: BTreeMap<String, String>, file: Option<PathBuf>) -> Result<Config> {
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
        for (k, v) in values.iter().filter(|(k, _)| k.starts_with("skills.")) {
            crate::skills::check(k, v)?;
        }
        Ok(Config {
            file,
            values,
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

    /// A whole-number key, or `default` when it is not set.
    pub fn number(&self, key: &str, default: u64) -> Result<u64> {
        match self.values.get(key) {
            None => Ok(default),
            Some(v) => v
                .parse::<u64>()
                .map_err(|_| AiqError::config(format!("{key} = {v} is not a whole number"))),
        }
    }

    pub fn get(&self, key: &str, default: &str) -> String {
        self.values
            .get(key)
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }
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
        if !KNOWN.contains(&k) && !KNOWN_PREFIXES.iter().any(|p| k.starts_with(p)) {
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
    fn refuses_unknown_and_duplicate_keys() {
        assert!(
            cfg("mian_branch = x")
                .unwrap_err()
                .message
                .contains("unknown key")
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
