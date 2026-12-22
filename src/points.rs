//! Review points: what a reviewer noticed that does not fail the change.
//! The reviewer says which kind each is (`bug:`, `gap:` or `tidy:`). Wrong
//! behaviour is put to the owner on Waits on me; a missing promise holds
//! the parent issue open ([`gaps`]); tidying is stored and never asked.
//! `aiq:` lines of planning and retro jobs (needs for aiq itself) are
//! points of their own kind. Points never count toward `needs_you_max`.

pub mod gaps;

use crate::ait::Ait;
use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use rusqlite::params;
use serde_json::{Value, json};

/// Wrong behaviour no criterion covers.
pub const BUG: &str = "bug";
/// A promise of the parent issue that does not hold yet.
pub const GAP: &str = "gap";
/// Everything else: names, wording, copies.
pub const TIDY: &str = "tidy";

/// One remark of a review, with its kind.
#[derive(Debug, Clone, PartialEq)]
pub struct Remark {
    pub class: &'static str,
    pub text: String,
}

/// The remark lines of the verdict format a review brief shows.
pub const LINES: &str = "bug: <file:line> | <when> | <what goes wrong>\n\
     gap: <file:line> | <what the parent promises> | <what is missing>\n\
     tidy: <file:line> | <what could be better>\n";

/// How the review brief explains those lines.
pub fn how(cfg: &crate::config::Config) -> String {
    let checks: Vec<&str> = cfg
        .values
        .keys()
        .filter_map(|k| k.strip_prefix(crate::checks::PREFIX))
        .collect();
    let covered = if checks.is_empty() {
        String::new()
    } else {
        format!(
            " The project's own checks ({}) cover what they name: write no remark on that.",
            checks.join(", ")
        )
    };
    format!(
        "What breaks no criterion, test, wiring or rule is a remark, not a finding: it never fails \
         the change (when only remarks are left, the verdict is `pass`). Give each its kind; leave \
         a kind out when you have none. `bug:` is wrong behaviour the criteria do not cover: can \
         you name who would see a wrong result, and when? The owner reads these. `gap:` is \
         something the parent issue promises that will not hold, and that none of its other open \
         issues builds: the parent stays open for it. `tidy:` is everything else (style, naming, \
         wording, a copy); at most three, the most useful first.{covered}"
    )
}

/// The kv key of the answer to point `seq`.
fn kv_point(seq: i64) -> String {
    format!("point:{seq}")
}

/// This repository's lock `name`, so that one pass at a time, in any
/// process, files `what`. A crash releases it.
fn lock(repo: &Repo, name: &str, what: &str) -> Result<crate::queue::Lock> {
    crate::share::wait_lock(
        &repo.state_dir()?.join(name),
        &format!("another aiq is filing {what}"),
        std::time::Duration::from_secs(30),
    )
}

/// How much a kind asks for: the same words are recorded again only when a
/// later review gives them a weightier kind.
fn weight(class: &str) -> u8 {
    match class {
        TIDY => 0,
        BUG => 1,
        _ => 2,
    }
}

/// Records the remarks of verdict job `job` (the review `review` of
/// `issue`), all or none, once per job; one already recorded for `issue`
/// word for word, as this kind or a weightier one, is left out. Returns how many it recorded.
pub fn record(
    ait: &Ait,
    repo: &Repo,
    issue: &str,
    review: &str,
    job: i64,
    remarks: &[Remark],
) -> Result<usize> {
    let holds = if remarks.iter().any(|r| r.class == GAP) {
        gaps::held_by(ait, repo, issue)?
    } else {
        None
    };
    let known = recorded(repo, issue)?;
    let mut rows = Vec::new();
    for (i, r) in remarks.iter().enumerate() {
        let w = weight(r.class);
        let before = known.iter().any(|(k, t)| *t == r.text && weight(k) >= w);
        let here = remarks.iter().enumerate().any(|(j, o)| {
            o.text == r.text && (weight(o.class) > w || (o.class == r.class && j < i))
        });
        if before || here {
            continue;
        }
        let mut more = json!({"class": r.class});
        if r.class == GAP
            && let Some(p) = &holds
        {
            more["holds"] = json!(p);
        }
        rows.push((r.text.clone(), more));
    }
    record_as(repo, "review", issue, review, job, &rows)
}

/// `(kind, text)` of every remark recorded for `issue`, oldest first.
fn recorded(repo: &Repo, issue: &str) -> Result<Vec<(String, String)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT COALESCE(json_extract(data, '$.class'), 'bug'),
                    COALESCE(json_extract(data, '$.point'), '') FROM events
             WHERE project = ?1 AND issue = ?2 AND kind = 'review' AND to_state = 'point'
             ORDER BY seq",
        )
        .db()?;
    st.query_map(params![repo.project, issue], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()
}

/// The review brief's list of what earlier reviews of `issue` remarked.
pub fn section(repo: &Repo, issue: &str) -> Result<String> {
    let known = recorded(repo, issue)?;
    if known.is_empty() {
        return Ok(String::new());
    }
    let list: String = known.iter().map(|(k, t)| format!("- {k}: {t}\n")).collect();
    Ok(format!(
        "\n## Already remarked\n\nEarlier reviews of this issue wrote these down. Do not repeat \
         them, in other words either. Only when one has the wrong kind, write it again word for \
         word with the right kind.\n\n{list}"
    ))
}

/// How many remarks were put to the owner in `from..until`: the count that
/// shows whether reviews ask for more than they should.
pub fn asked(project: &str, from: i64, until: i64) -> Result<i64> {
    let c = db::open()?;
    c.query_row(
        "SELECT COUNT(*) FROM events e
         LEFT JOIN kv o ON o.project = e.project AND o.key = 'gap_owner:' || e.seq
         WHERE e.project = ?1 AND e.kind = 'review' AND e.to_state = 'point'
         AND e.at_ms >= ?2 AND e.at_ms < ?3
         AND COALESCE(json_extract(e.data, '$.class'), 'bug') != 'tidy'
         AND (json_extract(e.data, '$.holds') IS NULL OR o.key IS NOT NULL)",
        params![project, from, until],
        |r| r.get(0),
    )
    .db()
}

/// Records the `aiq:` lines of planning or retro job `job` (about `issue`,
/// empty for a retro) for the owner, once per job.
pub fn record_aiq(repo: &Repo, issue: &str, job: i64, lines: &[String]) -> Result<usize> {
    let rows: Vec<(String, Value)> = lines.iter().map(|l| (l.clone(), json!({}))).collect();
    record_as(repo, "aiq", issue, "", job, &rows)
}

fn record_as(
    repo: &Repo,
    kind: &str,
    parent: &str,
    review: &str,
    job: i64,
    points: &[(String, Value)],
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
        for (i, (p, more)) in points.iter().enumerate() {
            let mut d =
                json!({"point": p, "parent": parent, "review": review, "job": job, "line": i + 1});
            for (k, v) in more.as_object().into_iter().flatten() {
                d[k] = v.clone();
            }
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
    /// The kind its reviewer gave it; empty for one from an older aiq.
    class: String,
    /// Why a missing promise is the owner's now, when aiq could not check it.
    why: String,
    /// A filing of it began, and aiq stopped before it was recorded.
    filing: bool,
}

/// The points that wait for the owner: not tidying, and not a gap that
/// holds its parent.
fn open(repo: &Repo) -> Result<Vec<Point>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT e.seq, COALESCE(e.issue, ''), COALESCE(json_extract(e.data, '$.point'), ''),
                    e.at_ms, CAST(COALESCE(l.value, '0') AS INTEGER), e.kind = 'aiq',
                    COALESCE(json_extract(e.data, '$.class'), ''), COALESCE(o.value, ''),
                    d.key IS NOT NULL
             FROM events e
             LEFT JOIN kv o ON o.project = e.project AND o.key = 'gap_owner:' || e.seq
             LEFT JOIN kv d ON d.project = e.project AND d.key = 'point:' || e.seq
             LEFT JOIN kv l ON l.project = e.project AND l.key = 'point_later:' || e.seq
             WHERE e.project = ?1 AND e.kind IN ('review', 'aiq') AND e.to_state = 'point'
             AND (d.key IS NULL OR d.value = 'filing')
             AND COALESCE(json_extract(e.data, '$.class'), '') != 'tidy'
             AND (json_extract(e.data, '$.holds') IS NULL OR o.key IS NOT NULL)",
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
                class: r.get(6)?,
                why: r.get(7)?,
                filing: r.get(8)?,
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

/// The file a point is about, without its line.
fn file_of(point: &str) -> &str {
    let mut parts = point.split('|').map(str::trim);
    let first = parts.next().unwrap_or("");
    // A passing review's `finding:` starts with its lens.
    let lens = ["criteria", "tests", "wired", "reuse", "rules"].contains(&first);
    let at = if lens {
        parts.next().unwrap_or("")
    } else {
        first
    };
    match at.rsplit_once(':') {
        Some((f, n)) if n.starts_with(|c: char| c.is_ascii_digit()) => f,
        _ => at,
    }
}

/// How a point's kind reads on the page.
fn kind_name(p: &Point) -> &'static str {
    match p.class.as_str() {
        BUG => "wrong behaviour",
        GAP => "promise not kept",
        _ => "",
    }
}

fn row(p: &Point) -> Value {
    let n = p.n.to_string();
    json!({
        "n": p.n,
        "id": p.parent,
        "point": p.text,
        "at_ms": p.at,
        "class": p.class,
        "says": kind_name(p),
        "why": p.why,
        "headline": what(&p.text),
        "options": [
            {"label": "File it as an issue", "do": "point_file", "id": n},
            {"label": "Later", "do": "point_later", "id": n},
            {"label": "Drop it", "do": "point_drop", "id": n},
        ],
    })
}

fn title(parent: &str, point: &str) -> String {
    let w = what(point);
    let short: String = w.chars().take(70).collect();
    let more = if w.chars().count() > 70 { "..." } else { "" };
    format!("Review point on {parent}: {short}{more}")
}

/// The point to put to the owner now, the others about the same issue and
/// file beside it (`group`, itself first), and how many wait in all, for
/// Waits on me. Only `{"waiting": 0}` when none waits.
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
    let group: Vec<&Point> = v
        .iter()
        .filter(|q| !q.aiq && q.parent == p.parent && file_of(&q.text) == file_of(&p.text))
        .take(GROUP_MAX)
        .collect();
    let mut out = row(p);
    out["waiting"] = json!(v.len());
    out["group"] = json!(group.iter().map(|q| row(q)).collect::<Vec<_>>());
    if group.len() > 1 {
        let ids: Vec<String> = group.iter().map(|q| q.n.to_string()).collect();
        out["file_group"] = json!({"label": "File these together",
            "do": "point_file_group", "id": ids.join(",")});
    }
    Ok(out)
}

/// The most points one card shows (and "File these together" files).
const GROUP_MAX: usize = 10;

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
    let _one = lock(repo, "points.lock", "a review point")?;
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
        "file" => json!({"point": seq, "state": "filed", "issue": file(ait, repo, &[&p])?}),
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

/// Files the points numbered in `ids` (`3,5`) as one issue: those the card
/// showed and that still wait, never one that came later.
pub fn file_group(ait: &Ait, repo: &Repo, ids: &str) -> Result<Value> {
    let want: Vec<i64> = ids
        .split(',')
        .map(|n| n.trim().parse())
        .collect::<std::result::Result<_, _>>()
        .map_err(|_| AiqError::usage("\"id\" must be review points' numbers, with commas"))?;
    let _one = lock(repo, "points.lock", "a review point")?;
    let all = open(repo)?;
    let ps: Vec<&Point> = all
        .iter()
        .filter(|p| !p.aiq && want.contains(&p.n))
        .collect();
    let Some(first) = ps.first() else {
        return Err(AiqError::new(
            "NOT_FOUND",
            "none of these review points is waiting for an answer",
        ));
    };
    if ps.iter().any(|p| p.parent != first.parent) {
        return Err(AiqError::usage(
            "review points of different issues are filed one by one",
        ));
    }
    let id = file(ait, repo, &ps)?;
    let seqs: Vec<i64> = ps.iter().map(|p| p.n).collect();
    events::append(
        repo,
        Some(first.parent.as_str()),
        "owner",
        "point-filed",
        json!({"reason": format!("{} review points filed together", ps.len()),
            "points": seqs, "issue": id}),
    )?;
    Ok(json!({"points": seqs, "state": "filed", "issue": id}))
}

/// Files points of one issue as one idea, under the caller's lock. That it
/// began is written first and the idea names the points' numbers, so a
/// filing whose answer was lost is found again, not repeated.
fn file(ait: &Ait, repo: &Repo, ps: &[&Point]) -> Result<String> {
    let c = db::open()?;
    let set = |ps: &[&Point], v: &str| {
        db::write(&c, |c| {
            ps.iter()
                .try_for_each(|p| db::kv_set(c, &repo.project, &kv_point(p.n), v))
        })
    };
    let mut left: Vec<&Point> = Vec::new();
    let mut found = None;
    for p in ps {
        match if p.filing { filed_as(ait, p)? } else { None } {
            Some(id) => {
                set(&[*p], &id)?;
                found = Some(id);
            }
            None => left.push(*p),
        }
    }
    let ps = left.as_slice();
    let Some(p) = ps.first() else {
        return found.ok_or_else(|| AiqError::usage("no review point to file"));
    };
    set(ps, "filing")?;
    let prefix = p.parent.split('-').next().unwrap_or(&p.parent);
    let t = match ps.len() {
        1 => title(&p.parent, &p.text),
        n => format!("{n} review points on {}: {}", p.parent, file_of(&p.text)),
    };
    let list: String = ps
        .iter()
        .map(|p| format!("\n\n{} (review point {})", p.text, p.n))
        .collect();
    let body = format!(
        "The blind review of {} raised this; it did not block its merge:{list}",
        p.parent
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
    let v = ait.call(&a)?;
    let id = v["issue"]["id"].as_str().unwrap_or("").to_string();
    set(ps, &id)?;
    Ok(id)
}

/// The idea an unrecorded filing of `p` made, when it got that far.
fn filed_as(ait: &Ait, p: &Point) -> Result<Option<String>> {
    let prefix = p.parent.split('-').next().unwrap_or(&p.parent);
    let v = ait.fresh(&["list", "--prefix", prefix, "--all", "--limit", "100000"])?;
    let about = format!("on {}: ", p.parent);
    let number = format!("(review point {})", p.n);
    for i in v["issues"].as_array().into_iter().flatten() {
        let title = i["title"].as_str().unwrap_or("");
        if !title.contains("eview point") || !title.contains(&about) {
            continue;
        }
        let id = i["id"].as_str().unwrap_or("");
        if ait.show(id)?["issue"]["body"]
            .as_str()
            .is_some_and(|b| b.contains(&number))
        {
            return Ok(Some(id.to_string()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    #[test]
    fn points_group_by_the_file_they_name() {
        assert_eq!(super::file_of("src/a.rs:12 | when x | y"), "src/a.rs");
        assert_eq!(super::file_of("reuse | src/a.rs:3-9 | use y"), "src/a.rs");
        assert_eq!(super::file_of("src/a.rs | when x | y"), "src/a.rs");
    }

    #[test]
    fn a_point_is_named_by_what_it_asks() {
        assert_eq!(super::what("a.rs:3 | name it x"), "name it x");
        assert_eq!(super::what("reuse | a.rs:3 | use y"), "use y");
        let t = super::title("APP-1-01", &format!("a.rs:1 | {}", "x".repeat(80)));
        assert!(t.starts_with("Review point on APP-1-01: xxx"), "{t}");
        assert!(t.ends_with("x..."), "{t}");
    }
}
