//! Confirmed flakes and the "possibly flaky" notice (issue #51): a suspect
//! red ([`crate::redgate`]) counts only once its retry on the same commit
//! passed. Two branches that each broke a test reading the whole tree fail
//! their retries too, so they never raise the notice.

use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::events::now_i64;
use crate::redgate::{FLAKY, env_key};
use serde_json::{Value, json};

/// A green gate of `members` (issue, tip): a member whose last red was a
/// suspect on this same tip failed, then passed on the same commit, so its
/// tests count as a flake ([`remember_suspects`]).
pub fn confirm(repo: &Repo, cfg: &Config, members: &[(String, String)]) -> Result<()> {
    let c = db::open()?;
    for (id, tip) in members {
        let v: Value = db::kv_get(&c, &repo.project, &env_key(id))?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or(Value::Null);
        let s = &v["suspect"];
        if s.is_null() || v["tip"] != tip.as_str() {
            continue;
        }
        let tests: Vec<String> = s["tests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str().map(str::to_string))
            .collect();
        remember_suspects(
            &c,
            cfg,
            &repo.project,
            id,
            &tests,
            s["sig"].as_str().unwrap_or(""),
        )?;
        db::kv_set(&c, &repo.project, &env_key(id), "")?;
    }
    Ok(())
}

/// Where the suspects are kept: `{test: [{issue, sig}]}` (older aiq kept
/// `suspect_tests`, by test only).
const SUSPECTS: &str = "suspect_failures";
/// Records the suspect tests of `id`'s red with its failure text (`sig`),
/// once the retry on the same commit passed; a test that is now such a
/// flake with that same text on `flaky_issues` issues (2 unless the cfg
/// says) raises the "possibly flaky" notice, shown for `flaky_notice_days`
/// (3). Different failures of one test on different branches are not one
/// flake.
fn remember_suspects(
    c: &rusqlite::Connection,
    cfg: &Config,
    project: &str,
    id: &str,
    tests: &[String],
    sig: &str,
) -> Result<()> {
    let issues = cfg.num("flaky_issues")?.max(1) as usize;
    let days = cfg.num("flaky_notice_days")? as i64;
    let mut seen: serde_json::Map<String, Value> = db::kv_get(c, project, SUSPECTS)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    let mut flagged = Vec::new();
    for t in tests {
        let list = seen.entry(t.clone()).or_insert_with(|| json!([]));
        if let Some(a) = list.as_array_mut() {
            if !a.iter().any(|x| x["issue"] == id && x["sig"] == sig) {
                a.push(json!({"issue": id, "sig": sig}));
            }
            let mut on: Vec<&str> = Vec::new();
            for x in a.iter().filter(|x| x["sig"] == sig) {
                if let Some(i) = x["issue"].as_str().filter(|i| !on.contains(i)) {
                    on.push(i);
                }
            }
            if on.len() >= issues {
                flagged.push(format!(
                    "{t} (failed, then passed on the same commit, on {})",
                    on.join(" and ")
                ));
            }
        }
    }
    db::kv_set(c, project, SUSPECTS, &Value::Object(seen).to_string())?;
    if !flagged.is_empty() {
        let text = format!(
            "possibly flaky: {}; each passes on main, failed the same way, and none of those \
             changes touched it. NEXT: look at the test (aiq gates such reds once more before \
             charging them, so they cost a gate run each)",
            flagged.join("; ")
        );
        crate::canary::raise(c, project, FLAKY, &text, &Value::Null)?;
        // A notice, not a stop: it shows for a few days.
        db::kv_set(
            c,
            project,
            &format!("{FLAKY}_until"),
            &(now_i64() + days * 24 * 3_600_000).to_string(),
        )?;
    }
    Ok(())
}
