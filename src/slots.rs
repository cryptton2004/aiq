//! Starting jobs in free worker slots (design §6), each tick after the
//! collect: reviews first, then the owner's delegations, then rework, main
//! red's fix and the next ready issues per lane, then planning in the slots
//! building left free. `workers` is the one number for parallelism: aiq
//! claims an issue only when it starts a job on it, and a claim ait refuses
//! at its WIP limit leaves the issue waiting for the next free claim.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::launch::{Resume, launch, rework};
use serde_json::{Value, json};

/// The lanes: prefix groups from `lanes = A,B | C`; none means one lane
/// of every prefix.
fn lanes(cfg: &Config) -> Vec<Vec<String>> {
    match cfg.values.get("lanes") {
        None => vec![Vec::new()],
        Some(l) => l
            .split('|')
            .map(|g| {
                g.split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect()
            })
            .collect(),
    }
}

fn lane_of(lanes: &[Vec<String>], id: &str) -> i64 {
    let prefix = id.split('-').next().unwrap_or(id);
    lanes
        .iter()
        .position(|l| l.iter().any(|p| p == prefix))
        .unwrap_or(0) as i64
}

/// Main red's fix when it is ready to start and is not running, paused
/// or claimed by someone else.
fn red_fix(
    ait: &Ait,
    repo: &Repo,
    running: &[(String, i64)],
    paused: &[String],
) -> Result<Option<String>> {
    let Some(red) = crate::mainred::current(repo)? else {
        return Ok(None);
    };
    let Some(bug) = red["bug"].as_str().filter(|b| !b.is_empty()) else {
        return Ok(None);
    };
    if running.iter().any(|(r, _)| r == bug) || paused.iter().any(|p| p == bug) {
        return Ok(None);
    }
    let b = ait.show(bug)?;
    Ok((b["issue"]["state"] == "ready" && b["claim"]["status"] != "live").then(|| bug.to_string()))
}

pub fn start(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    running: &[(String, i64)],
    paused: &[String],
    verifying: usize,
) -> Result<Vec<Value>> {
    let (workers, machine) = crate::project::worker_slots(repo, cfg.num("workers")? as usize)?;
    let mut running: Vec<(String, i64)> = running.to_vec();
    let mut others = verifying;
    // The engine refused the account: one job at most starts, as the test.
    let workers = if crate::account::test_due("")? {
        workers.min(running.len() + others + 1)
    } else {
        workers
    };
    if running.len() + others >= workers {
        let why = machine.unwrap_or_else(|| format!("all {workers} workers are busy"));
        // No stage ran: reviews wait for the same reason.
        let mut rows = vec![json!({"state": "idle", "reason": why, "stage": "all"})];
        rows.extend(crate::delegate::waiting(repo, &why)?);
        return Ok(rows);
    }
    let mut rows = Vec::new();
    // Main red: its ready fix owns the next free slot, ahead of every
    // other start (reviews of other issues cannot land while main is red).
    let mut fix = red_fix(ait, repo, &running, paused)?;
    let reserved = usize::from(fix.is_some());
    // Reviews first (design §6): finished work lands before new work starts.
    match crate::holds::launch_hold(repo, cfg, cfg.num("timeout.verify")?)? {
        // Marked so the build stage's own reason is the one pages show.
        Some(why) => rows.push(json!({"state": "idle", "reason": why, "stage": "review"})),
        None => {
            // Each start is its own step (crate::isolate): one that fails
            // is logged, and the others and the builds still start.
            type Start = fn(&Ait, &Repo, &Config, usize) -> Result<Vec<Value>>;
            let starts: [(&str, Start); 5] = [
                ("review-start", crate::review::start),
                ("evidence-start", crate::evidence::start),
                ("frame-start", crate::frame::questions),
                ("triage-start", crate::triage::start),
                ("retro-start", crate::retro::start),
            ];
            for (name, start) in starts {
                let free = workers.saturating_sub(running.len() + others + reserved);
                let at = crate::events::now_i64();
                let v = crate::isolate::step(repo, name, || start(ait, repo, cfg, free))?;
                others += if v.iter().any(|r| r["kind"] == name && r["state"] == "error") {
                    // A step that failed part-way: count what it started.
                    let kind = name.trim_end_matches("-start").replace("review", "verify");
                    crate::isolate::started_since(repo, &kind, at)?
                } else {
                    v.iter().filter(|r| started(r)).count()
                };
                rows.extend(v);
            }
        }
    }
    // The owner's delegations next, in the order given; `--now` ones even
    // in peak hours or while paused.
    let hold = crate::holds::launch_hold(repo, cfg, cfg.num("timeout.build")?)?;
    // Memory nearly full holds every new build, rework and main red's fix
    // included; only `--now` delegations still start.
    let memory = crate::holds::memory(cfg)?;
    let free = workers.saturating_sub(running.len() + others + reserved);
    let mut wip_full = false;
    let held = hold.as_deref().or(memory.as_deref());
    let delegated = crate::isolate::step(repo, "delegate-start", || {
        crate::delegate::start(ait, repo, cfg, free, held)
    })?;
    for r in delegated {
        if r["state"] == "building" || r["state"] == "rework" {
            running.push((r["issue"].as_str().unwrap_or("").to_string(), -1));
        } else if r["state"] == "framing" {
            others += 1;
        }
        wip_full |= r["wip"] == true;
        rows.push(r);
    }
    if let Some(why) = hold {
        if rows
            .iter()
            .all(|r| r["state"] != "idle" || r["stage"] == "review")
        {
            rows.push(idle(&why));
        }
        return Ok(rows);
    }
    let workers = workers.saturating_sub(others);
    if running.len() >= workers || wip_full {
        return Ok(rows);
    }
    let lanes = lanes(cfg);
    let laned = cfg.values.contains_key("lanes");
    // A claim ait refuses at its WIP limit starts nothing and fails
    // nothing: the issue waits for the next free claim.
    let mut try_launch =
        |id: &str, lane: i64, from: Option<&Resume>, rows: &mut Vec<Value>| match launch(
            ait, repo, cfg, id, lane, from,
        ) {
            Ok(r) => Ok(Some(r)),
            Err(e) if crate::ait::is_wip_limit(&e) => {
                rows.push(crate::frame::wip_row(id, &e));
                wip_full = true;
                Ok(None)
            }
            Err(e) => Err(e),
        };
    // A full review lane holds every build that would end in review
    // (`crate::backpressure`); main red's fix still goes first.
    let lane_full = match crate::backpressure::start_hold(ait, repo, cfg)? {
        Ok(hold) => hold,
        Err(why) => {
            rows.push(json!({"state": "note", "reason": why}));
            None
        }
    };
    // Main red: its fix goes first, whatever its lane (design §6, item 3);
    // until it has a slot, no rework or new build takes one.
    if let Some(bug) = fix.clone()
        && running.len() < workers
        && memory.is_none()
    {
        let back = rework(ait, repo, cfg, &bug)?;
        // A claim refused at ait's WIP limit: reworks, which hold their
        // claims already, still go on and may free one.
        if let Some(mut r) = try_launch(&bug, -1, back.as_ref(), &mut rows)? {
            r["reason"] = json!("main is red: its fix goes first");
            rows.push(r);
            running.push((bug.clone(), -1));
        }
        fix = None;
    }
    if let Some(bug) = fix {
        rows.push(idle(&format!(
            "main is red: the next free slot goes to its fix {bug}"
        )));
        return Ok(rows);
    }
    // Rework first: issues sent back to ready while still claimed by their
    // builder's session go back to that session (deliver before new work).
    let prefix = cfg.get("session_prefix", "aiq-");
    let back = ait.call(&["list", "--state", "ready", "--claimed", "--limit", "1000"])?;
    for issue in back["issues"].as_array().into_iter().flatten() {
        let Some(id) = issue["id"].as_str() else {
            continue;
        };
        if issue["claim"]["session"] != format!("{prefix}build-{id}").as_str()
            || running.iter().any(|(r, _)| r == id)
            || paused.iter().any(|p| p == id)
            || running.len() >= workers
            || lane_full.is_some()
            || memory.is_some()
        {
            continue;
        }
        let li = lane_of(&lanes, id);
        if laned && running.iter().any(|(_, l)| *l == li) {
            continue;
        }
        // What it needs may not be done yet; read only, one issue's error
        // is that issue's (crate::isolate).
        match ait.show(id).and_then(|s| crate::deps::unmet(ait, &s)) {
            Ok(None) => {}
            Ok(Some(why)) => {
                rows.push(json!({"issue": id, "state": "waiting", "reason": why}));
                continue;
            }
            Err(e) => {
                rows.push(crate::isolate::on_issue(repo, "build-start", id, &e)?);
                continue;
            }
        }
        let from = rework(ait, repo, cfg, id)?.unwrap_or_else(|| Resume {
            engine_session: String::new(),
            attempt: 1,
            stops: 0,
            from: None,
            why: "the issue came back to ready; carry on from the branch".to_string(),
            minutes: None,
        });
        let Some(mut r) = try_launch(id, li, Some(&from), &mut rows)? else {
            return Ok(rows);
        };
        r["state"] = json!("rework");
        r["reason"] = json!(from.why);
        rows.push(r);
        running.push((id.to_string(), li));
    }
    let mut busy = running.len();
    if busy >= workers {
        return Ok(rows);
    }
    if let Some(why) = lane_full {
        rows.push(idle(&why));
        return Ok(rows);
    }
    if let Some(why) = crate::holds::build_hold(ait, repo, cfg, true)? {
        rows.push(idle(&why));
        return Ok(rows);
    }
    let policy = crate::policy::of(cfg)?;
    let mut taken: Vec<String> = running.iter().map(|(i, _)| i.clone()).collect();
    taken.extend(paused.iter().cloned());
    'lanes: for (li, lane) in lanes.iter().enumerate() {
        let li = li as i64;
        if laned && running.iter().any(|(_, l)| *l == li) {
            continue;
        }
        let prefixes: Vec<Option<&str>> = if lane.is_empty() {
            vec![None]
        } else {
            lane.iter().map(|p| Some(p.as_str())).collect()
        };
        'lane: for p in prefixes {
            let ready: Vec<Value> = crate::offer::build(ait, repo, cfg, p, true)?
                .into_iter()
                .filter(buildable)
                .collect();
            // Rework keeps its place in line once its claim has lapsed.
            let line = crate::reworkq::first(
                repo,
                crate::policy::order(policy, ready.clone()),
                crate::events::now_i64(),
            )?;
            for issue in line {
                if busy >= workers {
                    break 'lane;
                }
                let Some(id) = issue["id"].as_str() else {
                    continue;
                };
                if taken.iter().any(|t| t == id) {
                    continue;
                }
                // Why it does not start, or how it starts. One issue's error
                // is that issue's: the next ready one is tried (crate::isolate).
                let pre = (|| -> Result<std::result::Result<Option<Resume>, Value>> {
                    if let Some(q) = crate::frame::open_question(&ait.show(id)?) {
                        // Said on the tick, so a ready issue that does not
                        // start is never silent (2026-12-05).
                        return Ok(Err(json!({"issue": id, "state": "skipped",
                            "reason": format!("an open question waits for its answer: {}", crate::output::line(&q, 200))})));
                    }
                    // The owner's go for tooling work counts as their promotion.
                    let why = match crate::guard::unpromoted(ait, cfg, id)? {
                        Some(_) if crate::tooling::approved(repo, id)? => None,
                        Some(w) => Some(w),
                        None => crate::tooling::waits(repo, cfg, id, &ait.show(id)?)?,
                    };
                    if let Some(why) = why {
                        return Ok(Err(json!({"issue": id, "state": "skipped", "reason": why})));
                    }
                    if let Some(why) = crate::waits::waiting(ait, repo, cfg, id)? {
                        return Ok(Err(json!({"issue": id, "state": "waiting", "reason": why})));
                    }
                    let back = rework(ait, repo, cfg, id)?;
                    // Before a first build: a criterion only a failing test
                    // could prove goes to the owner, not through builds.
                    if back.is_none()
                        && let Some(row) =
                            crate::proofkinds::hold_unprovable(ait, repo, id, &ait.show(id)?)?
                    {
                        return Ok(Err(row));
                    }
                    Ok(Ok(back))
                })();
                let back = match pre {
                    Ok(Ok(back)) => back,
                    Ok(Err(row)) => {
                        rows.push(row);
                        taken.push(id.to_string());
                        continue;
                    }
                    Err(e) => {
                        rows.push(crate::isolate::on_issue(repo, "build-start", id, &e)?);
                        taken.push(id.to_string());
                        continue;
                    }
                };
                let mut r = match try_launch(id, li, back.as_ref(), &mut rows) {
                    Ok(Some(r)) => r,
                    Ok(None) => break 'lanes,
                    Err(e) => {
                        rows.push(crate::isolate::on_issue(repo, "build-start", id, &e)?);
                        taken.push(id.to_string());
                        continue;
                    }
                };
                crate::policy::record(repo, id, &ready, policy)?;
                if let Some(b) = &back {
                    r["state"] = json!("rework");
                    r["reason"] = json!(b.why);
                }
                rows.push(r);
                taken.push(id.to_string());
                busy += 1;
                if laned {
                    break 'lane;
                }
            }
        }
    }
    // Slots building left free plan the next approved idea or feature
    // (`ait next --frame`); never while ait refuses claims.
    if busy < workers && !wip_full {
        rows.extend(crate::frame::plan_idle(ait, repo, cfg, workers - busy)?);
    }
    if rows.is_empty() {
        rows.push(idle("no ready issue to build and nothing to frame"));
    }
    Ok(rows)
}

/// Reviews go to reviewers (S6), and milestones and releases are not built.
fn buildable(issue: &Value) -> bool {
    !matches!(
        issue["type"].as_str(),
        Some("review" | "milestone" | "release")
    )
}

fn idle(why: &str) -> Value {
    json!({"state": "idle", "reason": why})
}

/// A row of a job that started (it takes a worker slot).
fn started(r: &Value) -> bool {
    r["state"] == "started"
}
