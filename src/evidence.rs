//! Evidence jobs (design §3, slice S6): an issue held in review because its
//! evidence keys do not hold (`finish held: ...`, not a protected path) gets
//! one light-tier job that re-points the keys. No new review: the code is
//! unchanged.
//!
//! The worker reads the outcome, the criteria with their current evidence,
//! the hold reason, each key that names no passed test with its candidates
//! from the gate's passed list, the tests the last gate passed and its
//! failed list, in a detached checkout of the submitted commit, and writes
//! `<n>: <evidence>` lines to `AIQ_EVIDENCE`. aiq reads them against the
//! passed list (a close spelling is re-pointed to the gate's name), applies
//! them (`ait criteria --check --force`) and notes it; the next integration
//! uses the cached gate. The gate is green and only names are wrong, so a
//! job that leaves nothing usable, writes back the evidence the criteria
//! already have (APP-7-05) or keys that still name no passed test sends
//! the issue back to its builder with the candidates (cause
//! `evidence-keys`), never straight to the owner; a repeat blocks it like
//! any repeated refusal. A second hold of the same submission after the
//! re-point blocks it too (§14.1, `finish held twice`). A re-point of the
//! commit the review read that only moves criteria off review proof keeps
//! the review's verdict.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::{integrate, launch, proof, review, testkeys};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

/// The last `finish ` note of an issue, if it is an evidence hold.
fn evidence_hold(show: &Value) -> Option<String> {
    let last = show["notes"]
        .as_array()?
        .iter()
        .filter_map(|n| n["body"].as_str())
        .rfind(|b| b.starts_with("finish "))?;
    (last.starts_with("finish held: ") && !last.contains("protected path"))
        .then(|| last.to_string())
}

fn tried(repo: &Repo, id: &str, hold: &str) -> Result<bool> {
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = 'evidence' AND issue = ?2
             AND json_extract(data, '$.hold') = ?3 AND state != 'interrupted'",
            params![repo.project, id, hold],
            |r| r.get(0),
        )
        .db()?;
    Ok(n > 0)
}

/// The tests the last green gate of `id` passed, and those it names as
/// failed (none, for a green gate).
pub(crate) fn passed(repo: &Repo, id: &str) -> Result<(Vec<String>, Vec<String>)> {
    let c = db::open()?;
    let keys: Option<(String, String)> = c
        .query_row(
            "SELECT passed_keys, failed_tests FROM gates WHERE project = ?1 AND result = 'green'
             AND EXISTS (SELECT 1 FROM json_each(gates.members) WHERE value = ?2)
             ORDER BY finished DESC LIMIT 1",
            params![repo.project, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })
        .db()?;
    let list = |k: &str| serde_json::from_str::<Vec<String>>(k).unwrap_or_default();
    match keys {
        Some((p, f)) => Ok((crate::passed::decode(&c, &repo.project, &p)?, list(&f))),
        None => Ok(Default::default()),
    }
}

/// The keys of the criteria that do not hold against `passed`.
pub(crate) fn unheld(crit: &[Value], passed: &[String]) -> Vec<testkeys::Unheld> {
    crit.iter()
        .flat_map(|c| {
            testkeys::resolve(
                &c["n"].to_string(),
                c["evidence"].as_str().unwrap_or(""),
                passed,
            )
            .unheld
        })
        .collect()
}

/// Starts up to `slots` evidence jobs.
pub fn start(ait: &Ait, repo: &Repo, cfg: &Config, slots: usize) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for issue in ait.in_review()? {
        if rows.len() >= slots {
            break;
        }
        let Some(id) = issue["id"].as_str() else {
            continue;
        };
        // One issue's error is that issue's: the next one still starts.
        let row = crate::isolate::one(repo, "evidence-start", id, || {
            let show = ait.show(id)?;
            let Some(hold) = evidence_hold(&show) else {
                return Ok(None);
            };
            let Some(sub) = integrate::submitted(repo, &show)? else {
                return Ok(None);
            };
            if tried(repo, id, &hold)? {
                return Ok(None);
            }
            launch_one(repo, cfg, &show, &hold, &sub.sha).map(Some)
        })?;
        rows.extend(row);
    }
    Ok(rows)
}

fn launch_one(repo: &Repo, cfg: &Config, show: &Value, hold: &str, tip: &str) -> Result<Value> {
    let id = show["issue"]["id"].as_str().unwrap_or("");
    let (engine, model) = review::pick(cfg, "light");
    let clean = launch::clean_room(repo)?;
    let template = launch::template(cfg, &engine, "light", clean, false)?.0;
    let prefix = cfg.get("session_prefix", "aiq-");
    let session = format!("{prefix}evidence-{id}");
    // The worker checks it out (crate::prepare): no checkout in the tick.
    let dir = repo.worktrees_dir(cfg).join(format!("evidence-{id}"));
    let token = format!("{:x}-{:x}-e", now_i64(), std::process::id());
    let exe = std::env::current_exe()?;
    let c = db::open()?;
    let job = db::write(&c, |c| {
        c.execute(
            "INSERT INTO jobs(project, kind, issue, state, token, program, started, session, attempt, data)
             VALUES (?1, 'evidence', ?2, 'starting', ?3, ?4, ?5, ?6, 1, '{}')",
            params![repo.project, id, token, exe.to_string_lossy(), now_i64(), session],
        )
        .db()?;
        Ok(c.last_insert_rowid())
    })?;
    let logs = crate::home::dir()?
        .join("logs")
        .join(&repo.project)
        .join(job.to_string());
    std::fs::create_dir_all(&logs)?;
    let pack = launch::pack(repo, cfg, "evidence", id, &logs)?;
    let mut words: Vec<String> =
        crate::proc::split(&launch::with_tools(cfg, "evidence", &template))?
            .into_iter()
            .map(|w| {
                w.replace("{model}", &model)
                    .replace("{session}", &launch::uuid())
                    .replace("{pack}", &pack.to_string_lossy())
            })
            .collect();
    let effort = crate::effort::apply(cfg, "light", &mut words)?;
    let out = logs.join("evidence.txt");
    let brief_path = logs.join("brief.md");
    std::fs::write(
        &brief_path,
        brief(repo, cfg, show, hold, &out)? + &crate::skills::section("evidence", &pack, &words),
    )?;
    let mut data = json!({
        "words": words,
        "dir": dir.to_string_lossy(),
        "env": [
            ["AIT_SESSION", session],
            ["AIQ_ISSUE", id],
            ["AIQ_ATTEMPT", "1"],
            ["AIQ_EVIDENCE", out.to_string_lossy()],
            ["AIQ_JOB_TOKEN", token],
            ["AIQ_KIND", "evidence"],
        ],
        "brief": brief_path.to_string_lossy(),
        "log": logs.join("engine.log").to_string_lossy(),
        "out": out.to_string_lossy(),
        "timeout_min": cfg.num("timeout.evidence")?,
        "stall_min": cfg.num("stall_minutes")?,
        "budget": cfg.num("budget.evidence")?,
        "engine": engine,
        "model": model,
        "hold": hold,
        "tip": tip,
    });
    effort.stamp(&mut data);
    data["prepare"] =
        json!({"worktree": crate::prepare::detached(repo, &dir, tip), "scratch": true});
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    launch::spawn(repo, cfg, job, &token)?;
    events::append(
        repo,
        Some(id),
        "evidence",
        "started",
        json!({"job": job, "effort": effort.level}),
    )?;
    Ok(
        json!({"issue": id, "kind": "evidence", "job": job, "state": "started",
        "engine": engine, "model": model}),
    )
}

fn brief(repo: &Repo, cfg: &Config, show: &Value, hold: &str, out: &Path) -> Result<String> {
    let issue = &show["issue"];
    let id = issue["id"].as_str().unwrap_or("");
    let mut t = format!(
        "# Evidence for {id}: {}\n\n\
         The change is reviewed and its gate is green, but its proof does not hold:\n\n> {}\n\n\
         Point each criterion at the test that proves it. The code is not changed.\n\n## Criteria\n\n",
        issue["title"].as_str().unwrap_or(""),
        hold.trim_start_matches("finish held: ")
    );
    for c in integrate::criteria(show) {
        t.push_str(&format!(
            "{}. {} (now: {})\n",
            c["n"],
            c["text"].as_str().unwrap_or(""),
            c["evidence"].as_str().unwrap_or("none")
        ));
    }
    let crit = integrate::criteria(show);
    let (p, failed) = passed(repo, id)?;
    t.push_str(&format!(
        "\nThe gate is green: it ran the change's tests and {}. A test is red only when \
         that failed list names it; a test you cannot find under a key is misnamed, not red.\n",
        if failed.is_empty() {
            "its failed list is empty".to_string()
        } else {
            format!("its failed list names {}", failed.join(", "))
        }
    ));
    let bad = unheld(&crit, &p);
    if !bad.is_empty() {
        t.push_str("\n## Keys that name no passed test\n\n");
        for u in &bad {
            t.push_str(&format!(
                "- criterion {}: `test:{}`; candidates from the gate's passed list: {}\n",
                u.n,
                u.key,
                if u.near.is_empty() {
                    "none".to_string()
                } else {
                    u.near.join(", ")
                }
            ));
        }
    }
    if !p.is_empty() {
        t.push_str(&passed_section(&crit, &p));
    }
    let cmd = cfg
        .values
        .get("test_keys")
        .filter(|c| !c.trim().is_empty())
        .map(|c| format!(" `{c}` prints the keys of the tests in this folder."))
        .unwrap_or_default();
    t.push_str(&format!(
        "\n## How to finish\n\nThis folder is a checkout of the change. Write one line per criterion to `{}`:\n\n\
         ```\n<n>: test:<key>\n```\n\n\
         Copy each key exactly as the gate wrote it above, with its class (`Class.Method`); a class \
         name alone stands for every test in that class. Pick from the candidates and the passed \
         list, never from memory.{cmd} \
         aiq checks every key you write against the gate's passed list; keys that still name no \
         passed test send the work back to its builder. \
         A criterion that cites a test keeps a `test:` key: aiq refuses a line that swaps it for \
         a commit or other proof. Then stop.\n",
        out.display()
    ));
    t.push_str(crate::proofkinds::RULES);
    if let Some(file) = cfg.values.get("prompt.evidence")
        && let Ok(text) = std::fs::read_to_string(repo.root.join(file))
    {
        t.push('\n');
        t.push_str(text.trim_end());
        t.push('\n');
    }
    Ok(t)
}

/// Above this many passed tests the brief lists only those that share a
/// name with a cited test (a real suite passes thousands).
const LIST_ALL: usize = 300;

/// The tests the gate passed, as the gate wrote them: all of them, or for a
/// big suite those whose method name a cited test shares.
fn passed_section(crit: &[Value], passed: &[String]) -> String {
    if passed.len() <= LIST_ALL {
        return format!(
            "\nTests the gate passed on this change: {}\n",
            passed.join(", ")
        );
    }
    let last = |s: &str| -> String {
        let m = s.split('(').next().unwrap_or(s).trim();
        m.rsplit('.').next().unwrap_or(m).to_string()
    };
    let wanted: Vec<String> = proof::cited_tests(crit).iter().map(|k| last(k)).collect();
    let mut near: Vec<&str> = passed
        .iter()
        .filter(|p| wanted.contains(&last(p)))
        .map(String::as_str)
        .collect();
    near.truncate(LIST_ALL);
    format!(
        "\nThe gate passed {} tests on this change. Those named like a cited test: {}\n",
        passed.len(),
        if near.is_empty() {
            "none".to_string()
        } else {
            near.join(", ")
        }
    )
}

/// Does every line the job wrote say what its criterion says now?
pub(crate) fn unchanged(crit: &[Value], lines: &[(u64, String)]) -> bool {
    lines.iter().all(|(n, ev)| {
        crit.iter().any(|c| {
            c["n"].as_u64() == Some(*n)
                && proof::same_evidence(c["evidence"].as_str().unwrap_or(""), ev)
        })
    })
}

/// `(criterion, evidence)` lines.
pub(crate) fn parse(text: &str) -> Vec<(u64, String)> {
    text.lines()
        .filter_map(|l| {
            let (n, ev) = l.split_once(':')?;
            let n: u64 = n.trim().trim_start_matches(['#', '-', ' ']).parse().ok()?;
            let ev = ev.trim();
            (!ev.is_empty()).then(|| (n, ev.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn a_job_that_writes_back_the_same_keys_changed_nothing() {
        let crit = [
            json!({"n": 1, "evidence": "test:A, test:B"}),
            json!({"n": 2, "evidence": "test:C"}),
        ];
        assert!(super::unchanged(&crit, &[(1, "test:A test:B".into())]));
        assert!(!super::unchanged(
            &crit,
            &[(1, "test:A test:B".into()), (2, "test:X.C".into())]
        ));
        assert!(!super::unchanged(&crit, &[(3, "test:C".into())]));
    }

    #[test]
    fn a_big_suite_lists_only_the_tests_named_like_a_cited_one() {
        let crit = [json!({"n": 1, "evidence": "test:Twin"})];
        let mut passed: Vec<String> = (0..400).map(|i| format!("Many.T{i}")).collect();
        passed.push("A.Twin(1)".into());
        passed.push("B.Twin".into());
        let t = super::passed_section(&crit, &passed);
        assert!(t.contains("passed 402 tests"), "{t}");
        assert!(t.ends_with("A.Twin(1), B.Twin\n"), "{t}");
        assert!(!t.contains("Many.T1"), "{t}");
        assert!(super::passed_section(&crit, &passed[..3]).contains("Many.T0, Many.T1, Many.T2"));
    }

    #[test]
    fn lines() {
        assert_eq!(
            super::parse("1: test:A.Works\nnoise\n2:  commit:abc\n3:\n"),
            vec![
                (1, "test:A.Works".to_string()),
                (2, "commit:abc".to_string())
            ]
        );
    }
}
