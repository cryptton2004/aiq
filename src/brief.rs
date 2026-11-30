//! The brief a build worker reads on its standard input (design §6, §14.7).
//!
//! It carries the intent chain (the project's goal line, the parent's
//! outcome), the issue's outcome and criteria, and how to finish. Scope is
//! stated positively; the referee's rules are enforced in code, so the
//! brief does not list prohibitions (§16, item 23). A project may append
//! its own text with `prompt.build = <file>` (relative to the repository).

use crate::config::{Config, Repo};
use crate::error::Result;
use serde_json::Value;

pub struct Brief<'a> {
    pub id: &'a str,
    pub show: &'a Value,
    pub parent: Option<&'a Value>,
    pub generation: &'a str,
    pub branch: &'a str,
    /// Why this run resumes an earlier one, if it does.
    pub resumed: Option<&'a str>,
}

pub fn build(repo: &Repo, cfg: &Config, b: &Brief) -> Result<String> {
    let issue = &b.show["issue"];
    let title = issue["title"].as_str().unwrap_or("");
    let mut t = format!("# Build {}: {title}\n\n", b.id);
    if let Some(goal) = cfg.values.get("goal") {
        t.push_str(&format!("Project goal: {goal}\n"));
    }
    if let Some(p) = b.parent {
        let pt = p["issue"]["title"].as_str().unwrap_or("");
        let pid = p["issue"]["id"].as_str().unwrap_or("");
        let first = first_line(p["issue"]["body"].as_str().unwrap_or(""));
        t.push_str(&format!("Parent {pid} ({pt}): {first}\n"));
    }
    t.push_str("\n## Outcome\n\n");
    let body = issue["body"].as_str().unwrap_or("").trim();
    t.push_str(if body.is_empty() { title } else { body });
    t.push_str("\n\n## Criteria\n\n");
    for c in b.show["criteria"].as_array().into_iter().flatten() {
        t.push_str(&format!(
            "{}. {}\n",
            c["n"],
            c["text"].as_str().unwrap_or("")
        ));
    }
    let id = b.id;
    let g = b.generation;
    t.push_str(&format!(
        "\n## How to finish\n\n\
         - Work in this folder, on branch `{branch}`, and commit your work there.\n\
         - When a criterion holds, check it with its proof: \
         `ait criteria {id} --check <n> --evidence \"test:<TestName>\" --gen {g}` \
         (a test that proves it; `commit:<sha>` names a commit).\n\
         - Your ait session is already set, so every ait call is recorded as yours.\n\
         - If you need an answer to go on, record it with `ait note {id} \"question: ...\"`, \
         give the issue back with `ait release {id} --gen {g}`, and stop.\n\
         - When you stop with commits and every criterion checked, aiq submits the work for review.\n",
        branch = b.branch
    ));
    if let Some(why) = b.resumed {
        t.push_str(&format!(
            "\n## You are resuming\n\nYour previous run stopped: {why}\nContinue from where the branch is.\n"
        ));
    }
    if let Some(file) = cfg.values.get("prompt.build") {
        let text = std::fs::read_to_string(repo.root.join(file))
            .map_err(|e| crate::error::AiqError::config(format!("prompt.build {file}: {e}")))?;
        t.push('\n');
        t.push_str(text.trim_end());
        t.push('\n');
    }
    Ok(t)
}

fn first_line(s: &str) -> &str {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}
