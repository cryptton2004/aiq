//! The names a cited test is checked against when `test_keys` gives none:
//! the last ones it printed, or else what the newest green gate passed.
//! Both can be older than the change, so a name neither has is refused
//! only when the submitted tree does not write it either.

use crate::config::Repo;
use crate::error::Result;
use crate::{db, passed, submitkeys};
use rusqlite::Connection;
use serde_json::{Value, json};

const KEY: &str = "test_names";

/// Names to check against, and what to call them in a refusal.
pub struct Names {
    pub names: Vec<String>,
    pub what: &'static str,
}

/// Keeps what `line` printed.
pub fn store(c: &Connection, repo: &Repo, line: &str, names: &[String]) -> Result<()> {
    let ids: Value =
        serde_json::from_str(&passed::encode(c, &repo.project, names)?).unwrap_or(Value::Null);
    let v = json!({"command": line, "names": ids}).to_string();
    if db::kv_get(c, &repo.project, KEY)?.as_deref() == Some(v.as_str()) {
        return Ok(());
    }
    db::kv_set(c, &repo.project, KEY, &v)
}

/// The names to go by while `line` gives none, or `None`.
pub fn load(c: &Connection, repo: &Repo, line: &str) -> Result<Option<Names>> {
    let v: Value = db::kv_get(c, &repo.project, KEY)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    if v["command"] == line {
        let names = passed::decode(c, &repo.project, &v["names"].to_string())?;
        if !names.is_empty() {
            return Ok(Some(Names {
                names,
                what: "`test_keys` printed when it last worked, and this change does not add it",
            }));
        }
    }
    Ok(submitkeys::last_green(repo)?.map(|names| Names {
        names,
        what: "the last green gate passed, and this change does not add it",
    }))
}
