//! The Waits on me view of `aiq serve` (design §13): the decisions that
//! are the owner's. Each item has a one-line headline, its details in
//! labelled parts (and a review's findings), what changes, why it is the
//! owner's, the buttons that answer it and the command; `ask` keeps the
//! full original text.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::views::log;
use crate::waits_text::{fact, with};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

fn opt(label: &str, act: &str, rec: bool) -> Value {
    json!({"label": label, "do": act, "recommended": rec})
}

fn age(iso: &Value) -> Value {
    json!(iso.as_str().unwrap_or(""))
}

/// A process aiq started, lost and could not stop for certain.
fn leftover((_, why): (i64, String)) -> Value {
    json!({"kind": "Leftover process", "tone": "bad", "id": "", "title": "", "since": "",
        "ask": why, "headline": "A process aiq lost still runs in a checkout",
        "facts": [fact("What happened", &why), fact("Next step",
            "End that process (Task Manager, or restart the PC); the work goes on by itself.")],
        "change": "Nothing starts in that checkout meanwhile, and nothing is charged.",
        "why": "aiq ends a process only when it is certain it is its own; here it is not.",
        "options": [{"label": "Open the Bridge", "link": "#bridge"}], "cmd": "aiq status"})
}

/// The decisions that are the owner's, each with what is asked, what
/// changes, why it is theirs, the buttons that answer it and the command.
pub fn waits(repo: &Repo, cfg: &Config) -> Result<Value> {
    // A tracker that is not answering is said from aiq's own record,
    // before (and instead of) asking it anything.
    if let Some(why) = crate::ait_backoff::active(&repo.project) {
        let item = json!({"kind": "Tracker not answering", "tone": "bad", "id": "", "title": "",
            "since": "", "ask": why, "headline": "This project's tracker is not answering",
            "facts": [fact("What happened", &why), fact("Next step",
                "Check which ait it runs (aiq project list) and that it answers; aiq asks it again by itself.")],
            "change": "Its passes are skipped until the wait is over; the item clears when the tracker answers.",
            "why": "aiq cannot tell why ait hangs: a wrong or old ait, or a locked tracker, is yours to fix.",
            "options": [{"label": "Open the Bridge", "link": "#bridge"}], "cmd": "aiq project list"});
        return Ok(
            json!({"project": repo.project, "items": [item], "answered": [],
            "decided": [], "suggest": [], "points": crate::points::view(repo)?,
            "triage": crate::triage::enabled(cfg), "pause_at": cfg.num("needs_you_max")?}),
        );
    }
    let ait = Ait::new(repo, cfg)?;
    let ov = crate::overview::get(&ait)?;
    let mut items: Vec<Value> = crate::lease::stuck(&repo.worktrees_dir(cfg))
        .into_iter()
        .map(leftover)
        .collect();
    for i in crate::overview::issues(&ov, "blocked").chain(crate::overview::issues(&ov, "decision"))
    {
        let id = i["id"].as_str().unwrap_or("");
        let reason = i["reason"].as_str().unwrap_or("");
        if let Some(why) = reason.strip_prefix(crate::faults::PARKED) {
            // aiq's own fault, never a question about the work.
            items.push(json!({"kind": "aiq fault", "tone": "bad", "id": id,
                "title": i["title"], "since": age(&i["updated_at"]), "ask": reason,
                "headline": format!("aiq stopped retrying {id} after a fault of its own"),
                "facts": [fact("What happened", why)],
                "change": "Try again: it goes back to ready and the next tick starts a fresh worker. Nothing is charged to the work.",
                "why": "aiq stopped retrying so a broken machine or setup does not burn tokens in a loop; only you can tell whether the cause is fixed.",
                "options": [opt("Try again", "retry", true)],
                "cmd": format!("ait state {id} ready --force --reason \"owner: try again\"")}));
            continue;
        }
        if i["state"] == "blocked" && !reason.trim_end().ends_with("wake: owner") {
            continue;
        }
        let ask = reason.trim_end().trim_end_matches("wake: owner").trim();
        let ask = if ask.is_empty() {
            format!("{} needs a decision", id)
        } else {
            ask.to_string()
        };
        let shape = crate::waits_text::blocked(repo, cfg, id, &ask)?;
        // A red gate's refusal can be the gate's own fault: gate it again on
        // the same branch, with no rebuild.
        if ask.starts_with("finish refused [gate-red]") {
            items.push(with(json!({"kind": "Blocked on you", "tone": "warn", "id": id,
                "title": i["title"], "since": age(&i["updated_at"]),
                "ask": ask,
                "change": "Gate it again: it goes back to review on the branch it has and the next tick gates it, with no rebuild. Answer: your note goes on the issue and it is built again.",
                "why": "The gate was red twice. If the red was not this change's fault (the gate or its tools were broken at the time), gating it again is enough.",
                "options": [opt("Gate it again", "regate", true), opt("Answer", "answer", false), opt("Drop it", "drop", false)],
                "cmd": format!("aiq regate {id}")}), shape));
            continue;
        }
        items.push(with(json!({"kind": "Blocked on you", "tone": "warn", "id": id,
            "title": i["title"], "since": age(&i["updated_at"]),
            "ask": ask,
            "change": "Your answer goes on the issue as a note and it is ready again: the builder resumes in its own session with it.",
            "why": "No criterion settles it, so aiq does not guess: product decisions and repeated failures are yours.",
            "options": [opt("Answer", "answer", true), opt("Drop it", "drop", false)],
            "cmd": format!("ait note {id} \"answer: ...\"")}), shape));
    }
    for i in crate::overview::issues(&ov, "in_review") {
        let id = i["id"].as_str().unwrap_or("");
        if let Some(h) = crate::overview::protected_hold(i) {
            // Listed only while integration would still hold it.
            let h = match crate::protected::standing(&ait, repo, cfg, id) {
                crate::protected::Standing::Allowed => continue,
                crate::protected::Standing::Held(now) => now,
                crate::protected::Standing::Unknown(why) => {
                    format!("{h} (aiq could not check it again: {why})")
                }
            };
            // Recommended from the change itself, or not at all.
            let (land, advice) = crate::protected::advice(repo, cfg, id)?;
            items.push(json!({"kind": "Protected path", "tone": "bad", "id": id,
                "title": i["title"], "since": age(&i["updated_at"]),
                "ask": format!("Land {id} although it changes a protected path?"),
                "headline": format!("Land {id}? It changes a protected path"),
                "facts": [fact("What it changes", &h), fact("aiq's advice", &advice)],
                "change": h,
                "advice": advice,
                "why": "The gate and aiq's own config are the referee: workers may propose changes to them but never ship them alone. Landing it approves this protected change as it is; a different one asks again.",
                "options": [opt("Land it", "allow", land == Some(true)), opt("Send it back", "refuse", false)],
                "cmd": format!("git diff {}...{}", cfg.main_branch, crate::reconcile::task_branch(cfg, id))}));
        }
    }
    if !cfg.on("auto_promote") {
        let ideas =
            crate::overview::issues(&ov, "idea").chain(crate::overview::issues(&ov, "planned"));
        for i in ideas.take(30) {
            let id = i["id"].as_str().unwrap_or("");
            if let Some(why) = crate::overview::unpromoted(cfg, i)
                && !crate::tooling::approved(repo, id)?
            {
                items.push(json!({"kind": "Idea to promote", "tone": "idea", "id": id,
                    "title": i["title"], "since": age(&i["created_at"]),
                    "ask": format!("Promote \"{}\"?", i["title"].as_str().unwrap_or(id)),
                    "headline": format!("Promote {id}, an idea an agent filed?"),
                    "facts": [fact("Idea", i["title"].as_str().unwrap_or(id))],
                    "change": "It becomes work aiq frames and builds at its priority.",
                    "why": format!("{why}. Turn on automatic promotion in Project settings to skip this."),
                    "options": [opt("Promote it", "promote", false), opt("Drop it", "drop", false)],
                    "cmd": format!("ait state {id} planned")}));
            }
        }
    }
    // Tooling work waits for the owner's go before it is built.
    let open: Vec<&Value> = ["ready", "planned", "idea"]
        .iter()
        .flat_map(|st| crate::overview::issues(&ov, st))
        .collect();
    for (id, _, at) in crate::tooling::waiting(repo)? {
        let Some(i) = open.iter().find(|i| i["id"] == id.as_str()) else {
            continue;
        };
        // Read again: a label or text changed since, or its parent got the go.
        let Some(why) = crate::tooling::waits(repo, cfg, &id, &ait.show(&id)?)? else {
            continue;
        };
        let why = why
            .trim_start_matches("tooling work waits for the owner's go (")
            .split("). NEXT:")
            .next()
            .unwrap_or("")
            .to_string();
        items.push(json!({"kind": "Tooling to approve", "tone": "idea", "id": id,
            "title": i["title"], "since": age(&i["created_at"]), "waiting_since_ms": at,
            "ask": format!("Build {id}, tooling work ({why})?"),
            "headline": format!("Build {id}? It is tooling work"),
            "facts": [fact("Why it waits", &why), fact("Issue", i["title"].as_str().unwrap_or(&id))],
            "change": "Build it: aiq plans and builds it like any issue; its change to protected paths still waits for your allow after its gate.",
            "why": "Work on the gate, its checks or aiq's config is built only on your go. If it is not specific to this project, ask for it as an aiq feature instead.",
            "options": [opt("Build it", "approve", false), opt("Drop it", "drop", false)],
            "cmd": format!("aiq approve {id}")}));
    }
    // Held publishes: the owner's checkout has the paths in the way.
    for q in &crate::status::queue_rows(repo, cfg)? {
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
            "headline": "A publish waits on your uncommitted changes",
            "facts": [fact("Commit", q["subject"].as_str().unwrap_or("")),
                fact("Files in the way", &if paths.is_empty() { q["reason"].as_str().unwrap_or("your checkout").to_string() } else { paths.join(", ") }),
                fact("Next step", "Commit or put away your changes to those files.")],
            "ask": format!("Commit or put away your changes to {} so this publish can land?",
                if paths.is_empty() { q["reason"].as_str().unwrap_or("your checkout").to_string() } else { paths.join(", ") }),
            "change": "It publishes by itself on the next tick once those paths are clean. Nothing of yours is touched.",
            "why": "Your checkout has uncommitted changes on files this publish changes; aiq never overwrites them.",
            "options": [{"label": "Take it out of the queue", "do": "unqueue", "recommended": false},
                {"label": "Open Ship", "link": "#page/ship"}], "cmd": "git status"}));
    }
    // Green gates that did not publish after their tries: parked.
    for (id, why) in crate::outcome::all_parked(&repo.project)? {
        items.push(json!({"kind": "Parked publish", "tone": "bad", "id": id, "title": "",
            "since": "",
            "headline": format!("{id} passed its gate but did not publish"),
            "facts": [fact("What happened", &why),
                fact("Next step", "Read the reason; once it is fixed, let aiq integrate it again.")],
            "ask": format!("Let aiq integrate {id} again?"),
            "change": "aiq prepares it again on the next tick and publishes it if it still holds; its tries start over.",
            "why": "aiq tried to publish it and failed each time; it stopped trying rather than loop.",
            "options": [opt("Integrate it again", "unpark", true)],
            "cmd": format!("aiq unpark {id}")}));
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
                "headline": format!("A worker asked you a question on {id}"),
                "facts": [fact("Question", q.trim_start_matches("question:"))],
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
            "headline": "New builds are stopped: the breaker is open",
            "facts": [fact("What happened", &why)],
            "change": "Close it and new builds start again as slots free; it also closes by itself when the cause clears.",
            "why": "aiq stopped new builds because the factory is spending without shipping; only you decide it is safe to go on.",
            "options": [opt("Close the breaker", "resume", false)],
            "cmd": "aiq resume"}));
    }
    if let Some(old) =
        crate::ait_pin::older_warning(repo, ait.words(), crate::ait::resolve(repo, cfg)?.1)
    {
        items.push(json!({"kind": "Old ait", "tone": "warn", "id": "", "title": "",
            "since": "", "ask": old, "headline": "This project runs an older ait than aiq ships",
            "facts": [fact("What happened", &old)],
            "change": "Nothing changes until you move it; aiq backs its tracker up before its first call by the new ait.",
            "why": "Which ait reads a project's tracker is yours to choose.",
            "options": [], "cmd": "aiq project list"}));
    }
    for (test, how) in crate::broken::listed(repo, cfg)? {
        let ask = format!("Test {test} fails most of this project's gates ({how}).");
        items.push(json!({"kind": "Broken test", "tone": "bad", "id": "", "title": test,
            "since": "", "ask": ask, "headline": format!("Test {test} fails most gates"),
            "facts": [fact("What happened", &ask), fact("Next step",
                "Fix the test in the project, or quarantine it in the gate.")],
            "change": "Changes are not charged for it and wait; the item clears once it fails fewer gates.",
            "why": "The test, not the changes, is broken, and the gate is yours.",
            "options": [], "cmd": "aiq status"}));
    }
    items.extend(crate::health::items(repo, cfg)?);
    items.extend(crate::skills::missing::items(repo, cfg)?);
    items.extend(crate::stack::items(repo)?);
    if let Some(a) = crate::stalls::idle_state(repo, cfg)?.and_then(|i| i.alarm) {
        items.push(json!({"kind": "Idle with ready work", "tone": "bad", "id": "", "title": "",
            "since": "", "ask": a,
            "headline": "Ready work is not starting",
            "facts": [fact("What happened", &a),
                fact("Next step", "Clear what it names; builds start on the next tick once it is gone.")],
            "change": "Nothing changes by itself while the reason stands; the item clears when a build starts.",
            "why": "aiq could not start ready work on its own for longer than idle_alarm_minutes.",
            "options": [{"label": "Open the Bridge", "link": "#bridge"}], "cmd": "aiq status"}));
    }
    for m in missed(repo, cfg)? {
        items.push(m);
    }
    items.extend(transcript_sample(repo)?);
    for (kind, m) in crate::canary::standing(repo)? {
        let shape = crate::waits_text::alarm(repo, kind, &m)?;
        let name = match kind {
            "canary" => "Gate canary",
            "config" => "Config unreadable",
            "gate" => "Gate environment",
            "flaky" => "Possibly flaky test",
            _ => "Start-up cost",
        };
        items.push(with(json!({"kind": name,
            "tone": "bad", "id": "", "title": "", "since": "", "ask": m,
            "change": "Nothing changes until you fix what it names; the alarm clears on the next good run.",
            "why": "The referee itself looks wrong, and only you change the referee.",
            "options": [{"label": "Open the referee settings", "link": "#settings"}], "cmd": "aiq status"}), shape));
        if kind == "account"
            && let Some(i) = items.last_mut()
        {
            i["kind"] = json!("Engine account");
            i["change"] = json!(
                "Nothing starts until the engine answers; then every job goes on, and none was charged."
            );
            i["why"] = json!("Only you can sign in or pay for the account.");
            i["options"] = json!([]);
        }
    }
    crate::triage_view::annotate(repo, &mut items)?;
    let answered = log(
        &repo.project,
        now_i64() - 24 * 3_600_000,
        "AND kind = 'owner'",
        50,
    )?;
    Ok(
        json!({"project": repo.project, "items": items, "answered": answered,
        "decided": crate::triage_view::decided(repo)?,
        "suggest": crate::triage_view::suggest(repo)?,
        "points": crate::points::view(repo)?,
        "triage": crate::triage::enabled(cfg),
        "pause_at": cfg.num("needs_you_max")?}),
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
        && cfg.num("retro_every")? > 0
        && let Some(last) =
            db::kv_get(&c, &repo.project, "retro_last")?.and_then(|v| v.parse::<i64>().ok())
        && now - last > 8 * DAY
    {
        out.push(json!({"kind": "Missed run", "tone": "bad", "id": "", "title": "", "since": "",
            "ask": format!("The weekly retrospective last ran {} days ago. Is aiq run ticking, and outside peak hours?", (now - last) / DAY),
            "headline": "The weekly retrospective is overdue",
            "facts": [fact("What happened", &format!("It last ran {} days ago.", (now - last) / DAY)),
                fact("Likely cause", "aiq run is not ticking, or every tick falls in peak hours."),
                fact("Next step", "Check that aiq run is running and that peak_hours leave it room.")],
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
                "headline": format!("Job {job} is stuck in a budget pause"),
                "facts": [fact("What happened", "It was paused at its token budget and has not resumed for over 2 hours.")],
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
            "headline": format!("Read job {id}'s transcript"),
            "facts": [fact("What it is", "Every step the worker took, unfiltered.")],
            "change": "Nothing changes; you see what workers really do, unfiltered by a model.",
            "why": "Three jobs a week, picked by number and kept all week, keep the digests honest.",
            "options": [{"label": "Open transcript", "job": id, "recommended": true},
                {"label": "Mark read", "do": "read", "recommended": false}],
            "cmd": format!("aiq log {id} --tail 200")}),
        );
    }
    Ok(out)
}
