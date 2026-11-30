//! ait through its command line with `--json` (aiq never opens its
//! database). The command is the config's `ait`, else `AIT_EXE`, else `ait`
//! on PATH; it runs in the main worktree, so ait finds the repository's
//! own tracker.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::proc;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone)]
pub struct Ait {
    words: Vec<String>,
    dir: PathBuf,
    /// The session aiq writes as (`<session_prefix>integrator`).
    pub session: String,
}

impl Ait {
    pub fn new(repo: &Repo, cfg: &Config) -> Result<Ait> {
        let line = cfg
            .values
            .get("ait")
            .cloned()
            .or_else(|| {
                std::env::var("AIT_EXE")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .map(|v| {
                if cfg.values.contains_key("ait") {
                    v
                } else {
                    // AIT_EXE names one program; quote it so spaces survive.
                    format!("\"{v}\"")
                }
            })
            .unwrap_or_else(|| "ait".to_string());
        let prefix = cfg
            .values
            .get("session_prefix")
            .cloned()
            .unwrap_or_else(|| "aiq-".to_string());
        Ok(Ait {
            words: proc::split(&line)?,
            dir: repo.root.clone(),
            session: format!("{prefix}integrator"),
        })
    }

    /// The same ait, writing as `session`.
    pub fn as_session(&self, session: &str) -> Ait {
        let mut a = self.clone();
        a.session = session.to_string();
        a
    }

    /// The ait command line, for a worker's environment.
    pub fn words(&self) -> &[String] {
        &self.words
    }

    /// Runs `ait <args> --json --as <session>` and returns its JSON.
    pub fn call(&self, args: &[&str]) -> Result<Value> {
        let mut c = proc::command(&self.words, &self.dir)?;
        c.args(args)
            .arg("--json")
            .arg("--as")
            .arg(&self.session)
            .env_remove("AIT_SESSION");
        let out = c.output().map_err(|e| {
            AiqError::config(format!("could not run ait ({}): {e}", self.words.join(" ")))
                .next("set `ait = <command>` in tools/aiq/default.cfg, or AIT_EXE")
        })?;
        let text = String::from_utf8_lossy(&out.stdout);
        let v: Value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
        if out.status.success() && !v.is_null() {
            return Ok(v);
        }
        let what = args.first().copied().unwrap_or("");
        let msg = v["error"]["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_string());
        let code = v["error"]["code"].as_str().unwrap_or("");
        let mut e = AiqError::new("AIT", format!("ait {what} failed: [{code}] {msg}"));
        if v["error"]["retryable"] == true {
            e = e.retryable();
        }
        e.details = Some(v["error"].clone());
        Err(e)
    }

    pub fn show(&self, id: &str) -> Result<Value> {
        self.call(&["show", id, "--notes", "1000"])
    }

    /// Issues in review, in ait's order.
    pub fn in_review(&self) -> Result<Vec<Value>> {
        let v = self.call(&["list", "--state", "in_review", "--limit", "1000"])?;
        Ok(v["issues"].as_array().cloned().unwrap_or_default())
    }

    /// The review children of `id`, dropped ones left out.
    pub fn reviews(&self, id: &str) -> Result<Vec<Value>> {
        let v = self.call(&["list", "--parent", id, "--type", "review", "--all"])?;
        Ok(v["issues"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|i| i["state"] != "dropped")
            .collect())
    }

    /// The session whose `done` closed `rev` last.
    pub fn closed_by(&self, rev: &str) -> Result<Option<String>> {
        let v = self.call(&["activity", "--issue", rev, "--limit", "500"])?;
        Ok(v["events"]
            .as_array()
            .into_iter()
            .flatten()
            .rfind(|e| e["action"] == "done")
            .and_then(|e| e["session"].as_str().map(str::to_string)))
    }

    pub fn note(&self, id: &str, text: &str) -> Result<()> {
        self.call(&["note", id, text]).map(|_| ())
    }

    pub fn state(&self, id: &str, state: &str, reason: &str) -> Result<()> {
        self.call(&["state", id, state, "--reason", reason])
            .map(|_| ())
    }

    pub fn done(&self, id: &str, summary: &str) -> Result<()> {
        self.call(&["done", id, "--summary", summary]).map(|_| ())
    }
}

impl Ait {
    pub fn list(&self, state: &str) -> Result<Vec<Value>> {
        let v = self.call(&["list", "--state", state, "--limit", "1000"])?;
        Ok(v["issues"].as_array().cloned().unwrap_or_default())
    }

    /// What `ait next` would offer for `prefix` (or any prefix), in order.
    pub fn next(&self, prefix: Option<&str>) -> Result<Vec<Value>> {
        let mut args = vec!["next", "--limit", "20"];
        if let Some(p) = prefix {
            args.extend(["--prefix", p]);
        }
        let v = self.call(&args)?;
        Ok(v["issues"].as_array().cloned().unwrap_or_default())
    }

    /// Claims `id` for this session (again, if it holds it already).
    pub fn claim(&self, id: &str, lease_hours: u64) -> Result<Value> {
        let lease = format!("{}h", lease_hours.max(1));
        self.call(&["claim", id, "--lease", &lease])
    }
}

pub fn finished(issue: &Value) -> bool {
    issue["state"] == "done" || issue["state"] == "released"
}
