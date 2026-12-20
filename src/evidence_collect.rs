//! Reading finished evidence jobs (see `crate::evidence`): what each wrote
//! is checked and written to ait, or the issue goes back to its builder.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::evidence::{parse, passed, unchanged, unheld};
use crate::{integrate, review, testkeys};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::Path;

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

/// Collects evidence jobs; returns their rows and how many still run. One
/// job's error is that job's (`crate::isolate`): the others are read.
pub fn collect(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, started, data FROM jobs
             WHERE project = ?1 AND kind = 'evidence' AND state IN ('starting', 'running', 'exited')",
        )
        .db()?;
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
    for r in open {
        let (job, id) = (r.0, r.1.clone());
        match one(ait, repo, cfg, &c, r) {
            Ok((row, run)) => {
                running += usize::from(run);
                rows.push(row);
            }
            Err(e) => rows.push(crate::isolate::failed(ait, repo, "evidence", job, &id, &e)?),
        }
    }
    Ok((rows, running))
}

/// One job: its row, and whether it still runs.
fn one(ait: &Ait, repo: &Repo, cfg: &Config, c: &Connection, r: Row) -> Result<(Value, bool)> {
    let (job, id, state, pid, token, program, started, data) = r;
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    // A process not found is looked at again before it counts as gone.
    let seen = if state == "exited" {
        crate::faults::Seen::Gone
    } else {
        crate::alive::look(
            job,
            pid,
            &token,
            program.as_deref().unwrap_or(""),
            started,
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
        return Ok((
            json!({"issue": id, "kind": "evidence", "job": job, "state": "working"}),
            true,
        ));
    }
    review::remove_worktree(repo, Path::new(d["dir"].as_str().unwrap_or("")));
    if lost {
        // aiq's fault, not the work's (a worker that could not even check
        // the tip out ends here too): tried again, until `fault_retries`
        // park it.
        c.execute(
            "UPDATE jobs SET state = 'interrupted' WHERE id = ?1",
            params![job],
        )
        .db()?;
        let n = crate::faults::count(repo, "evidence", &id)?;
        let mut row = json!({"issue": id, "kind": "evidence", "job": job, "state": "lost",
            "reason": "the worker process is gone; not charged"});
        if n > cfg.num("fault_retries")? as i64 {
            let gone = crate::faults::gone_why(job, "the worker process is gone");
            let why = crate::faults::parked_reason("evidence", n, &gone);
            ait.state(&id, "blocked", &why)?;
            row["state"] = json!("parked");
            row["reason"] = json!(why);
        }
        return Ok((row, false));
    }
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
        return Ok((
            json!({"issue": id, "kind": "evidence", "job": job, "state": "stale",
            "reason": "the issue was submitted again while the job ran: nothing written"}),
            false,
        ));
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
    let long: Vec<String> = lines
        .iter()
        .filter(|(_, e)| !crate::ait_limits::fits(e))
        .map(|(n, _)| n.to_string())
        .collect();
    let failure = if lines.is_empty() {
        Some("an evidence job could not re-point its proof".to_string())
    } else if !long.is_empty() {
        Some(format!(
            "an evidence job wrote more proof keys for criteria {} than fit ait's {} characters",
            long.join(", "),
            crate::ait_limits::TEXT_MAX
        ))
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
        crate::isolate::writing(job)?;
        ait.note(&id, &format!("evidence {what} (job {job}): {why}"))?;
        let row = integrate::rework(ait, repo, cfg, &id, "evidence-keys", &msg, true)?;
        events::append(
            repo,
            Some(&id),
            "evidence",
            "failed",
            json!({"job": job, "wrote": list, "to": row["to"]}),
        )?;
        // Ended only once its outcome is written: an error before this
        // leaves the job to be read again next tick.
        end("failed")?;
        return Ok((
            json!({"issue": id, "kind": "evidence", "job": job,
            "state": row["to"], "reason": row["reason"]}),
            false,
        ));
    }
    let before = integrate::criteria(&before);
    // From here its outcome is written: an error parks the issue at once
    // (a second read would take its own keys for "unchanged").
    crate::isolate::writing(job)?;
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
    let kept =
        !tip.is_empty() && crate::proofkinds::keep_narrowed(repo, &id, &before, &lines, &after)?;
    end("ok")?;
    events::append(
        repo,
        Some(&id),
        "evidence",
        "repointed",
        json!({"job": job, "keys": list, "review_kept": kept}),
    )?;
    Ok((
        json!({"issue": id, "kind": "evidence", "job": job, "state": "re-pointed", "keys": list}),
        false,
    ))
}
