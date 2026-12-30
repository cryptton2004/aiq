//! The Bridge and job views of `aiq serve` (design §13): every number is a
//! query over aiq.db, git or the project's own ait, computed here.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::git;
use rusqlite::params;
use serde_json::{Value, json};
use std::time::Instant;

use crate::measures::{DAY, HOUR, mins};

/// Whether aiq and the project's ait agree (the Bridge's link card).
pub fn link(repo: &Repo, cfg: &Config) -> Result<Value> {
    let t = Instant::now();
    let ait = Ait::new(repo, cfg)?;
    let version = ait.call(&["version"]);
    let ms = t.elapsed().as_millis();
    let c = db::open()?;
    let Ok(version) = version else {
        let last = db::kv_get(&c, &repo.project, "ait_last_ok")?;
        return Ok(json!({"project": repo.project, "state": "unreachable",
            "version": null, "latency_ms": ms, "last_ok": last, "mismatches": []}));
    };
    db::kv_set(&c, &repo.project, "ait_last_ok", &now_i64().to_string())?;
    Ok(
        json!({"project": repo.project, "state": "", "version": version["version"],
        "latency_ms": ms, "last_ok": now_i64(), "mismatches": mismatches(repo, cfg, &ait)?}),
    )
    .map(|mut v: Value| {
        let n = v["mismatches"].as_array().map_or(0, Vec::len);
        v["state"] = json!(if n == 0 { "in sync" } else { "mismatch" });
        v
    })
}

/// Where aiq's records and ait's disagree: a job running for an issue whose
/// claim is not that job's, an aiq claim with no job, an issue in review
/// with no task branch.
pub fn mismatches(repo: &Repo, cfg: &Config, ait: &Ait) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, issue, session FROM jobs WHERE project = ?1 AND kind = 'build'
             AND state IN ('starting', 'running')",
        )
        .db()?;
    let open: Vec<(i64, String, String)> = st
        .query_map(params![repo.project], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut out = Vec::new();
    let ov = crate::overview::get(ait)?;
    let all = ov["issues"].as_array().cloned().unwrap_or_default();
    for (job, id, session) in &open {
        // Every claimed issue is in the overview; one that is not has no claim.
        let claim = all
            .iter()
            .find(|i| i["id"] == id.as_str())
            .map_or(Value::Null, |i| i["claim"].clone());
        if !(claim["session"] == session.as_str() && claim["status"] == "live") {
            out.push(json!({"id": id, "kind": "job", "job": job,
                "text": format!("job {job} runs as {session}, but ait's claim is {} {}",
                    claim["session"].as_str().unwrap_or("none"),
                    claim["status"].as_str().unwrap_or(""))}));
        }
    }
    let prefix = format!("{}build-", cfg.get("session_prefix", "aiq-"));
    for i in all.iter().filter(|i| !i["claim"].is_null()) {
        let id = i["id"].as_str().unwrap_or("");
        let by = i["claim"]["session"].as_str().unwrap_or("");
        if by.starts_with(&prefix) && i["state"] == "ready" && !open.iter().any(|(_, o, _)| o == id)
        {
            out.push(json!({"id": id, "kind": "claim",
                "text": format!("claimed by {by}, but no aiq job runs for it")}));
        }
    }
    for (id, by, state) in crate::claims::orphans(ait, repo, cfg)? {
        out.push(json!({"id": id, "kind": "orphan",
            "text": format!("{state} for you, but still claimed by {by}, whose worker is gone")}));
    }
    // Every branch in one git call, not one call per issue in review
    // (the repair asks git again for the one it would send back).
    let review: Vec<&Value> = crate::overview::issues(&ov, "in_review")
        .filter(|i| i["type"] != "review")
        .collect();
    let heads = if review.is_empty() {
        String::new()
    } else {
        let refs = ["for-each-ref", "--format=%(refname)", "refs/heads"];
        git::ok(&repo.root, &refs)?
    };
    for i in review {
        let id = i["id"].as_str().unwrap_or("");
        let branch = crate::reconcile::task_branch(cfg, id);
        let head = format!("refs/heads/{branch}");
        if !heads.lines().any(|l| l.trim() == head) {
            out.push(json!({"id": id, "kind": "branch",
                "text": format!("in review, but {branch} is gone")}));
        }
    }
    Ok(out)
}

/// Goal measures (the targets the owner confirmed on the goal page) over
/// the last `window`, and over the window before it ("was").
/// `cur`: this window's numbers, which the Bridge has already.
fn goal_measures(repo: &Repo, cfg: &Config, window: i64, cur: &Value) -> Result<Vec<Value>> {
    use crate::measures::{idle_hours_between, lead_times_between};
    let now = cur["until_ms"].as_i64().unwrap_or_else(now_i64);
    let (from, prev) = (now - window, now - 2 * window);
    let was = crate::measures::numbers_between(repo, cfg, prev, from)?;
    let p = repo.project.as_str();
    let p90 = |mut v: Vec<i64>| {
        v.sort_unstable();
        (!v.is_empty()).then(|| v[(v.len() * 9 / 10).min(v.len() - 1)])
    };
    let lc = p90(lead_times_between(p, from, now)?);
    let lc_was = p90(lead_times_between(p, prev, from)?);
    // Your answers per 10 publishes, as on the Measures page.
    let answers = |a: i64, b: i64, n: &Value| -> Result<String> {
        let owner = crate::measures::owner_answers(p, a, b)?.len();
        let pubs = n["published"].as_i64().unwrap_or(0);
        Ok(if pubs > 0 {
            format!("{:.1}", owner as f64 * 10.0 / pubs as f64)
        } else {
            "-".into()
        })
    };
    let idle = idle_hours_between(p, from, now)?.idle_ready_pct();
    let idle_was = idle_hours_between(p, prev, from)?.idle_ready_pct();
    let share = |v: Option<f64>| v.map_or("-".to_string(), |x| format!("{x:.0}%"));
    // The goal: 30% fewer new tokens per publish than before aiq (the
    // newest `tokens_m` week of the baseline setting).
    let before = crate::weekly::baseline(&cfg.get("baseline", ""))
        .unwrap_or_default()
        .into_iter()
        .filter(|b| b.0 == "tokens_m")
        .max_by_key(|b| b.1)
        .map(|b| b.2 * 1e6);
    let new_now = cur["new_tokens_per_publish"].as_f64();
    let pct = |v: &Value| v.as_f64().map_or("-".to_string(), |x| format!("{x:.0}%"));
    let status = |ok: Option<bool>| match ok {
        Some(true) => ("On target", "ok"),
        Some(false) => ("Off target", "bad"),
        None => ("No data yet", "plain"),
    };
    let m = |name: &str, now: String, target: &str, ok: Option<bool>, was: String| -> Value {
        let (s, t) = status(ok);
        json!({"name": name, "now": now, "target": target, "status": s, "tone": t, "was": was})
    };
    let lead = cur["lead_ms"].as_i64();
    Ok(vec![
        m(
            "First build to main, median",
            lead.map_or("-".into(), mins),
            "2 h or less",
            lead.map(|l| l <= 2 * HOUR),
            was["lead_ms"].as_i64().map_or("-".into(), mins),
        ),
        m(
            "First build to main, slowest 10%",
            lc.map_or("-".into(), mins),
            "8 h or less",
            lc.map(|l| l <= 8 * HOUR),
            lc_was.map_or("-".into(), mins),
        ),
        m(
            "Your answers per 10 publishes",
            answers(from, now, cur)?,
            "1 or fewer",
            None,
            answers(prev, from, &was)?,
        ),
        m(
            "New tokens per publish",
            cur["new_tokens_per_publish"]
                .as_f64()
                .map_or("-".into(), |t| format!("{:.2}M", t / 1e6)),
            &before.map_or(
                "30% fewer than before aiq (set baseline tokens_m)".into(),
                |b| format!("{:.2}M or less (30% under before aiq)", b * 0.7 / 1e6),
            ),
            new_now.zip(before).map(|(a, b)| a <= b * 0.7),
            was["new_tokens_per_publish"]
                .as_f64()
                .map_or("-".into(), |t| format!("{:.2}M", t / 1e6)),
        ),
        m(
            "Money per publish",
            crate::money::per_publish(cur),
            "falling",
            None,
            crate::money::per_publish(&was),
        ),
        m(
            "Escape rate",
            pct(&cur["escape_rate"]),
            "under 10%",
            cur["escape_rate"].as_f64().map(|v| v < 10.0),
            pct(&was["escape_rate"]),
        ),
        m(
            "Redo rate",
            pct(&cur["redo_rate"]),
            "15% or less",
            cur["redo_rate"].as_f64().map(|v| v <= 15.0),
            pct(&was["redo_rate"]),
        ),
        m(
            "Reviewer reject rate",
            pct(&cur["review_reject_rate"]),
            "watch",
            None,
            pct(&was["review_reject_rate"]),
        ),
        m(
            "Idle slots with work ready",
            share(idle),
            "10% or less of scheduled slot-hours",
            idle.map(|v| v <= 10.0),
            share(idle_was),
        ),
    ])
}

/// The Ship train tile: what the integrator does now.
fn ship_train(p: &str) -> Result<(String, String)> {
    let c = db::open()?;
    let gate: Option<(i64, String)> = c
        .query_row(
            "SELECT started, data FROM jobs WHERE project = ?1 AND kind = 'gate' AND state = 'running'
             ORDER BY id DESC LIMIT 1",
            params![p],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let Some((started, data)) = gate else {
        return Ok(("Idle".into(), "no gate running".into()));
    };
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    let members: Vec<&str> = d["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let med = crate::measures::gates(p, now_i64() - 7 * DAY)?["median_seconds"].as_i64();
    let eta = med.map_or(String::new(), |s| {
        format!(", ETA {}", mins((started + s * 1000 - now_i64()).max(0)))
    });
    Ok((
        "Gating".into(),
        format!(
            "{} since {} min{eta}",
            members.join(", "),
            (now_i64() - started) / 60_000
        ),
    ))
}

pub fn bridge(repo: &Repo, cfg: &Config, r: &str) -> Result<Value> {
    let mut b = bridge_core(repo, cfg, r)?;
    merge(&mut b, &bridge_ait(repo, cfg)?);
    Ok(b)
}

/// The parts of `bridge_ait` put into the quick part, as the page does.
pub fn merge(b: &mut Value, a: &Value) {
    if let Some(tiles) = b["tiles"].as_array_mut() {
        for t in tiles.iter_mut() {
            if let Some(n) = a["tiles"]
                .as_array()
                .and_then(|x| x.iter().find(|n| n["label"] == t["label"]))
            {
                *t = n.clone();
            } else if t["label"] == "Builders" && a["idle"].is_string() {
                t["note"] = a["idle"].clone();
            }
        }
    }
    if let (Some(l), Some(q)) = (b["lanes"].as_array_mut(), a["queued"].as_array()) {
        for x in q {
            if !l.iter().any(|y| y["issue"] == x["issue"]) {
                l.push(x.clone());
            }
        }
    }
    for k in ["links", "stalled", "idle", "waits"] {
        b[k] = a[k].clone();
    }
}

/// The Bridge's slow part, everything that asks ait (or git status):
/// Needs you and Gate tiles, queued lanes, the link card, stall lines.
pub fn bridge_ait(repo: &Repo, cfg: &Config) -> Result<Value> {
    let ait = Ait::new(repo, cfg)?;
    let waits = crate::views_waits::waits(repo, cfg)?;
    let witems = waits["items"].as_array().cloned().unwrap_or_default();
    let kinds = |k: &str| witems.iter().filter(|i| i["kind"] == k).count();
    let ov = crate::overview::get(&ait)?;
    // The owner's delegations first (they start first), then ait's queue.
    let delegated = crate::delegate::queue(repo)?;
    let queued: Vec<Value> = delegated
        .iter()
        .map(|e| {
            json!({"job": null, "kind": "delegated", "issue": e["issue"], "title": "delegated by you",
            "state": "queued", "elapsed": "queued", "elapsed_ms": 0, "limit_ms": 1})
        })
        .chain(ov["next"].as_array().into_iter().flatten().take(4).map(|q| {
            json!({"job": null, "kind": "queued", "issue": q["id"], "title": q["title"],
            "state": "queued", "elapsed": "ready", "elapsed_ms": 0, "limit_ms": 1})
        }))
        .collect();
    let wip = wip_warning(cfg, &ov)?;
    let (train, _) = ship_train(&repo.project)?;
    let resources = cfg.get("gate_resources", "");
    let tile = |label: &str, value: String, note: String, tone: &str| json!({"label": label, "value": value, "note": note, "tone": tone});
    let tiles = vec![
        tile(
            "Needs you",
            witems.len().to_string(),
            format!(
                "{} blocked on you, {} protected path, {} idea, {} other",
                kinds("Blocked on you"),
                kinds("Protected path"),
                kinds("Idea to promote"),
                witems.len()
                    - kinds("Blocked on you")
                    - kinds("Protected path")
                    - kinds("Idea to promote")
            ),
            if witems.is_empty() { "ok" } else { "warn" },
        ),
        tile(
            "Gate",
            if train == "Gating" {
                "busy".into()
            } else {
                "free".into()
            },
            format!(
                "{}{} in review",
                if resources.is_empty() {
                    String::new()
                } else {
                    format!("{resources}; ")
                },
                ov["counts"]["in_review"].as_u64().unwrap_or(0)
            ),
            "plain",
        ),
    ];
    Ok(
        json!({"project": repo.project, "tiles": tiles, "queued": queued,
        "links": [link(repo, cfg)?], "stalled": crate::stalls::lines(repo, cfg),
        "idle": crate::stalls::idle(repo, cfg).ok().flatten(), "waits": witems.len(),
        "delegated": delegated.len(), "wip_warning": wip}),
    )
}

/// ait's `wip.in_progress` is a ceiling aiq reports, not a second throttle:
/// a warning while this project's `workers` is above it.
pub fn wip_warning(cfg: &Config, ov: &Value) -> Result<Option<String>> {
    let workers = cfg.num("workers")?;
    Ok(ov["wip"]["in_progress"]["limit"]
        .as_u64()
        .filter(|limit| workers > *limit)
        .map(|limit| {
            format!(
                "workers is {workers} but ait's wip.in_progress is {limit}: only {limit} job(s) can hold a claim. \
                 Raise wip.in_progress in ait's config to at least {workers}."
            )
        }))
}

/// The Bridge's quick part: aiq.db and git only. The tiles and lists that
/// need ait come from `bridge_ait` (`loading` until then).
pub fn bridge_core(repo: &Repo, cfg: &Config, r: &str) -> Result<Value> {
    let p = repo.project.as_str();
    let now = now_i64();
    let mut wide = now - crate::views_charts::range(p, r, now)?.0;
    let main = crate::publish::main_sha(repo, cfg)?;
    let main_subject = git::subject(&repo.root, &main).unwrap_or_default();
    let run = crate::status::heartbeat(cfg)?;
    let paused = crate::peak::paused(repo)?;
    let red = crate::mainred::current(repo)?;
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, kind, issue, started, data, state FROM jobs WHERE project = ?1
             AND state IN ('starting', 'running', 'paused') ORDER BY started",
        )
        .db()?;
    let lanes: Vec<Value> = st
        .query_map(params![p], |r| {
            let data: String = r.get(4)?;
            let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            let started: i64 = r.get(3)?;
            Ok(
                json!({"job": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?,
                "issue": r.get::<_, Option<String>>(2)?, "state": r.get::<_, String>(5)?,
                "engine": d["engine"], "model": d["model"], "lane": d["lane"],
                "elapsed": mins(now - started), "elapsed_ms": now - started,
                "limit_ms": d["timeout_min"].as_i64().unwrap_or(150) * 60_000}),
            )
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let cap = crate::project::capacity::of_cfg(repo, cfg)?;
    let workers = cap.slots;
    let builds = lanes
        .iter()
        .filter(|l| l["kind"] == "build" && l["state"] != "paused")
        .count();
    let breaker = crate::breaker::open(repo, cfg)?;
    let last_open = log(p, 0, "AND kind = 'breaker' AND to_state = 'open'", 1)?;
    let (jobs24, pubs24) = crate::breaker::ceremony(&c, p, now - DAY)?;
    let ceremony_max = cfg.num("ceremony_max")?;
    let ratio = jobs24 as f64 / pubs24.max(1) as f64;
    let (train, train_note) = ship_train(p)?;
    let tile = |label: &str, value: String, note: String, tone: &str| json!({"label": label, "value": value, "note": note, "tone": tone});
    let tiles = vec![
        json!({"label": "Needs you", "value": "", "note": "", "tone": "plain", "loading": true}),
        tile(
            "Builders",
            format!("{builds} / {workers}"),
            cap.limit_text()
                .unwrap_or_else(|| format!("{} jobs of every kind", lanes.len())),
            "blue",
        ),
        tile(
            "Breaker",
            if breaker.is_some() {
                "Open".into()
            } else {
                "Closed".into()
            },
            breaker.clone().unwrap_or_else(|| {
                last_open.first().map_or("never opened".to_string(), |e| {
                    format!(
                        "last opened {}",
                        crate::output::line(e["text"].as_str().unwrap_or(""), 60)
                    )
                })
            }),
            if breaker.is_some() { "bad" } else { "ok" },
        ),
        crate::aiq_errors::tile(p, now)?,
        tile("Ship train", train, train_note, "idea"),
        tile(
            "Main",
            if red.is_none() {
                "Green".into()
            } else {
                "Red".into()
            },
            format!(
                "{} {}",
                main.chars().take(8).collect::<String>(),
                crate::output::line(&main_subject, 40)
            ),
            if red.is_none() { "ok" } else { "bad" },
        ),
        json!({"label": "Gate", "value": "", "note": "", "tone": "plain", "loading": true}),
        {
            let (value, note, tone) = crate::installed::machines_tile(&run);
            tile("Machines", value, note, tone)
        },
        tile(
            "Ceremony",
            format!("{jobs24} wasted"),
            format!(
                "jobs on tickets refused again for the same cause, 24 h; limit {ceremony_max} per publish"
            ),
            if ratio > ceremony_max as f64 {
                "bad"
            } else {
                "plain"
            },
        ),
    ];
    let day = now - DAY;
    let n24 = crate::measures::numbers_between(repo, cfg, day, now)?;
    let slots = crate::measures::idle_hours(p, day)?;
    let last24 = json!({"money": n24["money"], "money_complete": n24["money_complete"], "money_per_publish": n24["money_per_publish"], "shipped": n24["published"], "median": n24["lead_ms"].as_i64().map(mins),
        "redone": n24["redone"], "jobs": n24["jobs"],
        "idle_ready_h": (slots.idle_ready * 10.0).round() / 10.0, "idle_none_h": (slots.idle_none * 10.0).round() / 10.0,
        "split": crate::measures::time_split(p, day)?});
    // The measures window is 7 days or longer, or all time. Its numbers are
    // computed once, and are the 7-day numbers too when it is 7 days.
    if r != "all" {
        wide = wide.max(7 * DAY);
    }
    let nw = crate::measures::numbers_between(repo, cfg, now - wide, now)?;
    let n7 = if wide == 7 * DAY {
        nw.clone()
    } else {
        crate::measures::numbers_between(repo, cfg, now - 7 * DAY, now)?
    };
    let plan =
        db::kv_get(&c, "*", "plan_usage")?.and_then(|v| serde_json::from_str::<Value>(&v).ok());
    Ok(
        json!({"project": p, "range": r, "tiles": tiles, "links": [], "waits": null,
        "measures": goal_measures(repo, cfg, wide, &nw)?, "measures_days": wide / DAY,
        "owner_touches": crate::touches::bridge(p, now - wide, now, nw["published"].as_i64().unwrap_or(0))?,
        "lanes": lanes, "charts": crate::views_charts::charts(repo, cfg, r, now)?, "last24": last24, "dora": n7["dora"],
        "log": log(p, 0, "", 60)?, "peak": cfg.values.get("peak_hours"), "settings_changed": crate::settings_view::changed(cfg), "paused": paused,
        "stalled": [], "idle": null, "plan_usage": plan,
        "breaker": breaker, "workers": workers}),
    )
}

/// Events, newest first.
pub fn log(project: &str, since: i64, filter: &str, limit: i64) -> Result<Vec<Value>> {
    let c = db::open()?;
    let sql = format!(
        "SELECT at_ms, issue, kind, to_state, data FROM events WHERE project = ?1 AND at_ms >= ?2 {filter}
         ORDER BY seq DESC LIMIT {limit}"
    );
    let mut st = c.prepare(&sql).db()?;
    st.query_map(params![project, since], |r| {
        let data: String = r.get(4)?;
        let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let issue: Option<String> = r.get(1)?;
        let kind: String = r.get(2)?;
        let to: String = r.get(3)?;
        let why = d["reason"]
            .as_str()
            .or(d["setting"].as_str())
            .map(|w| format!(": {}", crate::output::line(w, 140)))
            .unwrap_or_default();
        Ok(json!({"at_ms": r.get::<_, i64>(0)?, "issue": issue, "kind": kind, "to": to,
            "text": format!("{} {kind} {to}{why}", issue.clone().unwrap_or_default()).trim().to_string()}))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// One job: its record, tokens, and a digest of its log made here, in code
/// (tool calls by name, the last assistant text); never the raw log.
pub fn job(repo: &Repo, id: i64) -> Result<Value> {
    let c = db::open()?;
    let row = c
        .query_row(
            "SELECT kind, issue, state, started, ended, attempt, code, tokens_in, tokens_out, session, data
             FROM jobs WHERE project = ?1 AND id = ?2",
            params![repo.project, id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, String>(10)?,
                ))
            },
        )
        .db()?;
    let (kind, issue, state, started, ended, attempt, code, tin, tout, session, data) = row;
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    let digest = if d["digest"].is_object() {
        d["digest"].clone()
    } else {
        crate::digest::of_log(std::path::Path::new(d["log"].as_str().unwrap_or("")))
    };
    let end = ended.unwrap_or_else(now_i64);
    let cost = crate::costs::run_cost(repo, id, started)?;
    Ok(
        json!({"job": id, "kind": kind, "issue": issue, "state": state, "attempt": attempt,
        "code": code, "tokens_in": tin, "tokens_out": tout, "session": session,
        "engine": d["engine"], "model": crate::costs::ran_model(&d), "elapsed": mins(end - started),
        "engine_session": d["engine_session"], "reason": d["why"], "log": d["log"],
        "limits": {"tokens_max": d["ceiling"], "read_before": d["ceiling_from"], "stuck_tokens": d["stuck_tokens"]},
        "boot_tokens": d["boot_tokens"], "digest": digest, "dir": d["dir"],
        "cost_usd": digest["result"]["cost_usd"], "run_cost_usd": cost.known,
        "run_cost_complete": cost.complete, "run_cost_from": cost.source.map(crate::money::Source::word), "subagent_tokens_in": d["engine_result"]["subagent_tokens"]["in"],
        "steps": crate::digest::steps(std::path::Path::new(d["log"].as_str().unwrap_or("")), 400),
        "stoppable": kind == "build" && (state == "running" || state == "starting")}),
    )
}
