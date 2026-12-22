//! The stall checks (design §9 S8, a tenant's former stall checks 1, 2, 4
//! and 8) as `aiq status` lines, why each idle worker slot is idle, and the
//! one-line summary for a SessionStart hook (`aiq status --line`). They only
//! read; nothing stuck is fixed here.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use rusqlite::params;
use serde_json::Value;

const HOUR: i64 = 3_600_000;
/// 2: a review open and unclaimed after this long.
const OPEN_REVIEW: i64 = HOUR / 2;
/// 4: no publish for this long while issues are ready.
const NO_PUBLISH: i64 = 24 * HOUR;
const MAX_LINES: usize = 3;

/// `2026-11-30T17:33:27Z` (ait's times) as milliseconds since the epoch.
pub fn iso_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    // Days from 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hh) * 60 + mm) * 60_000 + ss * 1000)
}

fn age(ms: i64) -> String {
    let h = ms / HOUR;
    if h >= 1 {
        format!("{h} h")
    } else {
        format!("{} min", ms / 60_000)
    }
}

fn at(v: &Value) -> Option<i64> {
    v.as_str().and_then(iso_ms)
}

/// Up to three `STALLED:` lines, the most urgent first; none when ait
/// cannot be reached (status says so elsewhere) or nothing is stuck.
pub fn lines(repo: &Repo, cfg: &Config) -> Vec<String> {
    check(repo, cfg).unwrap_or_default()
}

fn check(repo: &Repo, cfg: &Config) -> Result<Vec<String>> {
    let ait = Ait::new(repo, cfg)?;
    let now = now_i64();
    let mut out = Vec::new();
    let ov = crate::overview::get(&ait)?;
    // 1. Reviewed but not integrated: integration should have taken it.
    let mut hits = Vec::new();
    let queued = crate::reconcile::queued_ids(repo, cfg).unwrap_or_default();
    for i in crate::overview::issues(&ov, "in_review").filter(|i| i["type"] != "review") {
        let id = i["id"].as_str().unwrap_or("");
        let revs: Vec<&Value> = i["reviews"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["state"] != "dropped")
            .collect();
        if revs.is_empty() || revs.iter().any(|r| r["state"] != "done") {
            continue;
        }
        if let Some(t) = revs.iter().filter_map(|r| at(&r["done_at"])).max()
            && now - t > cfg.num("gate_wait_minutes")? as i64 * 60_000
        {
            // APP-7-05: a held issue says why, and what releases it.
            let held = match crate::integrate::held_reason(repo, &ait.show(id)?)? {
                Some(h) => Some(h),
                // A protected path waits for the owner, not for integration.
                None => crate::overview::protected_hold(i).map(|h| {
                    format!("held: {h}; it waits for `aiq allow {id}` (or the owner landing it)")
                }),
            };
            hits.push(match held {
                Some(why) => format!(
                    "{id} in review, reviews done {} ago, {}",
                    age(now - t),
                    crate::output::line(&why, 300)
                ),
                None if queued.iter().any(|q| q == id) => format!(
                    "{id} in review, reviews done {} ago; gated green, it waits in the publish queue (aiq status says what holds the queue)",
                    age(now - t)
                ),
                None => format!(
                    "{id} in review, reviews done {} ago; integration has not taken it",
                    age(now - t)
                ),
            });
        }
    }
    if !hits.is_empty() {
        out.push(format!(
            "STALLED: gate wait: {} (gate_wait_minutes)",
            hits.join(" | ")
        ));
    }
    // 2. A review nobody started.
    // A review whose parent is not in review (blocked, or back in rework)
    // is not stalled: it waits for the parent to be submitted again.
    let away: Vec<&str> = ov["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["type"] != "review" && i["state"] != "in_review")
        .filter_map(|i| i["id"].as_str())
        .collect();
    let open: Vec<(String, String)> = crate::overview::issues(&ov, "ready")
        .filter(|r| r["type"] == "review" && r["claim"]["status"] != "live")
        .filter(|r| !r["parent"].as_str().is_some_and(|p| away.contains(&p)))
        .filter_map(|r| {
            let t = at(&r["created_at"])?;
            (now - t > OPEN_REVIEW).then(|| {
                let id = r["id"].as_str().unwrap_or("");
                let text = format!(
                    "{id} (review of {}, unclaimed {})",
                    r["parent"].as_str().unwrap_or("?"),
                    age(now - t)
                );
                (id.to_string(), text)
            })
        })
        .collect();
    if !open.is_empty() {
        // The scheduler's own reason, never one worked out again here.
        let cap = crate::project::capacity::of_cfg(repo, cfg)?;
        let said = crate::project::capacity::decided::current(repo, &cap);
        let mut by_why: Vec<(String, Vec<&str>)> = Vec::new();
        for (id, text) in &open {
            let why = crate::project::capacity::decided::review_reason(&said, id);
            match by_why.iter_mut().find(|(w, _)| *w == why) {
                Some((_, texts)) => texts.push(text),
                None => by_why.push((why, vec![text])),
            }
        }
        let groups: Vec<String> = by_why
            .iter()
            .map(|(why, texts)| {
                format!(
                    "{} open: no reviewer started it: {}",
                    texts.join(", "),
                    crate::output::line(why, 300)
                )
            })
            .collect();
        out.push(format!("STALLED: {}", groups.join("; ")));
    }
    // 4. Nothing published for a day while work is ready (only once
    // something was ever published here).
    let ready = ov["next"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["type"] != "review")
        .count();
    let c = db::open()?;
    let last: Option<i64> = c
        .query_row(
            "SELECT MAX(at_ms) FROM events WHERE project = ?1 AND kind = 'publish'
             AND to_state = 'published'",
            params![repo.project],
            |r| r.get(0),
        )
        .db()?;
    if let Some(t) = last
        && ready > 0
        && now - t > NO_PUBLISH
    {
        out.push(format!(
            "STALLED: nothing published for {} while {ready} issue(s) are ready",
            age(now - t)
        ));
    }
    out.truncate(MAX_LINES);
    Ok(out)
}

/// Why build slots sit idle, by the same checks in the same order as
/// dispatch (`holds`): paused, peak hours or the usage limit, the breaker,
/// the owner's queue; then whether ait has anything buildable. `None` when
/// every slot is busy, or no engine is set.
pub fn idle(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    Ok(idle_state(repo, cfg)?.map(|i| i.line))
}

/// Free build slots, what keeps them free, and the alarm when ready work
/// has not started for `idle_alarm_minutes` (2026-12-05: four slots idle
/// four hours with ready work, aiq run alive, and nothing said why).
pub struct Idle {
    pub line: String,
    pub alarm: Option<String>,
}

pub fn idle_state(repo: &Repo, cfg: &Config) -> Result<Option<Idle>> {
    if !crate::dispatch::enabled(cfg) {
        return Ok(None);
    }
    let cap = crate::project::capacity::of_cfg(repo, cfg)?;
    let slots = cap.slots;
    // Every job but gates holds a slot, as the scheduler counts them.
    let busy = crate::project::capacity::occupied(&repo.project)?;
    if busy >= slots {
        return Ok(None);
    }
    let ait = Ait::new(repo, cfg)?;
    // Tooling work waiting for the owner's go is not work that should start.
    let held: Vec<String> = crate::tooling::waiting(repo)?
        .into_iter()
        .map(|w| w.0)
        .collect();
    let ready = crate::offer::build(&ait, repo, cfg, None, false)?
        .into_iter()
        .filter(|i| !matches!(i["type"].as_str(), Some("review" | "milestone" | "release")))
        .filter(|i| !held.iter().any(|h| i["id"] == h.as_str()))
        .count();
    // The scheduler's own reason, never one worked out again here.
    let why = match crate::project::capacity::decided::current(repo, &cap) {
        Err(stale) => stale,
        Ok(d) => match d["build_idle"].as_str() {
            Some(w) => w.to_string(),
            None if ready == 0 => "nothing ready to build".to_string(),
            None => match d["skipped"].as_str().filter(|s| !s.is_empty()) {
                Some(r) => format!("{ready} issue(s) ready; the last tick started none: {r}"),
                None => format!("{ready} issue(s) ready to build; the next tick starts them"),
            },
        },
    };
    let free = slots - busy;
    let line = format!("{free} of {slots} worker slot(s) idle: {why}");
    let limit = cfg.num("idle_alarm_minutes")? as i64;
    let last: Option<i64> = db::open()?
        .query_row(
            "SELECT MAX(started) FROM jobs WHERE project = ?1 AND kind = 'build'",
            params![repo.project],
            |r| r.get(0),
        )
        .db()?;
    let since = now_i64() - last.unwrap_or(0);
    let alarm = (limit > 0 && ready > 0 && last.is_some() && since > limit * crate::worker::minute_ms() as i64).then(|| {
        format!(
            "no build started for {}, with {ready} issue(s) ready and {free} of {slots} slot(s) free: {why}",
            age(since)
        )
    });
    Ok(Some(Idle { line, alarm }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_times() {
        assert_eq!(iso_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_ms("2026-11-30T17:33:27Z"), Some(1_796_060_007_000));
        assert_eq!(iso_ms("2000-03-01T00:00:01Z"), Some(951_868_801_000));
        assert_eq!(iso_ms("nope"), None);
    }
}
