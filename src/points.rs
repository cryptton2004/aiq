//! Review points left for later. A reviewer writes a point that breaks no
//! criterion, test, wiring or rule (style, naming, a could-be-better) on a
//! `followup:` line; it never fails the change. Review after review raised
//! a new nit each round, and one issue was refused four times while every
//! earlier finding was fixed (2026-12-13).
//!
//! Such points, and the `finding:` lines of a passing review, are put to
//! the owner one at a time on Waits on me ("Review points"), each with
//! three answers: file it as an issue (an idea, discovered from the
//! reviewed issue), ask again later, or drop it. aiq files nothing by
//! itself. The points never count toward the open items or
//! `needs_you_max`, so they never hold builds.
//!
//! A point is a `review` `point` event (`point`, `parent`, `review`); its
//! number is the event's. The owner's answer is kv `point:<n>`; "later"
//! sets kv `point_later:<n>` to the time, which sends it to the back.
//!
//! Planning and retro jobs' `aiq: <title> | <why>` lines (needs that belong
//! in aiq, not in the project) are points of their own (`aiq` `point`
//! events): aiq files nothing for them; the owner marks each noted, puts it
//! off, or drops it.

use crate::ait::Ait;
use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use rusqlite::params;
use serde_json::{Value, json};

/// Records `points` from verdict job `job` (the review `review` of
/// `parent`), all or none, once per job: a collect repeated after a
/// tracker failure records nothing again. Returns how many it recorded.
pub fn record(
    repo: &Repo,
    parent: &str,
    review: &str,
    job: i64,
    points: &[String],
) -> Result<usize> {
    record_as(repo, "review", parent, review, job, points)
}

/// Records the `aiq:` lines of planning or retro job `job` (about `issue`,
/// empty for a retro) for the owner, once per job.
pub fn record_aiq(repo: &Repo, issue: &str, job: i64, lines: &[String]) -> Result<usize> {
    record_as(repo, "aiq", issue, "", job, lines)
}

fn record_as(
    repo: &Repo,
    kind: &str,
    parent: &str,
    review: &str,
    job: i64,
    points: &[String],
) -> Result<usize> {
    if points.is_empty() {
        return Ok(0);
    }
    let c = db::open()?;
    db::write(&c, |c| {
        let seen: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = ?3
                 AND to_state = 'point' AND json_extract(data, '$.job') = ?2",
                params![repo.project, job, kind],
                |r| r.get(0),
            )
            .db()?;
        if seen > 0 {
            return Ok(0);
        }
        for (i, p) in points.iter().enumerate() {
            let d =
                json!({"point": p, "parent": parent, "review": review, "job": job, "line": i + 1});
            c.execute(
                "INSERT INTO events(at_ms, project, issue, kind, to_state, data)
                 VALUES (?1, ?2, NULLIF(?3, ''), ?5, 'point', ?4)",
                params![now_i64(), repo.project, parent, d.to_string(), kind],
            )
            .db()?;
        }
        Ok(points.len())
    })
}

/// One point: its number, the reviewed issue, its text, when it was
/// raised and when the owner last said "later" (0 if never).
struct Point {
    n: i64,
    parent: String,
    text: String,
    at: i64,
    later: i64,
    /// A need for aiq (`aiq:` line), not a review point.
    aiq: bool,
}

fn open(repo: &Repo) -> Result<Vec<Point>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT e.seq, COALESCE(e.issue, ''), COALESCE(json_extract(e.data, '$.point'), ''),
                    e.at_ms, CAST(COALESCE(l.value, '0') AS INTEGER), e.kind = 'aiq'
             FROM events e
             LEFT JOIN kv d ON d.project = e.project AND d.key = 'point:' || e.seq
             LEFT JOIN kv l ON l.project = e.project AND l.key = 'point_later:' || e.seq
             WHERE e.project = ?1 AND e.kind IN ('review', 'aiq') AND e.to_state = 'point'
             AND d.key IS NULL",
        )
        .db()?;
    let mut v = st
        .query_map(params![repo.project], |r| {
            Ok(Point {
                n: r.get(0)?,
                parent: r.get(1)?,
                text: r.get(2)?,
                at: r.get(3)?,
                later: r.get(4)?,
                aiq: r.get(5)?,
            })
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    // Oldest first, by when it was raised or last put off: one put off
    // goes behind those waiting then, not behind every later one.
    v.sort_by_key(|p| (p.at.max(p.later), p.n));
    Ok(v)
}

/// The short words of a point: its last `|` part (what to change).
fn what(point: &str) -> &str {
    point.rsplit('|').next().unwrap_or(point).trim()
}

fn title(parent: &str, point: &str) -> String {
    let w = what(point);
    let short: String = w.chars().take(70).collect();
    let more = if w.chars().count() > 70 { "..." } else { "" };
    format!("Review point on {parent}: {short}{more}")
}

/// The point to put to the owner now (one at a time) and how many wait in
/// all, for Waits on me. Only `{"waiting": 0}` when none waits.
pub fn view(repo: &Repo) -> Result<Value> {
    let v = open(repo)?;
    let noted = noted(repo)?;
    let Some(p) = v.first() else {
        return Ok(json!({"waiting": 0, "noted": noted}));
    };
    let n = p.n.to_string();
    if p.aiq {
        return Ok(json!({
            "waiting": v.len(),
            "n": p.n,
            "id": p.parent,
            "point": p.text,
            "at_ms": p.at,
            "kind": "aiq",
            "noted": noted,
            "headline": format!("For aiq: {}", p.text.split('|').next().unwrap_or("").trim()),
            "options": [
                {"label": "Noted", "do": "point_noted", "id": n},
                {"label": "Later", "do": "point_later", "id": n},
                {"label": "Drop it", "do": "point_drop", "id": n},
            ],
        }));
    }
    Ok(json!({
        "waiting": v.len(),
        "n": p.n,
        "id": p.parent,
        "point": p.text,
        "at_ms": p.at,
        "headline": what(&p.text),
        "options": [
            {"label": "File it as an issue", "do": "point_file", "id": n},
            {"label": "Later", "do": "point_later", "id": n},
            {"label": "Drop it", "do": "point_drop", "id": n},
        ],
    }))
}

/// The needs for aiq the owner marked noted, newest first (at most 10):
/// kept in aiq.db, so they stay listed after a restart.
fn noted(repo: &Repo) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT e.seq, COALESCE(e.issue, ''), COALESCE(json_extract(e.data, '$.point'), ''), e.at_ms
             FROM events e JOIN kv d ON d.project = e.project AND d.key = 'point:' || e.seq
             WHERE e.project = ?1 AND e.kind = 'aiq' AND e.to_state = 'point' AND d.value = 'noted'
             ORDER BY e.seq DESC LIMIT 10",
        )
        .db()?;
    st.query_map(params![repo.project], |r| {
        Ok(
            json!({"n": r.get::<_, i64>(0)?, "id": r.get::<_, String>(1)?,
            "point": r.get::<_, String>(2)?, "at_ms": r.get::<_, i64>(3)?}),
        )
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// The owner's answer to point `n`: `file`, `later` or `drop`.
pub fn answer(ait: &Ait, repo: &Repo, n: &str, how: &str) -> Result<Value> {
    let seq: i64 = n
        .trim()
        .parse()
        .map_err(|_| AiqError::usage("\"id\" must be the review point's number"))?;
    let Some(p) = open(repo)?.into_iter().find(|p| p.n == seq) else {
        return Err(AiqError::new(
            "NOT_FOUND",
            format!("review point {seq} is not waiting for an answer"),
        ));
    };
    let c = db::open()?;
    let out = match how {
        "later" => {
            let key = format!("point_later:{seq}");
            db::kv_set(&c, &repo.project, &key, &now_i64().to_string())?;
            json!({"point": seq, "state": "later"})
        }
        "drop" | "noted" => {
            let state = if how == "drop" { "dropped" } else { "noted" };
            db::kv_set(&c, &repo.project, &format!("point:{seq}"), state)?;
            json!({"point": seq, "state": state})
        }
        "file" if p.aiq => {
            return Err(AiqError::usage(
                "a need for aiq is not filed in the project: mark it noted, later or dropped",
            ));
        }
        "file" => {
            // Claimed first: a second answer finds it taken. A filing that
            // fails gives it back; the idea names the point's number, so a
            // filing whose answer was lost can be told apart by hand.
            let key = format!("point:{seq}");
            db::kv_set(&c, &repo.project, &key, "filing")?;
            let prefix = p.parent.split('-').next().unwrap_or(&p.parent);
            let t = title(&p.parent, &p.text);
            let body = format!(
                "The blind review of {} left this point for later; it did not block its merge \
                 (review point {seq}):\n\n{}",
                p.parent, p.text
            );
            let mut a = vec![
                "add",
                prefix,
                &t,
                "--body",
                &body,
                "--state",
                "idea",
                "--discovered-from",
                &p.parent,
            ];
            if crate::overview::has(ait, "group-auto") {
                a.extend(["--group", "auto"]);
            }
            let v = match ait.call(&a) {
                Ok(v) => v,
                Err(e) => {
                    c.execute(
                        "DELETE FROM kv WHERE project = ?1 AND key = ?2",
                        params![repo.project, key],
                    )
                    .db()?;
                    return Err(e);
                }
            };
            let id = v["issue"]["id"].as_str().unwrap_or("").to_string();
            db::kv_set(&c, &repo.project, &key, &id)?;
            json!({"point": seq, "state": "filed", "issue": id})
        }
        _ => return Err(AiqError::usage("a point is filed, put off or dropped")),
    };
    events::append(
        repo,
        Some(p.parent.as_str()).filter(|s| !s.is_empty()),
        "owner",
        &format!("point-{}", out["state"].as_str().unwrap_or(how)),
        json!({"reason": format!("review point {seq}: {}", what(&p.text)), "point": seq,
            "issue": out["issue"]}),
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_point_is_named_by_what_it_asks() {
        assert_eq!(super::what("a.rs:3 | name it x"), "name it x");
        assert_eq!(super::what("reuse | a.rs:3 | use y"), "use y");
        let t = super::title("APP-1-01", &format!("a.rs:1 | {}", "x".repeat(80)));
        assert!(t.starts_with("Review point on APP-1-01: xxx"), "{t}");
        assert!(t.ends_with("x..."), "{t}");
    }
}
