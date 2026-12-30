//! Collecting review jobs: reading a finished reviewer's verdict and
//! acting on it, and what happens when a reviewer leaves none.

use super::read;
use super::repeat;
use super::rounds::{base_of, next_round, within};
use super::verdict::{Verdict, concrete, parse, refuted, remarks};
use super::{Carry, launch_one, remove_worktree};
use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::failcause::Cause;
use crate::jobs::end::{End, end};
use crate::{git, integrate};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

fn risk_high(show: &Value) -> bool {
    show["issue"]["labels"]
        .as_array()
        .is_some_and(|l| l.iter().any(|x| x == "risk-high"))
}

/// A verify job not yet collected.
struct Open {
    id: i64,
    issue: String,
    state: String,
    pid: Option<u32>,
    token: String,
    program: String,
    session: String,
    attempt: i64,
    started: i64,
    data: Value,
}

/// Collects verify jobs; returns their rows and how many still run.
pub fn collect(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<(Vec<Value>, usize)> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, state, pid, token, program, session, attempt, started, data
             FROM jobs WHERE project = ?1 AND kind = 'verify'
             AND state IN ('starting', 'running', 'exited') ORDER BY id",
        )
        .db()?;
    let open = st
        .query_map(params![repo.project], |r| {
            let data: String = r.get(9)?;
            Ok(Open {
                id: r.get(0)?,
                issue: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                state: r.get(2)?,
                pid: r.get(3)?,
                token: r.get(4)?,
                program: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                session: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                attempt: r.get(7)?,
                started: r.get(8)?,
                data: serde_json::from_str(&data).unwrap_or(Value::Null),
            })
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut rows = Vec::new();
    let mut running = 0;
    for j in open {
        let r = match collect_one(ait, repo, cfg, &j) {
            Ok(r) => r,
            Err(e) => crate::isolate::failed(ait, repo, "verify", j.id, &j.issue, &e)?,
        };
        if matches!(
            r["state"].as_str(),
            Some("reviewing" | "started" | "refuting")
        ) {
            running += 1;
        }
        rows.push(r);
    }
    Ok((rows, running))
}

fn collect_one(ait: &Ait, repo: &Repo, cfg: &Config, j: &Open) -> Result<Value> {
    let rid = j.issue.as_str();
    let parent = j.data["parent"].as_str().unwrap_or("");
    let alive = j.state != "exited"
        && crate::alive::look(j.id, j.pid, &j.token, &j.program, j.started, &j.data)?
            != crate::faults::Seen::Gone;
    if alive {
        return Ok(
            json!({"issue": rid, "kind": "verify", "parent": parent, "job": j.id,
            "state": "reviewing", "minutes": (now_i64() - j.started) / 60_000,
            "engine": j.data["engine"], "model": j.data["model"]}),
        );
    }
    remove_worktree(repo, Path::new(j.data["dir"].as_str().unwrap_or("")));
    let me = ait.as_session(&j.session);
    let g = j.data["generation"].as_str().unwrap_or("0").to_string();
    let rev = ait.show(rid)?;
    let held = rev["claim"]["session"] == j.session.as_str() && rev["claim"]["status"] == "live";
    let stops = j.data["stops"].as_i64().unwrap_or(0);
    // Whatever becomes of the verdict or its worker: a remark is not lost
    // with a review that has to run again.
    let text = std::fs::read_to_string(j.data["verdict"].as_str().unwrap_or(""));
    let mut said = text.unwrap_or_default();
    if j.state != "exited" {
        // A worker that died may have left its last line half written.
        said.truncate(said.rfind('\n').map_or(0, |n| n + 1));
    }
    let points = crate::points::record(ait, repo, parent, rid, j.id, &remarks(&said))?;
    if j.state != "exited" && held {
        return lost(ait, &me, repo, cfg, j, &g);
    }
    let mut cause = Cause::Released;
    let why = if j.state != "exited" {
        GONE.to_string()
    } else if !held {
        "it no longer holds the review".to_string()
    } else {
        let text = std::fs::read_to_string(j.data["verdict"].as_str().unwrap_or(""));
        let mut unread: Vec<String> = Vec::new();
        // The files this round proved read, when its verdict was a pass.
        let mut proved: Vec<String> = Vec::new();
        let read = if j.data["mode"] == "refute" {
            let v = refuted(&text.unwrap_or_default(), &j.data["findings"]);
            let partial = strs(&j.data["partial"]);
            if v.pass && !partial.is_empty() {
                // Every finding was refuted, but the review that made them
                // never read all of the change: it cannot pass on that.
                Err(format!(
                    "every finding was refuted, but the review never read {} of the files \
                     the brief did not show",
                    partial.len()
                ))
            } else {
                Ok((v, Vec::new()))
            }
        } else {
            let log =
                std::fs::read_to_string(j.data["log"].as_str().unwrap_or("")).unwrap_or_default();
            let tip = j.data["tip"].as_str().unwrap_or("");
            let base = j.data["base"].as_str().unwrap_or("");
            let exists = |f: &str| {
                git::run(&repo.root, &["cat-file", "-e", &format!("{tip}:{f}")]).is_ok_and(|r| r.ok)
            };
            // Asked of git, for reviews started before deleted files were
            // left out of the list to read.
            let deleted = crate::reviewdiff::deleted(&repo.root, (base, tip));
            let gone = |f: &str| deleted.iter().any(|d| d == f);
            text.map_err(|_| "it wrote no verdict".to_string())
                .and_then(|t| parse(&t))
                .and_then(|v| {
                    let m = read::missing(&v.read, &j.data["unshown"], &log, gone);
                    if m.files.is_empty() {
                        Ok((v, Vec::new()))
                    } else if !v.pass && concrete(&v.findings, &m.files, exists) {
                        // A concrete fail goes back to the builder at once;
                        // the files it left unread are remembered.
                        Ok((v, m.files))
                    } else {
                        unread = m.files.clone();
                        if v.pass {
                            proved = strs(&j.data["unshown"])
                                .iter()
                                .map(|f| read::path(f))
                                .filter(|f| !m.files.contains(f))
                                .chain(strs(&j.data["supplied"]))
                                .collect();
                        }
                        Err(m.why())
                    }
                })
        };
        cause = match (&read, unread.is_empty()) {
            (Err(_), false) => Cause::Unread,
            _ => crate::failcause::or(
                j.data["why"].as_str().unwrap_or(""),
                &j.data,
                Cause::NoVerdict,
            ),
        };
        // A verdict that left files unread: the review runs again with
        // those files' diff in its brief, uncharged, as many of them as fit
        // the reviewer's context; the rest stay listed to read with git,
        // for a later round. A round runs only while it supplies a file no
        // round supplied before, so the rounds end. The spend of each run
        // stays on its job.
        if let Err(w) = &read
            && let Some(next) = next_round(&j.data, &unread, &proved)
        {
            let model = j.data["model"].as_str().unwrap_or("");
            let room = crate::context::room(cfg, model)?;
            let brief =
                std::fs::metadata(j.data["brief"].as_str().unwrap_or("")).map_or(0, |m| m.len());
            let (base, tip) = (
                j.data["base"].as_str().unwrap_or(""),
                j.data["tip"].as_str().unwrap_or(""),
            );
            let sizes = crate::reviewdiff::bytes(&repo.root, (base, tip), &next.supply);
            // The diffs this brief showed whole are names in the next one.
            let shown =
                crate::reviewdiff::bytes(&repo.root, (base, tip), &strs(&j.data["supplied"]));
            let supply = match within(base_of(brief, &shown), &next.supply, &sizes, room) {
                Ok(s) => s,
                Err(size) => return too_big(repo, &me, j, cause, &format!("{w}; {size}")),
            };
            // The tracker first: a release it refuses leaves this job to be
            // collected again.
            me.call(&["release", rid, "--gen", &g])?;
            end(j.id, End::Failed(Cause::Unread, w))?;
            events::append(
                repo,
                Some(rid),
                "verify",
                "unread",
                json!({"job": j.id, "parent": parent, "count": unread.len(),
                    "files": unread.iter().take(10).collect::<Vec<_>>()}),
            )?;
            let rev = ait.show(rid)?;
            let said = if supply.len() == unread.len() {
                "reviewed again with their diff in the brief".to_string()
            } else {
                format!(
                    "reviewed again with the diff of {} of them in the brief (the rest do not \
                     fit the reviewer's context and stay listed to read)",
                    supply.len()
                )
            };
            let carry = Carry { supply, ..next };
            let mut r = launch_one(
                ait,
                repo,
                cfg,
                &rev["issue"],
                j.attempt + 1,
                stops,
                None,
                &carry,
            )?;
            r["state"] = json!("resumed");
            r["reason"] = json!(format!("{w}; {said}"));
            return Ok(r);
        }
        // No round can make progress, and it ended the way an earlier
        // review of this change did, with nothing gained: running it again
        // would repeat it (crate docs of `repeat`). Checked after the
        // rounds, so a round that supplies new files always runs.
        if let Err(w) = &read
            && let Some(end) = repeat::end_of(w)
            && let Some(before) = repeat::record(
                repo,
                j.id,
                rid,
                (
                    j.data["base"].as_str().unwrap_or(""),
                    j.data["tip"].as_str().unwrap_or(""),
                ),
                &end,
            )?
            && end.repeats(&before)
        {
            return same_again(repo, &me, j, cause, &with_cause(w, &j.data));
        }
        match read {
            Ok((v, partial)) => {
                return verdict_done(ait, &me, repo, cfg, j, &g, &v, &partial, points);
            }
            Err(w) => with_cause(&w, &j.data),
        }
    };
    if !held {
        end(j.id, End::Interrupted(cause, &why))?;
        return Ok(
            json!({"issue": rid, "kind": "verify", "job": j.id, "state": "released", "reason": why}),
        );
    }
    if stops >= 1 {
        end(j.id, End::Failed(cause, &why))?;
        me.state(
            rid,
            "blocked",
            &format!("review stopped twice: {why} wake: owner"),
        )?;
        events::append(
            repo,
            Some(rid),
            "verify",
            "blocked",
            json!({"job": j.id, "reason": why}),
        )?;
        return Ok(
            json!({"issue": rid, "kind": "verify", "job": j.id, "state": "blocked", "reason": why}),
        );
    }
    end(j.id, End::Failed(cause, &why))?;
    me.call(&["release", rid, "--gen", &g])?;
    let rev = ait.show(rid)?;
    let mut r = launch_one(
        ait,
        repo,
        cfg,
        &rev["issue"],
        j.attempt + 1,
        stops + 1,
        None,
        &Carry::kept(&j.data),
    )?;
    r["state"] = json!("resumed");
    r["reason"] = json!(why);
    Ok(r)
}

/// A review that ended the way the one before it did: it waits for the
/// owner (or triage) at once, with nothing run again.
fn same_again(repo: &Repo, me: &Ait, j: &Open, cause: Cause, why: &str) -> Result<Value> {
    let rid = j.issue.as_str();
    end(j.id, End::Failed(cause, why))?;
    me.state(rid, "blocked", &repeat::reason(why))?;
    events::append(
        repo,
        Some(rid),
        "verify",
        "blocked",
        json!({"job": j.id, "reason": why, "repeat": true}),
    )?;
    Ok(
        json!({"issue": rid, "kind": "verify", "job": j.id, "state": "blocked",
        "reason": repeat::reason(why)}),
    )
}

/// A stop's reason with how the engine ended (`why` in the job's record),
/// which names the engine's own error when it gave one.
fn with_cause(w: &str, data: &Value) -> String {
    match data["why"].as_str().filter(|e| !e.is_empty()) {
        Some(e) => format!("{w} ({e})"),
        None => w.to_string(),
    }
}

/// A review whose next round cannot fit its reviewer's context: it is not
/// started (it would fail for certain); the review waits for the owner,
/// with the cause. The tracker first: a block it refuses leaves the job to
/// be collected again.
fn too_big(repo: &Repo, me: &Ait, j: &Open, cause: Cause, why: &str) -> Result<Value> {
    let rid = j.issue.as_str();
    me.state(
        rid,
        "blocked",
        &format!("review stopped: {why} wake: owner"),
    )?;
    end(j.id, End::Failed(cause, why))?;
    events::append(
        repo,
        Some(rid),
        "verify",
        "blocked",
        json!({"job": j.id, "reason": why}),
    )?;
    Ok(json!({"issue": rid, "kind": "verify", "job": j.id, "state": "blocked", "reason": why}))
}

#[allow(clippy::too_many_arguments)]
fn verdict_done(
    ait: &Ait,
    me: &Ait,
    repo: &Repo,
    cfg: &Config,
    j: &Open,
    g: &str,
    v: &Verdict,
    partial: &[String],
    points: usize,
) -> Result<Value> {
    let rid = j.issue.as_str();
    let parent = j.data["parent"].as_str().unwrap_or("");
    let model = j.data["model"].as_str().unwrap_or("");
    let summary = if v.summary.is_empty() {
        if v.pass {
            "no findings"
        } else {
            "changes needed"
        }
        .to_string()
    } else {
        v.summary.clone()
    };
    let findings: String = v
        .findings
        .iter()
        .map(|f| format!("\n- {f}"))
        .collect::<String>();
    // The job is marked collected only once the tracker took the verdict:
    // a tracker call that fails or times out leaves it to be collected
    // again, and the review's live state says what already happened.
    let was = me.fresh(&["show", rid])?["issue"]["state"]
        .as_str()
        .unwrap_or("")
        .to_string();
    if v.pass {
        if was != "done" {
            if !findings.is_empty() {
                me.note(rid, &format!("findings (not blocking):{findings}"))?;
            }
            me.call(&[
                "done",
                rid,
                "--summary",
                &summary,
                "--gen",
                g,
                "--ran",
                model,
            ])?;
        }
        end(j.id, End::Ok)?;
        events::append(
            repo,
            Some(rid),
            "verify",
            "passed",
            json!({"job": j.id, "parent": parent, "findings": v.findings,
                "followups": v.followups, "points": points}),
        )?;
        return Ok(
            json!({"issue": rid, "kind": "verify", "parent": parent, "job": j.id,
            "state": "passed", "summary": summary, "findings": v.findings,
            "followups": v.followups, "points": points}),
        );
    }
    // High risk (§16, item 5): a second blind pass tries to disprove each
    // finding before a fail can stand.
    if j.data["mode"] != "refute" && was != "dropped" && risk_high(&ait.show(parent)?) {
        end(j.id, End::Ok)?;
        let rev = ait.show(rid)?;
        let mut r = launch_one(
            ait,
            repo,
            cfg,
            &rev["issue"],
            1,
            0,
            Some((&v.findings, partial)),
            &Carry::default(),
        )?;
        r["state"] = json!("refuting");
        return Ok(r);
    }
    if was != "dropped" {
        me.note(rid, &format!("changes requested: {summary}{findings}"))?;
        me.state(rid, "dropped", &format!("changes requested: {summary}"))?;
    }
    crate::claims::release_dropped(ait, repo, cfg, rid)?;
    // A repeat is a fail that upholds an earlier round's finding; new
    // findings go back to the builder.
    let held =
        crate::review_history::held(&crate::review_history::rounds(repo, parent)?, &v.earlier);
    let mut msg: String = format!("{summary}; findings:{findings}")
        .chars()
        .take(1400)
        .collect();
    if !held.is_empty() {
        msg.push_str(&format!(
            "; {}{}",
            crate::review_history::STILL_HOLD,
            held.join(", ")
        ));
    }
    if held.is_empty()
        && crate::comment_only::all(repo, cfg, j.data["tip"].as_str().unwrap_or(""), &v.findings)?
    {
        msg.push_str(crate::comment_only::MARK);
    }
    // Sent back once only: a collect that is repeated after the parent
    // already left review does not refuse it again.
    let row = if ait.fresh(&["show", parent])?["issue"]["state"] == "in_review" {
        integrate::rework(ait, repo, cfg, parent, "review", &msg, false)?
    } else {
        json!({"issue": parent, "to": ait.show(parent)?["issue"]["state"]})
    };
    end(j.id, End::Ok)?;
    events::append(
        repo,
        Some(rid),
        "verify",
        "failed",
        json!({"job": j.id, "parent": parent, "summary": summary, "findings": v.findings,
            "held": held, "unread": partial, "followups": v.followups, "points": points}),
    )?;
    Ok(
        json!({"issue": rid, "kind": "verify", "parent": parent, "job": j.id,
        "state": "changes requested", "summary": summary, "findings": v.findings,
        "to": row["to"]}),
    )
}

/// Why a review whose worker vanished stopped.
const GONE: &str = "the worker process is gone (a crash, a reboot or an aiq update)";

/// A review whose worker vanished: aiq's fault, not the work's. Started
/// again uncharged, until `fault_retries` such faults park the review.
fn lost(ait: &Ait, me: &Ait, repo: &Repo, cfg: &Config, j: &Open, g: &str) -> Result<Value> {
    let rid = j.issue.as_str();
    crate::faults::mark(j.id, "interrupted", GONE)?;
    let gone = crate::faults::gone_why(j.id, GONE);
    events::append(
        repo,
        Some(rid),
        "verify",
        "aiq-error",
        json!({"job": j.id, "reason": gone}),
    )?;
    let n = crate::faults::count(repo, "verify", rid)?;
    if n > cfg.num("fault_retries")? as i64 {
        let reason = crate::faults::parked_reason("review", n, &gone);
        me.state(rid, "blocked", &reason)?;
        return Ok(
            json!({"issue": rid, "kind": "verify", "job": j.id, "state": "parked", "reason": reason}),
        );
    }
    me.call(&["release", rid, "--gen", g])?;
    let rev = ait.show(rid)?;
    let stops = j.data["stops"].as_i64().unwrap_or(0);
    let mut r = launch_one(
        ait,
        repo,
        cfg,
        &rev["issue"],
        j.attempt + 1,
        stops,
        None,
        &Carry::kept(&j.data),
    )?;
    r["state"] = json!("resumed");
    r["reason"] = json!(format!("{GONE}; not charged to the work"));
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_oversized_fallback_is_never_launched() {
        // A 380 KB brief and two unread diffs of 1.4 MB each against a 1M
        // context (2026-12-15's brief came to 2.8 MB): not one fits, so no
        // round starts, and the reason names the cause.
        let files = names(&["a.cs", "b.cs"]);
        let why = within(379_619, &files, &[Some(1_400_000); 2], 850_000).unwrap_err();
        assert!(
            why.starts_with("the brief with the unread files' diff (3.2 MB, about 1589810 tokens)"),
            "{why}"
        );
        assert!(why.contains("does not fit the reviewer's context"), "{why}");
        // Some fit: only those are supplied, in order, past one too big.
        let files = names(&["a.cs", "big.cs", "c.cs"]);
        let sizes = [Some(200_000), Some(2_000_000), Some(100_000)];
        let got = within(379_619, &files, &sizes, 850_000).unwrap();
        assert_eq!(got, ["a.cs", "c.cs"]);
        assert_eq!(within(1, &files, &[Some(1); 3], 850_000).unwrap(), files);
    }

    #[test]
    fn an_engine_errors_text_reaches_the_reason() {
        let r = json!({"is_error": true, "result": "Prompt is too long · the request is \
            ~1047508 tokens (limit 1000000)"});
        let said = crate::aiq_errors::said(Some(1), "the engine exited with code 1".into(), &r);
        let why = with_cause("it wrote no verdict", &json!({ "why": said }));
        assert!(
            why.starts_with(
                "it wrote no verdict (the engine exited with code 1; engine said: Prompt is too long"
            ),
            "{why}"
        );
        assert_eq!(
            with_cause("it wrote no verdict", &json!({})),
            "it wrote no verdict"
        );
    }
}
