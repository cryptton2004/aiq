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
use crate::{integrate, jobs, launch, proof, review, testkeys};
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
             AND json_extract(data, '$.hold') = ?3",
            params![repo.project, id, hold],
            |r| r.get(0),
        )
        .db()?;
    Ok(n > 0)
}

/// The tests the last green gate of `id` passed, and those it names as
/// failed (none, for a green gate).
fn passed(repo: &Repo, id: &str) -> Result<(Vec<String>, Vec<String>)> {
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
    Ok(keys.map(|(p, f)| (list(&p), list(&f))).unwrap_or_default())
}

/// The keys of the criteria that do not hold against `passed`.
fn unheld(crit: &[Value], passed: &[String]) -> Vec<testkeys::Unheld> {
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
        let show = ait.show(id)?;
        let Some(hold) = evidence_hold(&show) else {
            continue;
        };
        let Some(sub) = integrate::submitted(repo, &show)? else {
            continue;
        };
        if tried(repo, id, &hold)? {
            continue;
        }
        rows.push(launch_one(repo, cfg, &show, &hold, &sub.sha)?);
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
    let dir = review::worktree(repo, cfg, &format!("evidence-{id}"), tip)?;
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
    let words: Vec<String> = crate::proc::split(&launch::with_tools(cfg, "evidence", &template))?
        .into_iter()
        .map(|w| {
            w.replace("{model}", &model)
                .replace("{session}", &launch::uuid())
                .replace("{pack}", &pack.to_string_lossy())
        })
        .collect();
    let out = logs.join("evidence.txt");
    let brief_path = logs.join("brief.md");
    std::fs::write(
        &brief_path,
        brief(repo, cfg, show, hold, &out)? + &crate::skills::section("evidence", &pack, &words),
    )?;
    let data = json!({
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
    c.execute(
        "UPDATE jobs SET data = ?1 WHERE id = ?2",
        params![data.to_string(), job],
    )
    .db()?;
    launch::spawn(repo, cfg, job, &token)?;
    events::append(repo, Some(id), "evidence", "started", json!({"job": job}))?;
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
fn unchanged(crit: &[Value], lines: &[(u64, String)]) -> bool {
    lines.iter().all(|(n, ev)| {
        crit.iter().any(|c| {
            c["n"].as_u64() == Some(*n)
                && proof::same_evidence(c["evidence"].as_str().unwrap_or(""), ev)
        })
    })
}

/// `(criterion, evidence)` lines.
fn parse(text: &str) -> Vec<(u64, String)> {
    text.lines()
        .filter_map(|l| {
            let (n, ev) = l.split_once(':')?;
            let n: u64 = n.trim().trim_start_matches(['#', '-', ' ']).parse().ok()?;
            let ev = ev.trim();
            (!ev.is_empty()).then(|| (n, ev.to_string()))
        })
        .collect()
}

/// Collects evidence jobs; returns their rows and how many still run.
pub fn collect(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, started, data FROM jobs
             WHERE project = ?1 AND kind = 'evidence' AND state IN ('starting', 'running', 'exited')",
        )
        .db()?;
    type Row = (
        i64,
        String,
        String,
        Option<u32>,
        String,
        Option<String>,
        i64,
        String,
    );
    let open: Vec<Row> = st
        .query_map(params![repo.project], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut rows = Vec::new();
    let mut running = 0;
    for (job, id, state, pid, token, program, started, data) in open {
        crate::isolate::at(job, &id);
        let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        // A process not found is looked at again before it counts as gone.
        let seen = if state == "exited" {
            crate::faults::Seen::Gone
        } else {
            crate::faults::look(
                job,
                pid.is_some_and(|p| jobs::is_ours(p, &token, &program.clone().unwrap_or_default()))
                    || (pid.is_none() && now_i64() - started < 60_000),
                &d,
            )?
        };
        let alive = seen != crate::faults::Seen::Gone;
        let lost = state != "exited" && !alive;
        if lost {
            crate::faults::mark(
                job,
                "running",
                "the worker process is gone (a crash, a reboot or an aiq update)",
            )?;
        }
        if alive {
            running += 1;
            rows.push(json!({"issue": id, "kind": "evidence", "job": job, "state": "working"}));
            continue;
        }
        review::remove_worktree(repo, Path::new(d["dir"].as_str().unwrap_or("")));
        let lines =
            parse(&std::fs::read_to_string(d["out"].as_str().unwrap_or("")).unwrap_or_default());
        let end = |s: &str| -> Result<()> {
            c.execute(
                "UPDATE jobs SET state = ?1, ended = COALESCE(ended, ?2) WHERE id = ?3",
                params![s, now_i64(), job],
            )
            .db()?;
            Ok(())
        };
        // A job for a submission that is no longer the issue's writes
        // nothing and refuses nothing: its keys were found against an
        // older commit.
        let tip = d["tip"].as_str().unwrap_or("");
        let before = ait.fresh(&["show", &id])?;
        if !tip.is_empty() && integrate::submitted(repo, &before)?.is_none_or(|s| s.sha != tip) {
            end("stale")?;
            events::append(
                repo,
                Some(&id),
                "evidence",
                "stale",
                json!({"job": job, "tip": tip}),
            )?;
            rows.push(
                json!({"issue": id, "kind": "evidence", "job": job, "state": "stale",
                "reason": "the issue was submitted again while the job ran: nothing written"}),
            );
            continue;
        }
        let crit = integrate::criteria(&before);
        let (passed, _) = passed(repo, &id)?;
        let hold = d["hold"].as_str().unwrap_or("");
        let list: Vec<String> = lines.iter().map(|(n, e)| format!("{n}: {e}")).collect();
        // What the job wrote, read against the gate's passed list as an
        // integration would (a close spelling re-pointed to the gate's).
        let mut lines = lines;
        let mut still: Vec<testkeys::Unheld> = Vec::new();
        for (n, ev) in lines.iter_mut() {
            let r = testkeys::resolve(&n.to_string(), ev, &passed);
            still.extend(r.unheld);
            // As ait will store it: what is compared below is what is written.
            *ev = crate::ait_limits::fit_evidence(&r.evidence, crate::ait_limits::TEXT_MAX);
        }
        let same = !lines.is_empty() && unchanged(&crit, &lines);
        let dropped = crate::listkeys::dropped_tests(&crit, &lines);
        let failure = if lines.is_empty() {
            Some("an evidence job could not re-point its proof".to_string())
        } else if !dropped.is_empty() {
            Some(format!(
                "an evidence job took the test proof off criteria {}; a test is never swapped \
                 for weaker proof",
                dropped.join(", ")
            ))
        } else if same {
            Some(format!(
                "an evidence job wrote back the evidence it already had ({})",
                list.join("; ")
            ))
        } else if !still.is_empty() && !passed.is_empty() {
            Some(format!(
                "an evidence job wrote keys that name no passed test ({})",
                list.join("; ")
            ))
        } else {
            None
        };
        if let Some(why) = failure {
            // The gate is green and only the names are wrong: never the
            // owner's (APP-7-05, OPS-100-68/-69/-77). The builder gets the
            // keys that do not hold and the gate's candidates for each; a
            // second time for the same cause goes to the owner (§14.1).
            end("failed")?;
            let mut bad = unheld(&crit, &passed);
            if bad.is_empty() {
                bad = still;
            }
            let mut ns: Vec<String> = bad.iter().map(|u| u.n.clone()).collect();
            ns.extend(dropped.iter().cloned());
            crate::listkeys::remember(repo, &id, &ns)?;
            let keys: Vec<String> = bad
                .iter()
                .map(|u| {
                    format!(
                        "criterion {} `test:{}` (candidates: {})",
                        u.n,
                        u.key,
                        if u.near.is_empty() {
                            "none named like it".to_string()
                        } else {
                            u.near.join(", ")
                        }
                    )
                })
                .collect();
            let msg = format!(
                "the gate is green but test keys name no passed test: {}. {why}. Re-check each \
                 criterion with a key exactly as the gate's passed list writes it; the code needs \
                 no change",
                if keys.is_empty() {
                    hold.trim_start_matches("finish held: ").to_string()
                } else {
                    keys.join("; ")
                }
            );
            // The note keeps it on the issue's record after the state moves on.
            let what = if same { "unchanged" } else { "not re-pointed" };
            ait.note(&id, &format!("evidence {what} (job {job}): {why}"))?;
            let row = integrate::rework(ait, repo, cfg, &id, "evidence-keys", &msg, true)?;
            events::append(
                repo,
                Some(&id),
                "evidence",
                "failed",
                json!({"job": job, "wrote": list, "to": row["to"]}),
            )?;
            rows.push(json!({"issue": id, "kind": "evidence", "job": job,
                "state": row["to"], "reason": row["reason"]}));
            continue;
        }
        let before = integrate::criteria(&before);
        for (n, ev) in &lines {
            ait.call(&[
                "criteria",
                &id,
                "--check",
                &n.to_string(),
                "--evidence",
                ev,
                "--force",
            ])?;
        }
        let list: Vec<String> = lines.iter().map(|(n, e)| format!("{n}: {e}")).collect();
        ait.note(
            &id,
            &format!(
                "evidence re-pointed by aiq (job {job}): {}",
                list.join("; ")
            ),
        )?;
        // aiq's own re-point of the commit the review read keeps the
        // review, when it only took criteria off review proof (onto a test
        // the gate checks): it voided a review once (2026-12-13).
        let after = integrate::criteria(&ait.fresh(&["show", &id])?);
        let kept = !tip.is_empty()
            && crate::proofkinds::keep_narrowed(repo, &id, &before, &lines, &after)?;
        end("ok")?;
        events::append(
            repo,
            Some(&id),
            "evidence",
            "repointed",
            json!({"job": job, "keys": list, "review_kept": kept}),
        )?;
        rows.push(json!({"issue": id, "kind": "evidence", "job": job, "state": "re-pointed", "keys": list}));
    }
    Ok((rows, running))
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
