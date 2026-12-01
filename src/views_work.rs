//! The Waits on me, Work and Project settings views of `aiq serve`, and its
//! actions (design §13, §15). Each action takes the same code path as its
//! command, and each one is an event.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::views::log;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

/// The session the owner's dashboard answers write as.
const OWNER: &str = "owner";

fn opt(label: &str, act: &str, rec: bool) -> Value {
    json!({"label": label, "do": act, "recommended": rec})
}

fn age(iso: &Value) -> Value {
    json!(iso.as_str().unwrap_or(""))
}

/// The decisions that are the owner's, each with what is asked, what
/// changes, why it is theirs, the buttons that answer it and the command.
pub fn waits(repo: &Repo, cfg: &Config) -> Result<Value> {
    let ait = Ait::new(repo, cfg)?;
    let ov = crate::overview::get(&ait)?;
    let mut items = Vec::new();
    for i in crate::overview::issues(&ov, "blocked").chain(crate::overview::issues(&ov, "decision"))
    {
        let id = i["id"].as_str().unwrap_or("");
        let reason = i["reason"].as_str().unwrap_or("");
        if i["state"] == "blocked" && !reason.trim_end().ends_with("wake: owner") {
            continue;
        }
        let ask = reason.trim_end().trim_end_matches("wake: owner").trim();
        let ask = if ask.is_empty() {
            format!("{} needs a decision", id)
        } else {
            ask.to_string()
        };
        // A red gate's refusal can be the gate's own fault: gate it again on
        // the same branch, with no rebuild.
        if ask.starts_with("finish refused [gate-red]") {
            items.push(json!({"kind": "Blocked on you", "tone": "warn", "id": id,
                "title": i["title"], "since": age(&i["updated_at"]),
                "ask": ask,
                "change": "Gate it again: it goes back to review on the branch it has and the next tick gates it, with no rebuild. Answer: your note goes on the issue and it is built again.",
                "why": "The gate was red twice. If the red was not this change's fault (the gate or its tools were broken at the time), gating it again is enough.",
                "options": [opt("Gate it again", "regate", true), opt("Answer", "answer", false), opt("Drop it", "drop", false)],
                "cmd": format!("aiq regate {id}")}));
            continue;
        }
        items.push(json!({"kind": "Blocked on you", "tone": "warn", "id": id,
            "title": i["title"], "since": age(&i["updated_at"]),
            "ask": ask,
            "change": "Your answer goes on the issue as a note and it is ready again: the builder resumes in its own session with it.",
            "why": "No criterion settles it, so aiq does not guess: product decisions and repeated failures are yours.",
            "options": [opt("Answer", "answer", true), opt("Drop it", "drop", false)],
            "cmd": format!("ait note {id} \"answer: ...\"")}));
    }
    for i in crate::overview::issues(&ov, "in_review") {
        let id = i["id"].as_str().unwrap_or("");
        if let Some(h) = crate::overview::protected_hold(i) {
            items.push(json!({"kind": "Protected path", "tone": "bad", "id": id,
                "title": i["title"], "since": age(&i["updated_at"]),
                "ask": format!("Land {id} although it changes a protected path?"),
                "change": h,
                "why": "The gate and aiq's own config are the referee: workers may propose changes to them but never ship them alone.",
                "options": [opt("Land it", "allow", false), opt("Send it back", "refuse", true)],
                "cmd": format!("git diff {}...{}", cfg.main_branch, crate::reconcile::task_branch(cfg, id))}));
        }
    }
    if cfg.get("auto_promote", "off") != "on" {
        let ideas =
            crate::overview::issues(&ov, "idea").chain(crate::overview::issues(&ov, "planned"));
        for i in ideas.take(30) {
            let id = i["id"].as_str().unwrap_or("");
            if let Some(why) = crate::overview::unpromoted(cfg, i) {
                items.push(json!({"kind": "Idea to promote", "tone": "idea", "id": id,
                    "title": i["title"], "since": age(&i["created_at"]),
                    "ask": format!("Promote \"{}\"?", i["title"].as_str().unwrap_or(id)),
                    "change": "It becomes work aiq frames and builds at its priority.",
                    "why": format!("{why}. Turn on automatic promotion in Project settings to skip this."),
                    "options": [opt("Promote it", "promote", false), opt("Drop it", "drop", false)],
                    "cmd": format!("ait state {id} planned")}));
            }
        }
    }
    // Held publishes: the owner's checkout has the paths in the way.
    let status = crate::status::status(repo, cfg, false)?.json;
    for q in status["queue"].as_array().into_iter().flatten() {
        if q["state"] != "held" {
            continue;
        }
        let paths: Vec<&str> = q["paths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        items.push(json!({"kind": "Held publish", "tone": "warn", "id": q["sha"].as_str().unwrap_or("").chars().take(10).collect::<String>(),
            "title": q["subject"], "since": "",
            "ask": format!("Commit or put away your changes to {} so this publish can land?",
                if paths.is_empty() { q["reason"].as_str().unwrap_or("your checkout").to_string() } else { paths.join(", ") }),
            "change": "It publishes by itself on the next tick once those paths are clean. Nothing of yours is touched.",
            "why": "Your checkout has uncommitted changes on files this publish changes; aiq never overwrites them.",
            "options": [{"label": "Take it out of the queue", "do": "unqueue", "recommended": false},
                {"label": "Open Ship", "link": "#page/ship"}], "cmd": "git status"}));
    }
    // Open questions a worker left on a ready issue.
    for i in crate::overview::issues(&ov, "ready")
        .filter(|i| i["type"] != "review")
        .take(30)
    {
        let id = i["id"].as_str().unwrap_or("");
        if let Some(q) = crate::overview::open_question(i) {
            items.push(
                json!({"kind": "Open question", "tone": "blue", "id": id, "title": i["title"],
                "since": age(&i["updated_at"]),
                "ask": q.trim_start_matches("question:").trim(),
                "change": "Your answer goes on the issue; the next build reads it in its brief.",
                "why": "A worker asked it and only you can answer; it builds once answered.",
                "options": [opt("Answer", "answer", true), opt("Drop it", "drop", false)],
                "cmd": format!("ait note {id} \"answer: ...\"")}),
            );
        }
    }
    // The breaker (design §14.3): a fix for main red starts by itself;
    // any other cause is the owner's to look at, and to close.
    if let Some(why) = crate::breaker::open(repo, cfg)?.filter(|w| !w.starts_with("main is red")) {
        items.push(json!({"kind": "Breaker open", "tone": "bad", "id": "", "title": "",
            "since": "", "ask": why,
            "change": "Close it and new builds start again as slots free; it also closes by itself when the cause clears.",
            "why": "aiq stopped new builds because the factory is spending without shipping; only you decide it is safe to go on.",
            "options": [opt("Close the breaker", "resume", false)],
            "cmd": "aiq resume"}));
    }
    for m in missed(repo, cfg)? {
        items.push(m);
    }
    items.extend(transcript_sample(repo)?);
    for (kind, m) in crate::canary::standing(repo)? {
        items.push(json!({"kind": if kind == "canary" { "Gate canary" } else { "Start-up cost" },
            "tone": "bad", "id": "", "title": "", "since": "", "ask": m,
            "change": "Nothing changes until you fix what it names; the alarm clears on the next good run.",
            "why": "The referee itself looks wrong, and only you change the referee.",
            "options": [{"label": "Open the referee settings", "link": "#settings"}], "cmd": "aiq status"}));
    }
    let answered = log(
        &repo.project,
        now_i64() - 24 * 3_600_000,
        "AND kind = 'owner'",
        50,
    )?;
    Ok(
        json!({"project": repo.project, "items": items, "answered": answered,
        "pause_at": cfg.number("needs_you_max", 5)?}),
    )
}

/// Scheduled work that did not happen (design §14.6): a retrospective
/// overdue by more than a day, a budget-paused job that never resumed.
fn missed(repo: &Repo, cfg: &Config) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let c = db::open()?;
    let now = now_i64();
    const DAY: i64 = 24 * 3_600_000;
    if crate::dispatch::enabled(cfg)
        && cfg.number("retro_every", 20)? > 0
        && let Some(last) =
            db::kv_get(&c, &repo.project, "retro_last")?.and_then(|v| v.parse::<i64>().ok())
        && now - last > 8 * DAY
    {
        out.push(json!({"kind": "Missed run", "tone": "bad", "id": "", "title": "", "since": "",
            "ask": format!("The weekly retrospective last ran {} days ago. Is aiq run ticking, and outside peak hours?", (now - last) / DAY),
            "change": "Nothing changes by itself; the next tick starts it when it may.",
            "why": "A scheduled job that silently stops is a failure, not a quiet week.",
            "options": [{"label": "Open the Bridge", "link": "#bridge"}], "cmd": "aiq status"}));
    }
    let mut st = c
        .prepare(
            "SELECT id, issue, json_extract(data, '$.resume_after') FROM jobs WHERE project = ?1
             AND state = 'paused'",
        )
        .db()?;
    let stuck: Vec<(i64, Option<String>, Option<i64>)> = st
        .query_map(params![repo.project], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    for (job, issue, after) in stuck {
        if after.is_some_and(|a| now - a > 2 * 3_600_000) {
            out.push(json!({"kind": "Missed run", "tone": "bad", "id": issue.unwrap_or_default(), "title": "", "since": "",
                "ask": format!("Job {job} was paused at its token budget and has not resumed for over 2 hours."),
                "change": "It resumes on the next tick that may start a worker.",
                "why": "A budget pause is meant to resume; one that does not is stuck.",
                "options": [{"label": "Open the job", "job": job}], "cmd": format!("aiq log {job}")}));
        }
    }
    Ok(out)
}

/// The week's transcript sample (design §16 item 10): three worker jobs a
/// week for the owner to read, picked by number, not by a model. The picks
/// are kept for the whole week (key `sample_week`), so jobs that finish
/// later never replace them: once the three are read, nothing more shows
/// until the next week. A week with fewer than three finished jobs so far is
/// topped up as more finish, up to three.
fn transcript_sample(repo: &Repo) -> Result<Vec<Value>> {
    let now = now_i64();
    const WEEK: i64 = 7 * 24 * 3_600_000;
    let week = now / WEEK;
    let c = db::open()?;
    let mut picks: Vec<i64> = db::kv_get(&c, &repo.project, "sample_week")?
        .and_then(|v| {
            let (w, ids) = v.split_once(':')?;
            (w.parse::<i64>().ok()? == week)
                .then(|| ids.split(',').filter_map(|i| i.parse().ok()).collect())
        })
        .unwrap_or_default();
    if picks.len() < 3 {
        let mut st = c
            .prepare(
                "SELECT id FROM jobs WHERE project = ?1 AND kind != 'gate'
                 AND state IN ('exited', 'ok', 'failed') AND started >= ?2 ORDER BY id",
            )
            .db()?;
        let mut more: Vec<i64> = st
            .query_map(params![repo.project, now - WEEK], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        more.retain(|id| !picks.contains(id));
        more.sort_by_key(|id| (id.wrapping_mul(2_654_435_761) ^ week).rem_euclid(1_000_003));
        let before = picks.len();
        picks.extend(more.into_iter().take(3 - before));
        if picks.len() > before {
            let ids: Vec<String> = picks.iter().map(i64::to_string).collect();
            db::kv_set(
                &c,
                &repo.project,
                "sample_week",
                &format!("{week}:{}", ids.join(",")),
            )?;
        }
    }
    let mut out = Vec::new();
    for id in picks {
        if db::kv_get(&c, &repo.project, &format!("sample_read:{id}"))?.is_some() {
            continue;
        }
        let Some((k, i)) = c
            .query_row(
                "SELECT kind, issue FROM jobs WHERE project = ?1 AND id = ?2",
                params![repo.project, id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .db()?
        else {
            continue;
        };
        out.push(
            json!({"kind": "Transcript sample", "tone": "blue", "id": format!("job {id}"),
            "title": format!("{k} {}", i.unwrap_or_default()), "since": "",
            "ask": format!("Read job {id}'s transcript: every step the worker took."),
            "change": "Nothing changes; you see what workers really do, unfiltered by a model.",
            "why": "Three jobs a week, picked by number and kept all week, keep the digests honest.",
            "options": [{"label": "Open transcript", "job": id, "recommended": true},
                {"label": "Mark read", "do": "read", "recommended": false}],
            "cmd": format!("aiq log {id} --tail 200")}),
        );
    }
    Ok(out)
}

/// Open jobs by issue: (job, kind).
fn open_jobs(repo: &Repo) -> Result<Vec<(String, i64, String)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT issue, id, kind FROM jobs WHERE project = ?1
             AND state IN ('starting', 'running', 'paused') AND issue IS NOT NULL",
        )
        .db()?;
    st.query_map(params![repo.project], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// The column of ait's board an issue sits in, left to right.
fn board_column(state: &str) -> i64 {
    match state {
        "idea" | "planned" => 0,
        "ready" => 1,
        "blocked" | "decision" => 2,
        "running" => 3,
        "in_review" => 4,
        _ => 5,
    }
}

/// Every open issue, what a delegation would make aiq do with it, and the
/// recent jobs.
pub fn work(repo: &Repo, cfg: &Config) -> Result<Value> {
    let ait = Ait::new(repo, cfg)?;
    let open = open_jobs(repo)?;
    let list = ait.call(&[
        "list",
        "--state",
        "idea,planned,ready,blocked,decision,in_review",
        "--limit",
        "500",
    ])?;
    let mut issues = Vec::new();
    for i in list["issues"].as_array().into_iter().flatten() {
        let id = i["id"].as_str().unwrap_or("");
        let state = i["state"].as_str().unwrap_or("");
        let job = open.iter().find(|(o, _, _)| o == id);
        let will = match (job, state) {
            (Some((_, n, k)), _) => format!("already running: job {n}, {k}"),
            (None, "idea" | "planned") => "frame it into child issues".to_string(),
            (None, "ready") if i["claim"]["status"] == "live" => format!(
                "nothing: {} holds it",
                i["claim"]["session"].as_str().unwrap_or("someone")
            ),
            (None, "ready") => "build it (or ask you for criteria first)".to_string(),
            (None, "blocked" | "decision") => "show you its question first".to_string(),
            (None, "in_review") => "review and land it on the next tick".to_string(),
            _ => String::new(),
        };
        let mut chips: Vec<String> = Vec::new();
        if let Some(p) = i["priority"].as_i64() {
            chips.push(format!("P{p}"));
        }
        if let Some((_, n, k)) = job {
            chips.push(format!("{k}: job {n}"));
        }
        if i["claim"]["status"] == "live" {
            chips.push(format!(
                "held by {}",
                i["claim"]["session"].as_str().unwrap_or("someone")
            ));
        }
        let shown = if job.is_some() { "running" } else { state };
        issues.push(json!({"id": id, "title": i["title"], "state": shown, "chips": chips,
            "priority": i["priority"], "type": i["type"], "will": will, "group": board_column(shown),
            "job": job.map(|(_, n, _)| *n), "can_delegate": job.is_none() && state != "in_review"}));
    }
    // ait's board order: backlog, ready, waiting, in progress, in review;
    // within a column ait's own order (priority, rank, id), as listed.
    issues.sort_by_key(|i| i["group"].as_i64().unwrap_or(9));
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, kind, issue, state, started, ended FROM jobs WHERE project = ?1
             ORDER BY id DESC LIMIT 40",
        )
        .db()?;
    let jobs: Vec<Value> = st
        .query_map(params![repo.project], |r| {
            Ok(
                json!({"job": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?,
                "issue": r.get::<_, Option<String>>(2)?, "state": r.get::<_, String>(3)?,
                "started": r.get::<_, i64>(4)?, "ended": r.get::<_, Option<i64>>(5)?}),
            )
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(
        json!({"project": repo.project, "issues": issues, "jobs": jobs,
        "burst_max": cfg.number("burst_max", 10)?, "running": open.len(),
        "peak": cfg.values.get("peak_hours"), "paused": crate::peak::paused(repo)?}),
    )
}

/// What the owner may change here, the referee they may only read, and
/// the changes so far.
pub fn settings(repo: &Repo, cfg: &Config) -> Result<Value> {
    let c = db::open()?;
    let weight = crate::home::projects()?
        .into_iter()
        .find(|p| p.name == repo.project)
        .map(|p| p.weight);
    let lanes: Vec<Value> = cfg
        .values
        .iter()
        .filter(|(k, _)| k.starts_with("lane."))
        .map(|(k, v)| json!({"name": k.trim_start_matches("lane."), "value": v}))
        .collect();
    Ok(
        json!({"project": repo.project, "path": repo.root.to_string_lossy(), "weight": weight,
        "clean_room": crate::launch::clean_room(repo)?,
        "auto_promote": cfg.get("auto_promote", "off") == "on",
        "burst_max": cfg.number("burst_max", 10)?,
        "workers": cfg.number("workers", 2)?,
        "lanes": cfg.values.get("lanes"), "lane_list": lanes,
        "peak_hours": cfg.values.get("peak_hours"),
        "paused": crate::peak::paused(repo)?,
        "needs_you_max": cfg.number("needs_you_max", 5)?,
        "gate": cfg.values.get("gate"), "gate_timeout_minutes": cfg.number("gate_timeout_minutes", 30)?,
        "protected": crate::integrate::protected_globs(cfg, &repo.root),
        "protected_paths": cfg.values.get("protected_paths"), "baseline": cfg.values.get("baseline"),
        "canary": {"last": db::kv_get(&c, &repo.project, "canary_last")?,
            "alarm": db::kv_get(&c, &repo.project, "canary_alarm")?.filter(|a| !a.is_empty())},
        "goal": cfg.values.get("goal"),
        "overridden": crate::controls::overridden(repo)?,
        "config_file": cfg.file.as_ref().map(|f| f.to_string_lossy().to_string()),
        "changes": log(&repo.project, 0, "AND kind IN ('setting', 'owner', 'allow', 'link')", 30)?}),
    )
}

fn s<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body[key]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| AiqError::usage(format!("missing \"{key}\"")))
}

fn setting(repo: &Repo, key: &str, value: &str) -> Result<()> {
    let c = db::open()?;
    db::kv_set(&c, &repo.project, &format!("setting:{key}"), value)?;
    events::append(
        repo,
        None,
        "setting",
        value,
        json!({"setting": format!("{key} = {value}")}),
    )
}

fn owner(repo: &Repo, id: &str, to: &str, what: &str) -> Result<()> {
    events::append(repo, Some(id), "owner", to, json!({"reason": what}))
}

/// One dashboard action. The body is `{"do": <action>, ...}`.
pub fn act(repo: &Repo, cfg: &Config, body: &Value) -> Result<Value> {
    let ait = Ait::new(repo, cfg)?;
    let me = ait.as_session(OWNER);
    let on = body["on"] == true;
    match body["do"].as_str().unwrap_or("") {
        "delegate" => {
            let ids: Vec<String> = body["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            if ids.is_empty() {
                return Err(AiqError::usage("missing \"ids\""));
            }
            Ok(crate::delegate::cmd_delegate(repo, cfg, &ids, body["now"] == true)?.json)
        }
        "burst" => {
            let n = body["value"]
                .as_u64()
                .filter(|n| (1..=50).contains(n))
                .ok_or_else(|| AiqError::usage("burst takes a number from 1 to 50"))?;
            setting(repo, "burst_max", &n.to_string())?;
            Ok(json!({"burst_max": n}))
        }
        "auto_promote" => {
            setting(repo, "auto_promote", if on { "on" } else { "off" })?;
            Ok(json!({"auto_promote": on}))
        }
        "clean_room" => {
            Ok(crate::launch::cmd_clean_room(repo, Some(if on { "on" } else { "off" }))?.json)
        }
        "pause" => Ok(crate::peak::cmd_pause(repo, true, body["reason"].as_str())?.json),
        "resume" => Ok(crate::peak::cmd_pause(repo, false, None)?.json),
        "regate" => crate::regate::regate(repo, cfg, s(body, "id")?),
        "allow" => {
            let id = s(body, "id")?;
            let r = crate::project::cmd_allow(repo, cfg, id)?.json;
            owner(repo, id, "allowed", "landed past a protected path")?;
            Ok(r)
        }
        "answer" | "refuse" => {
            let id = s(body, "id")?;
            let text = s(body, "text")?;
            let refuse = body["do"] == "refuse";
            let note = if refuse {
                format!("owner: send back: {text}")
            } else {
                format!("answer: {text}")
            };
            // A worker that is gone may still hold it (a restart).
            crate::claims::free_for_owner(&ait, repo, cfg, id)?;
            me.note(id, &note)?;
            let state = ait.show(id)?["issue"]["state"].clone();
            if refuse || state == "blocked" || state == "decision" {
                me.call(&["state", id, "ready", "--reason", &note, "--force"])?;
            }
            owner(repo, id, if refuse { "refused" } else { "answered" }, text)?;
            Ok(json!({"issue": id, "state": "ready"}))
        }
        "promote" => {
            let id = s(body, "id")?;
            let show = ait.show(id)?;
            let to = if show["criteria"].as_array().is_some_and(|c| !c.is_empty())
                && show["issue"]["state"] == "planned"
            {
                "ready"
            } else {
                "planned"
            };
            me.call(&["state", id, to, "--reason", "promoted by the owner"])?;
            owner(repo, id, "promoted", &format!("promoted to {to}"))?;
            Ok(json!({"issue": id, "state": to}))
        }
        "drop" => {
            let id = s(body, "id")?;
            let why = body["text"].as_str().unwrap_or("dropped by the owner");
            me.call(&["state", id, "dropped", "--reason", why, "--force"])?;
            crate::claims::release_dropped(&ait, repo, cfg, id)?;
            owner(repo, id, "dropped", why)?;
            Ok(json!({"issue": id, "state": "dropped"}))
        }
        "fix_link" => fix_link(repo, cfg, &ait),
        "set" => crate::controls::set(repo, body),
        "stop" => crate::controls::stop(repo, body),
        "unqueue" => crate::controls::unqueue(repo, body),
        "push" => crate::controls::push(repo, cfg, body),
        "read" => {
            let job = s(body, "id")?.trim_start_matches("job ").to_string();
            let c = db::open()?;
            db::kv_set(&c, &repo.project, &format!("sample_read:{job}"), "1")?;
            events::append(
                repo,
                None,
                "owner",
                "read",
                json!({"reason": format!("read job {job}")}),
            )?;
            Ok(json!({"job": job, "read": true}))
        }
        "marker" => {
            let name = s(body, "text")?;
            let until = body["minutes"].as_i64().map(|m| now_i64() + m * 60_000);
            crate::telemetry::add_marker(repo, name, until)?;
            Ok(json!({"marker": name}))
        }
        other => Err(AiqError::usage(format!("unknown action '{other}'"))),
    }
}

/// The link card's "Delegate fix attempt": the mismatches aiq can repair
/// from what both sides say, repaired; the rest left for the owner.
fn fix_link(repo: &Repo, cfg: &Config, ait: &Ait) -> Result<Value> {
    let mut fixed = Vec::new();
    let mut left = Vec::new();
    for m in crate::views::mismatches(repo, cfg, ait)? {
        let id = m["id"].as_str().unwrap_or("");
        match m["kind"].as_str().unwrap_or("") {
            // An aiq claim nothing works under: give the issue back.
            "claim" => {
                ait.call(&["release", id, "--force"])?;
                fixed.push(json!({"id": id, "text": "released the claim no job held"}));
            }
            // Waiting for the owner, held by a worker that is gone.
            "orphan" => {
                crate::claims::free_for_owner(ait, repo, cfg, id)?;
                fixed.push(json!({"id": id, "text": "released the claim its gone worker left"}));
            }
            // In review with its branch gone: there is nothing to review.
            "branch" => {
                ait.call(&[
                    "state",
                    id,
                    "ready",
                    "--reason",
                    "its task branch is gone: build it again",
                    "--force",
                ])?;
                fixed.push(json!({"id": id, "text": "sent back to ready: its branch is gone"}));
            }
            _ => left.push(m.clone()),
        }
    }
    events::append(
        repo,
        None,
        "link",
        "fixed",
        json!({"reason": format!("{} fixed, {} left for the owner", fixed.len(), left.len())}),
    )?;
    Ok(json!({"fixed": fixed, "left": left}))
}
