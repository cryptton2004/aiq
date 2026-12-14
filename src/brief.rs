//! The brief a build worker reads on its standard input (design §6, §14.7).
//!
//! It carries the intent chain (the project's goal line, the parent's
//! outcome), the issue's outcome and criteria, and how to finish. Scope is
//! stated positively; the referee's rules are enforced in code, so the
//! brief does not list prohibitions (§16, item 23). A project may append
//! its own text with `prompt.build = <file>` (relative to the repository).
//! The blind review brief (S6) is here too.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::{git, integrate, proof};
use serde_json::Value;
use std::path::Path;

pub struct Brief<'a> {
    pub id: &'a str,
    pub show: &'a Value,
    pub parent: Option<&'a Value>,
    pub generation: &'a str,
    pub branch: &'a str,
    /// Why this run resumes an earlier one, if it does.
    pub resumed: Option<&'a str>,
    /// What the work was sent back for, when the run before was stopped
    /// (its ceiling, a stall, its time limit) while doing it: kept through
    /// every stop until a newer refusal replaces it.
    pub work: Option<&'a str>,
    /// It carries on earlier work in a new session (the old one's context
    /// was too large to replay).
    pub fresh: bool,
}

pub fn build<'a>(repo: &Repo, cfg: &Config, b: &Brief<'a>) -> Result<String> {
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
    let main = git::ok(&repo.root, &["rev-parse", &repo.main_ref(cfg)])?
        .trim()
        .to_string();
    t.push_str(&format!("Main is at `{main}` as this brief is written.\n"));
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
         `ait criteria {id} --check <n> --evidence \"test:<key>\" --gen {g}` \
         (a test that proves it; `commit:<sha>` names a commit).\n\
         - When no test can prove a criterion (a document, a setting, something that already \
         holds), use `file:<path>` for a file your change adds or edits, or `review:` for what only \
         reading the change can show; the reviewer checks those. Prefer a test whenever one can \
         prove it. If nothing needs to change, an empty commit is fine.\n\
         {keys}\
         - Your ait session is already set, so every ait call is recorded as yours.\n\
         - If you need an answer to go on, record it with `ait note {id} \"question: ...\"`, \
         give the issue back with `ait release {id} --gen {g}`, and stop.\n\
         - If what is left can only be done once another issue is merged or done (a check that \
         needs it on main), do not ask the owner and do not watch for it: commit what you have, \
         record `ait note {id} \"wait: <OTHER-ID> <why>\"` and stop. aiq resumes you in this \
         session once <OTHER-ID> is done.\n\
         - When you stop with commits and every criterion checked, aiq submits the work for review.\n",
        branch = b.branch,
        keys = key_line(repo, cfg)?
    ));
    if let Some(check) = cfg.values.get("pregate").filter(|c| !c.trim().is_empty()) {
        t.push_str(&format!(
            "- Before you stop, merge main into your branch and run the quick pre-gate check \
             `{check}` in this folder; fix what it reports. The gate runs the same checks after \
             review, and a red there sends the work back.\n"
        ));
    }
    t.push_str(&handoff(repo, &main, &b.show["latest_handoff"])?);
    if let Some(why) = b.resumed {
        // After a stop, the work is still what it was sent back for
        // (2026-12-14: a fresh session told only "the token ceiling" lost
        // the review's findings, and was stopped three more times).
        let work = b.work.filter(|w| *w != why);
        let sent = work.unwrap_or(why);
        let findings = if sent.contains("finish refused [review]") {
            review_findings(repo, b.id)?
        } else {
            Vec::new()
        };
        // The findings are listed in full below: say them once.
        let said = |w: &'a str| match w.split_once("; findings:") {
            Some((head, _)) if !findings.is_empty() => head,
            _ => w,
        };
        t.push_str("\n## You are resuming\n\n");
        if let Some(w) = work {
            t.push_str(&format!("Why this work came back: {}\n", said(w)));
        }
        t.push_str(&format!(
            "Your previous run stopped: {}\nContinue from where the branch is.\n",
            said(why)
        ));
        if b.fresh {
            let what = if work.is_some() || crate::rework::is_work(why) {
                "finish exactly what it was sent back for"
            } else {
                "carry on with the issue's criteria"
            };
            t.push_str(&format!(
                "This is a new session: the earlier conversation is not here. Read the handoff \
                 above and `git log` on the branch instead of exploring again, and {what}; \
                 leave the rest of the branch as it is.\n"
            ));
            let stat = git::ok(
                &repo.root,
                &[
                    "diff",
                    "--stat",
                    &format!("{}...refs/heads/{}", repo.main_ref(cfg), b.branch),
                ],
            )
            .unwrap_or_default();
            if !stat.trim().is_empty() {
                t.push_str(&format!(
                    "\nThe branch so far, against main:\n\n```\n{}\n```\n",
                    stat.trim_end()
                ));
            }
            t.push_str(&notes(b.show));
        }
        if !findings.is_empty() {
            t.push_str(&format!(
                "\n## What the review found\n\nEach blocking finding (lens | file:line | what):\n{}\n",
                findings
                    .iter()
                    .map(|f| format!("- {f}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        let refusal = why
            .split_once("finish refused")
            .map(|(_, r)| format!("finish refused{r}"));
        if let Some(cause) = refusal.as_deref().and_then(proof::refusal_cause) {
            let files: Vec<String> = git::ok(
                &repo.root,
                &[
                    "diff",
                    "--name-only",
                    &format!("{}...refs/heads/{}", repo.main_ref(cfg), b.branch),
                ],
            )
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect();
            let past = crate::repairs::relevant(repo, &cause, b.id, &files)?;
            if !past.is_empty() {
                t.push_str(&format!(
                    "\nIssues refused for the same cause that later landed:\n{}\n",
                    past.join("\n")
                ));
            }
        }
    }
    let answers: Vec<&str> = b.show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
        .filter(|n| n.starts_with("question:") || n.starts_with("answer:"))
        .collect();
    if !answers.is_empty() {
        t.push_str(&format!(
            "\n## Questions and answers\n\n{}\n",
            answers.join("\n")
        ));
    }
    if let Some(file) = cfg.values.get("prompt.build") {
        let text = std::fs::read_to_string(repo.root.join(file))
            .map_err(|e| AiqError::config(format!("prompt.build {file}: {e}")))?;
        let text = crate::prompts::apply_arm(&text, crate::prompts::arm(cfg, b.id));
        t.push('\n');
        t.push_str(text.trim_end());
        t.push('\n');
    }
    Ok(t)
}

/// How a builder names a test in its evidence (the key format is the
/// project gate's): as the `test_keys` command prints it, else as the
/// gate's passed list names it, with a line of the project's last green
/// gate as an example.
pub fn key_line(repo: &Repo, cfg: &Config) -> Result<String> {
    let rule = "A test key is one name with no spaces; copy it, do not retype it. A class name \
                (the part before the test's last `.`) stands for every test in that class.";
    if let Some(cmd) = cfg.values.get("test_keys").filter(|c| !c.trim().is_empty()) {
        return Ok(format!(
            "- Cite `test:` keys exactly as `{cmd}` prints them for the tests you ran. {rule}\n"
        ));
    }
    Ok(match last_green_key(repo)? {
        Some(k) => format!(
            "- Cite `test:` keys exactly as the gate's passed list names them (one from its \
             last green gate: `{k}`). {rule}\n"
        ),
        None => {
            format!("- Cite `test:` keys exactly as the gate's passed list names them. {rule}\n")
        }
    })
}

/// A test the project's last green gate passed.
fn last_green_key(repo: &Repo) -> Result<Option<String>> {
    use crate::db::{self, Db};
    let c = db::open()?;
    let keys: Option<String> = rusqlite::OptionalExtension::optional(c.query_row(
        "SELECT passed_keys FROM gates WHERE project = ?1 AND result = 'green'
         AND passed_keys NOT IN ('', '[]') ORDER BY finished DESC LIMIT 1",
        rusqlite::params![repo.project],
        |r| r.get(0),
    ))
    .db()?;
    Ok(keys
        .and_then(|k| serde_json::from_str::<Vec<String>>(&k).ok())
        .and_then(|v| v.into_iter().find(|k| !k.trim().is_empty())))
}

/// The findings of the last failed review of `id`, in full (the refusal
/// note keeps only its first 1500 characters).
fn review_findings(repo: &Repo, id: &str) -> Result<Vec<String>> {
    use crate::db::{self, Db};
    let c = db::open()?;
    let d: Option<String> = rusqlite::OptionalExtension::optional(c.query_row(
        "SELECT data FROM events WHERE project = ?1 AND kind = 'verify' AND to_state = 'failed'
         AND json_extract(data, '$.parent') = ?2 ORDER BY seq DESC LIMIT 1",
        rusqlite::params![repo.project, id],
        |r| r.get(0),
    ))
    .db()?;
    Ok(d.and_then(|d| serde_json::from_str::<Value>(&d).ok())
        .map(|v| {
            v["findings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

fn first_line(s: &str) -> &str {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

/// The blind review brief (S6): built from the outcome, the criteria and
/// their evidence keys, the intent chain and the diff; no note, handoff or
/// summary of the builder's. Also returns the changed files the brief
/// could not show: the reviewer must read each before its verdict counts.
#[allow(clippy::too_many_arguments)]
pub fn review(
    repo: &Repo,
    cfg: &Config,
    ait: &Ait,
    show: &Value,
    (base, tip): (&str, &str),
    verdict: &Path,
    dir: &Path,
    supply: &[String],
) -> Result<(String, Vec<String>)> {
    let issue = &show["issue"];
    let id = issue["id"].as_str().unwrap_or("");
    let title = issue["title"].as_str().unwrap_or("");
    let mut t = format!(
        "# Review {id}: {title}\n\n\
         You review a change blind: you see what it must achieve and the change itself, \
         not how it was built. aiq acts on your verdict.\n\n"
    );
    if let Some(goal) = cfg.values.get("goal") {
        t.push_str(&format!("Project goal: {goal}\n"));
    }
    if let Some(p) = issue["parent"].as_str() {
        let ps = ait.show(p)?;
        let pt = ps["issue"]["title"].as_str().unwrap_or("");
        let first = first_line(ps["issue"]["body"].as_str().unwrap_or(""));
        t.push_str(&format!("Parent {p} ({pt}): {first}\n"));
    }
    t.push_str("\n## Outcome\n\n");
    let body = issue["body"].as_str().unwrap_or("").trim();
    t.push_str(if body.is_empty() { title } else { body });
    t.push_str("\n\n## Criteria\n\n");
    let crit = integrate::criteria(show);
    for c in &crit {
        t.push_str(&format!(
            "{}. {} (proof: {})\n",
            c["n"],
            c["text"].as_str().unwrap_or(""),
            c["evidence"].as_str().unwrap_or("none")
        ));
    }
    let stat = git::ok(&repo.root, &["diff", "--stat", base, tip])?;
    let split = crate::reviewdiff::split(&repo.root, dir, cfg, (base, tip), supply)?;
    t.push_str(&format!(
        "\n## The change\n\n\
         This folder is a checkout of the change at `{tip}`. Its base on main is `{base}`; \
         `git diff {base} {tip}` shows it in full.\n\n```\n{}\n```\n\n```diff\n{}\n```\n",
        stat.trim_end(),
        split.shown
    ));
    t.push_str(&crate::reviewdiff::section(&split, base, tip));
    t.push_str(&crate::review_history::section(repo, cfg, id, tip)?);
    t.push_str(&rulings(cfg, show));
    let tests = proof::cited_tests(&crit);
    if !tests.is_empty() {
        t.push_str(&format!(
            "\n## Door tests\n\nThe tests cited as proof: {}. Check that each exists and tests what its criterion says.\n",
            tests.join(", ")
        ));
    }
    let by_review = crate::proofkinds::reviewed(&crit);
    if !by_review.is_empty() {
        t.push_str("\n## Proved by your review\n\nNo test proves these: check that each holds in this change. One that does not hold is a `criteria` finding and fails the review.\n\n");
        for (n, text, ev) in &by_review {
            t.push_str(&format!("{n}. {text} (proof: {ev})\n"));
        }
    }
    crate::proofkinds::remember(repo, id, &crit)?;
    let rules = crate::lenses::rules(repo, cfg, tip)?;
    t.push_str(rules.as_deref().unwrap_or(""));
    if let Some(logs) = verdict.parent() {
        t.push_str(&crate::lenses::facts(cfg, dir, logs, base, tip)?.unwrap_or_default());
    }
    let (rule, kind) = match rules {
        Some(_) => (
            "6. Rules: the change follows the project's rules above.\n",
            "|rules",
        ),
        None => ("", ""),
    };
    let (judge, read) = if split.unshown.is_empty() {
        ("Judge from the diff above", "")
    } else {
        (
            "Judge from the whole diff: the part above and every file listed as not shown",
            "read: <path of each file not shown above, one per line>\n",
        )
    };
    t.push_str(&format!(
        "\n## What to check\n\n\
         1. Criteria: each criterion holds in this change, and its cited test proves it.\n\
         2. Tests: the tests run the behaviour they name; none was weakened, skipped or removed to pass.\n\
         3. Wired: new code is reachable from where the outcome needs it, not only from its tests.\n\
         4. Reuse and legibility: the change uses what the codebase already has and reads clearly.\n\
         5. Scope: does the diff do anything beyond the outcome? Name it.\n\
         {rule}\nA review reads; it does not run. After you, the gate builds the change and runs every \
         cited test, so do not run builds or tests here: their output fills your context and \
         proves nothing the gate does not. {judge}. Open other files where the \
         diff is not enough, and search the codebase to check reuse: whether what the diff adds \
         already exists.\n\
         \n## How to finish\n\n\
         Write your verdict to `{}`, one item per line:\n\n\
         ```\nverdict: pass\nsummary: <one line>\nfinding: <criteria|tests|wired|reuse{kind}> | <file:line> | <what is wrong>\nfollowup: <file:line> | <what could be better>\nscope: none\n{read}```\n\n\
         Use `verdict: fail` when the change must be reworked; a fail names at least one finding. \
         A point that breaks no criterion, test, wiring or rule (style, naming, a smaller \
         improvement) is a `followup:` line, not a finding: it never fails the change (when only \
         such points are left, the verdict is `pass`), and the owner decides whether to file it. \
         `scope:` says what the diff does beyond the outcome, or `none`. \
         Changes you make in this folder are discarded. Then stop.\n",
        verdict.display()
    ));
    if let Some(file) = cfg.values.get("prompt.verify") {
        let text = std::fs::read_to_string(repo.root.join(file))
            .map_err(|e| AiqError::config(format!("prompt.verify {file}: {e}")))?;
        t.push('\n');
        t.push_str(text.trim_end());
        t.push('\n');
    }
    Ok((t, split.unshown))
}

/// The owner's rulings on the issue, for its review: each `answer:` or
/// `owner:` note the owner wrote (not one an aiq session wrote, such as a
/// planning job's answer), with the question it answers. A reviewer that
/// never saw a ruling failed a change for following it (2026-12-04).
/// Builder notes stay out: the review stays blind to how it was built.
fn rulings(cfg: &Config, show: &Value) -> String {
    let prefix = cfg.get("session_prefix", "aiq-");
    let mut question = None;
    let mut out = String::new();
    for n in show["notes"].as_array().into_iter().flatten() {
        let body = n["body"].as_str().unwrap_or("").trim();
        if body.starts_with("question:") {
            question = Some(body);
            continue;
        }
        let by = n["session"].as_str().unwrap_or("");
        let ruling = body.starts_with("answer:")
            || (body.starts_with("owner:") && !body.starts_with("owner: gate again"));
        if !ruling || by.starts_with(prefix.as_str()) {
            continue;
        }
        if let Some(q) = question.take() {
            out.push_str(&format!("- {q}\n  {body}\n"));
        } else {
            out.push_str(&format!("- {body}\n"));
        }
    }
    if out.is_empty() {
        return out;
    }
    format!(
        "\n## The owner's rulings on this issue\n\nThese are part of the outcome: judge the change \
         against them, not against wording they changed.\n\n{out}"
    )
}

/// The refutation brief: the change and the findings, one by one.
pub fn refute(show: &Value, base: &str, tip: &str, findings: &[String], verdict: &Path) -> String {
    let issue = &show["issue"];
    let mut t = format!(
        "# Test the findings on {}: {}\n\nA reviewer asked for changes. Try to disprove each finding \
         against the change; uphold it only if it holds.\n\n## Outcome\n\n{}\n\n\
         This folder is a checkout of the change at `{tip}`; `git diff {base} {tip}` shows it.\n\n## Findings\n\n",
        issue["id"].as_str().unwrap_or(""),
        issue["title"].as_str().unwrap_or(""),
        issue["body"].as_str().unwrap_or("").trim()
    );
    for (i, f) in findings.iter().enumerate() {
        t.push_str(&format!("{}. {f}\n", i + 1));
    }
    t.push_str(&format!(
        "\n## How to finish\n\nWrite one line per finding to `{}`: `upheld: <n>` or \
         `refuted: <n> | <why it does not hold>`. Then stop.\n",
        verdict.display()
    ));
    t
}

/// The frame brief (S6): answer a worker's question, or split an issue into
/// ready child issues with no outcome beyond its own.
pub fn frame(repo: &Repo, cfg: &Config, show: &Value, mode: &str, out: &Path) -> Result<String> {
    let issue = &show["issue"];
    let id = issue["id"].as_str().unwrap_or("");
    let title = issue["title"].as_str().unwrap_or("");
    let body = issue["body"].as_str().unwrap_or("").trim();
    let mut t = format!("# Plan {id}: {title}\n\n");
    if let Some(goal) = cfg.values.get("goal") {
        t.push_str(&format!("Project goal: {goal}\n\n"));
    }
    if let Some(d) = crate::trials::decisions(repo, cfg)? {
        t.push_str(&format!(
            "## Decisions the owner already made\n\n{}\n\nWhen one of these settles a question, \
             answer from it and name it; write `owner:` only when none does.\n\n",
            d.trim_end()
        ));
    }
    t.push_str(&format!(
        "## Outcome\n\n{}\n",
        if body.is_empty() { title } else { body }
    ));
    for c in show["criteria"].as_array().into_iter().flatten() {
        t.push_str(&format!("- {}\n", c["text"].as_str().unwrap_or("")));
    }
    if mode == "question" {
        let q = crate::frame::open_question(show).unwrap_or_default();
        t.push_str(&format!(
            "\n## The question\n\nThe worker building it asked: {q}\n\n## How to finish\n\n\
             Answer it from the repository and the design in your pack. Write to `{}` either\n\
             `answer: <the answer>` or, when only the owner can decide, `owner: <the question for the owner>`. Then stop.\n",
            out.display()
        ));
    } else {
        t.push_str(&format!(
            "\n## How to finish\n\nSplit this outcome into small issues a worker can each build and prove with a test. \
             Together they deliver this outcome and nothing beyond it. Write to `{}` one line per issue, \
             and one line per dependency:\n\n```\nchild: <title> | <outcome, one line> | <criterion>; <criterion>\nneeds: <n> <m>\n```\n\n\
             (`needs: 2 1`: the second needs the first.) When only the owner can decide how, write \
             `owner: <the question>` instead. Then stop.\n",
            out.display()
        ));
    }
    if let Some(file) = cfg.values.get("prompt.frame") {
        let text = std::fs::read_to_string(repo.root.join(file))
            .map_err(|e| AiqError::config(format!("prompt.frame {file}: {e}")))?;
        t.push('\n');
        t.push_str(text.trim_end());
        t.push('\n');
    }
    Ok(t)
}

/// The issue's last handoff, bound to the main it was written at: the
/// `main at <sha>` it names (aiq's own handoffs), else main at its time.
/// Flagged stale when main has moved since; never refreshed.
fn handoff(repo: &Repo, main: &str, h: &Value) -> Result<String> {
    let Some(body) = h["body"].as_str().filter(|b| !b.trim().is_empty()) else {
        return Ok(String::new());
    };
    let mut t = format!(
        "\n## Last handoff ({}, {})\n\n{}\n",
        h["session"].as_str().unwrap_or(""),
        h["at"].as_str().unwrap_or(""),
        body.trim()
    );
    let named = body
        .split("main at ")
        .nth(1)
        .and_then(|r| r.split(|c: char| !c.is_ascii_hexdigit()).next())
        .filter(|s| s.len() >= 7);
    let since: Vec<String> = match named {
        Some(sha) => git::ok(
            &repo.root,
            &["log", "--format=%h %s", &format!("{sha}..{main}")],
        )?
        .lines()
        .map(str::to_string)
        .collect(),
        None => {
            let at = h["at_ms"].as_i64().unwrap_or(i64::MAX);
            git::ok(&repo.root, &["log", "--format=%ct %h %s", "-200", main])?
                .lines()
                .filter_map(|l| l.split_once(' '))
                .filter(|(ct, _)| ct.parse::<i64>().is_ok_and(|s| s * 1000 > at))
                .map(|(_, rest)| rest.to_string())
                .collect()
        }
    };
    if !since.is_empty() {
        t.push_str(&format!(
            "\nStale: main has moved {} commit(s) since this handoff was written; check them before relying on it:\n",
            since.len()
        ));
        for l in since.iter().take(5) {
            t.push_str(&format!("- {l}\n"));
        }
    }
    Ok(t)
}

/// The issue's newest notes (up to 10, oldest first), for a fresh session
/// that carries on earlier work: what the earlier one learnt and was told.
fn notes(show: &Value) -> String {
    let all: Vec<&str> = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
        .filter(|b| !b.starts_with("submitted "))
        .collect();
    if all.is_empty() {
        return String::new();
    }
    let last = &all[all.len().saturating_sub(10)..];
    format!(
        "\n## The issue's notes\n\n{}\n",
        last.iter()
            .map(|n| format!("- {}", crate::output::line(n, 600)))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_review_sees_the_owners_rulings_and_no_one_elses_notes() {
        let cfg = Config {
            file: None,
            values: Default::default(),
            file_values: Default::default(),
            dashboard: Default::default(),
            main_branch: "main".into(),
            worktrees: "w".into(),
        };
        let show = json!({"notes": [
            {"session": "aiq-build-A-1", "body": "question: keep the three files?"},
            {"session": "owner", "body": "answer: yes, they stay"},
            {"session": "aiq-frame-A-1", "body": "answer: use blue (frame job 9)"},
            {"session": "aiq-build-A-1", "body": "handoff: done it my way"},
            {"session": "me", "body": "owner: send back: drop the cache"},
            {"session": "owner", "body": "owner: gate again at abc"},
        ]});
        let t = rulings(&cfg, &show);
        assert!(t.contains("## The owner's rulings"), "{t}");
        assert!(
            t.contains("- question: keep the three files?\n  answer: yes, they stay\n"),
            "{t}"
        );
        assert!(t.contains("- owner: send back: drop the cache\n"), "{t}");
        assert!(!t.contains("blue") && !t.contains("handoff") && !t.contains("gate again"));
        assert!(rulings(&cfg, &json!({"notes": []})).is_empty());
    }
}
