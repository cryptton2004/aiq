//! The measures (design §13, §16 item 8, §16 item 20): every number is a
//! query over aiq.db, computed here, shared by `aiq stats` and the
//! dashboard's pages.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub use crate::gate_times::{flaky_tests, gates};

pub const HOUR: i64 = 3_600_000;
pub const DAY: i64 = 24 * HOUR;

pub fn median(mut v: Vec<i64>) -> Option<i64> {
    v.sort_unstable();
    (!v.is_empty()).then(|| v[v.len() / 2])
}

pub fn mins(ms: i64) -> String {
    let m = ms / 60_000;
    if m >= 60 {
        format!("{}h {:02}m", m / 60, m % 60)
    } else {
        format!("{m}m")
    }
}

/// Events of one kind and state since `from`: (at, issue, data).
pub fn events(project: &str, kind: &str, to: &str, from: i64) -> Result<Vec<(i64, String, Value)>> {
    events_between(project, kind, to, from, i64::MAX)
}

/// Events of one kind and state from `from` up to (not including) `until`.
pub fn events_between(
    project: &str,
    kind: &str,
    to: &str,
    from: i64,
    until: i64,
) -> Result<Vec<(i64, String, Value)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT at_ms, COALESCE(issue, ''), data FROM events WHERE project = ?1 AND kind = ?2
             AND (to_state = ?3 OR ?3 = '') AND at_ms >= ?4 AND at_ms < ?5 ORDER BY seq",
        )
        .db()?;
    st.query_map(params![project, kind, to, from, until], |r| {
        let d: String = r.get(2)?;
        Ok((
            r.get(0)?,
            r.get(1)?,
            serde_json::from_str(&d).unwrap_or(Value::Null),
        ))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// First build to publish (ms) for each issue published in `from..until`.
/// Each issue's first build is found once, in one pass over the jobs: a
/// lookup per publish rescanned every job and made the Bridge take seconds.
pub fn lead_times_between(project: &str, from: i64, until: i64) -> Result<Vec<i64>> {
    let c = db::open()?;
    lead_times_in(&c, project, from, until)
}

fn lead_times_in(c: &Connection, project: &str, from: i64, until: i64) -> Result<Vec<i64>> {
    let mut st = c
        .prepare(
            "WITH first AS (SELECT issue, MIN(started) AS at FROM jobs
                 WHERE project = ?1 AND kind = 'build' GROUP BY issue)
             SELECT p.at_ms - first.at FROM events p LEFT JOIN first ON first.issue = p.issue
             WHERE p.project = ?1 AND p.kind = 'publish' AND p.to_state = 'published'
               AND p.at_ms >= ?2 AND p.at_ms < ?3",
        )
        .db()?;
    let v = st
        .query_map(params![project, from, until], |r| {
            r.get::<_, Option<i64>>(0)
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(v.into_iter().flatten().filter(|d| *d >= 0).collect())
}

/// Main red to green (ms), for each red in `from..until`.
pub fn recoveries(project: &str, from: i64, until: i64) -> Result<Vec<i64>> {
    let red = events_between(project, "main", "red", from, until)?;
    let green = events_between(project, "main", "green", from, until)?;
    Ok(red
        .iter()
        .filter_map(|(r, _, _)| green.iter().find(|(g, _, _)| g > r).map(|(g, _, _)| g - r))
        .collect())
}

/// One job row with what the pages need.
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub issue: Option<String>,
    pub started: i64,
    pub ended: Option<i64>,
    pub code: Option<i64>,
    pub tokens: i64,
    pub attempt: i64,
    pub data: Value,
    /// What the engine charged for this run alone (see
    /// [`crate::costs::own_costs`]).
    pub own_cost: Option<f64>,
}

impl Job {
    /// Where the tokens went: `build` (a first attempt), `rework` (a build
    /// again: after a refusal, a stop or a pause), `verify`, `refine`, or
    /// `other` (evidence, framing, retros).
    pub fn spend(&self) -> &'static str {
        match self.kind.as_str() {
            "build" if self.attempt > 1 => "rework",
            "build" => "build",
            "verify" => "verify",
            "refine" => "refine",
            _ => "other",
        }
    }

    /// Input tokens read from the engine's prompt cache (a tenth of the
    /// price of fresh input): the main session's and its subagents'.
    pub fn cache_read(&self) -> i64 {
        let er = &self.data["engine_result"];
        er["usage"]["cache_read_input_tokens"].as_i64().unwrap_or(0)
            + er["subagent_tokens"]["cache_read"].as_i64().unwrap_or(0)
    }

    /// New tokens: fresh input, cache writes and output, without cache
    /// reads (how the weeks before aiq were measured).
    pub fn new_tokens(&self) -> i64 {
        (self.tokens - self.cache_read()).max(0)
    }
}

pub fn jobs(project: &str, from: i64) -> Result<Vec<Job>> {
    jobs_between(project, from, i64::MAX)
}

/// Jobs (gates aside) started in `from..until`.
pub fn jobs_between(project: &str, from: i64, until: i64) -> Result<Vec<Job>> {
    let own = crate::costs::project_own_costs(project)?;
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, kind, issue, started, ended, code,
                    COALESCE(tokens_in, 0) + COALESCE(tokens_out, 0), data, attempt
             FROM jobs WHERE project = ?1 AND started >= ?2 AND started < ?3 AND kind != 'gate'
             ORDER BY id",
        )
        .db()?;
    st.query_map(params![project, from, until], |r| {
        let d: String = r.get(7)?;
        Ok(Job {
            id: r.get(0)?,
            kind: r.get(1)?,
            issue: r.get(2)?,
            started: r.get(3)?,
            ended: r.get(4)?,
            code: r.get(5)?,
            tokens: r.get(6)?,
            attempt: r.get(8)?,
            data: serde_json::from_str(&d).unwrap_or(Value::Null),
            own_cost: None,
        })
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
    .map(|v| {
        v.into_iter()
            .map(|mut j: Job| {
                j.own_cost = own.get(&j.id).copied();
                j
            })
            .collect()
    })
}

/// DORA grade, from the published bands (DORA 2023).
fn grade(name: &str, v: f64) -> &'static str {
    match name {
        // publishes per day
        "deploy" if v >= 1.0 => "Elite",
        "deploy" if v >= 1.0 / 7.0 => "High",
        "deploy" if v >= 1.0 / 30.0 => "Medium",
        "deploy" => "Low",
        // hours
        "lead" | "restore" if v < 1.0 => "Elite",
        "lead" if v < 24.0 * 7.0 => "High",
        "restore" if v < 24.0 => "High",
        "lead" if v < 24.0 * 30.0 => "Medium",
        "restore" if v < 24.0 * 7.0 => "Medium",
        "lead" | "restore" => "Low",
        // percent
        "failure" if v <= 5.0 => "Elite",
        "failure" if v <= 10.0 => "High",
        "failure" if v <= 15.0 => "Medium",
        _ => "Low",
    }
}

/// Every number for one project since `from`.
pub fn numbers(repo: &Repo, cfg: &Config, from: i64) -> Result<Value> {
    numbers_between(repo, cfg, from, now_i64())
}

/// Publishes whose issue was refused at integration at least once before
/// it was published: the one redo every page counts.
pub fn redone(published: &[(i64, String)], refusals: &[(i64, String)]) -> i64 {
    published
        .iter()
        .filter(|(at, id)| refusals.iter().any(|(r, i)| i == id && r <= at))
        .count() as i64
}

/// When the owner answered (`owner` events, and `allow` from the command
/// line), in `from..until`. Landing past a protected path from the
/// dashboard writes both an `allow` and an `owner` event; it counts once.
pub fn owner_answers(project: &str, from: i64, until: i64) -> Result<Vec<i64>> {
    let owner = events_between(project, "owner", "", from, until)?;
    let mut at: Vec<i64> = owner.iter().map(|e| e.0).collect();
    for (a, i, _) in events_between(project, "allow", "", from, until)? {
        let twin = owner
            .iter()
            .any(|(o, oi, _)| *oi == i && (o - a).abs() <= 60_000);
        if !twin {
            at.push(a);
        }
    }
    at.sort_unstable();
    Ok(at)
}

/// Every number for one project in `from..until`: what happened in the
/// window (publishes, refusals, gates) and the jobs started in it.
pub fn numbers_between(repo: &Repo, cfg: &Config, from: i64, until: i64) -> Result<Value> {
    let p = repo.project.as_str();
    let days = ((until - from) as f64 / DAY as f64).max(1.0 / 24.0);
    let pubs: Vec<(i64, String)> = events_between(p, "publish", "published", from, until)?
        .into_iter()
        .map(|(at, i, _)| (at, i))
        .collect();
    let published = pubs.len() as i64;
    let refusals = events_between(p, "integrate", "refused", from, until)?;
    let mut causes: BTreeMap<String, i64> = BTreeMap::new();
    for (_, _, d) in &refusals {
        *causes
            .entry(d["cause"].as_str().unwrap_or("other").to_string())
            .or_default() += 1;
    }
    let refused_issues = {
        let mut v: Vec<&String> = refusals.iter().map(|(_, i, _)| i).collect();
        v.sort();
        v.dedup();
        v.len() as i64
    };
    let ever_refused: Vec<(i64, String)> = events(p, "integrate", "refused", 0)?
        .into_iter()
        .map(|(at, i, _)| (at, i))
        .collect();
    let redone = redone(&pubs, &ever_refused);
    let prices = crate::telemetry::prices()?;
    let all = jobs_between(p, from, until)?;
    let tokens: i64 = all.iter().map(|j| j.tokens).sum();
    let new_tokens: i64 = all.iter().map(Job::new_tokens).sum();
    let mut by: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    for j in &all {
        let e = by.entry(j.spend()).or_default();
        e.0 += j.tokens;
        e.1 += 1;
    }
    let cache_read: i64 = all.iter().map(Job::cache_read).sum();
    let by_attempt = crate::rework::build_attempts(&all);
    let per_publish_by: BTreeMap<&str, Value> = by
        .iter()
        .map(|(k, (t, n))| {
            (
                *k,
                json!({"tokens": t, "jobs": n,
                    "per_publish": (published > 0).then(|| t / published)}),
            )
        })
        .collect();
    let costs: Vec<f64> = all
        .iter()
        .filter_map(|j| crate::costs::money(&prices, j))
        .collect();
    let money_total = (!costs.is_empty()).then(|| costs.iter().sum::<f64>());
    // Escapes: main went red after a publish (the gate let something
    // through that broke main), per publish.
    let reds = events_between(p, "main", "red", from, until)?.len() as i64;
    let verify_failed = events_between(p, "verify", "failed", from, until)?;
    let verify_passed = events_between(p, "verify", "passed", from, until)?;
    let mut lenses: BTreeMap<String, i64> = BTreeMap::new();
    for (_, _, d) in verify_failed.iter().chain(verify_passed.iter()) {
        for f in d["findings"].as_array().into_iter().flatten() {
            let lens = f
                .as_str()
                .and_then(|s| s.split('|').next())
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unlabelled".to_string());
            *lenses.entry(lens).or_default() += 1;
        }
    }
    let reviews = (verify_failed.len() + verify_passed.len()) as i64;
    let lead = median(lead_times_between(p, from, until)?);
    let restore = median(recoveries(p, from, until)?);
    let pct = |a: i64, b: i64| (b > 0).then(|| (a * 100) as f64 / b as f64);
    // A revert on main counts as a failed change too (design §13).
    let reverts = {
        let since = format!("--since=@{}", from / 1000);
        let before = format!("--until=@{}", until.min(now_i64() + DAY) / 1000);
        let main = cfg.main_branch.as_str();
        crate::git::run(
            &repo.root,
            &[
                "log",
                main,
                "--first-parent",
                &since,
                &before,
                "--format=%s",
            ],
        )
        .map(|r| {
            String::from_utf8_lossy(&r.stdout)
                .lines()
                .filter(|l| l.starts_with("Revert "))
                .count() as i64
        })
        .unwrap_or(0)
    };
    let fail_pct = pct((reds + reverts).min(published), published);
    let dora = vec![
        json!({"name": "Deploy frequency", "value": format!("{:.1}/day", published as f64 / days),
            "grade": grade("deploy", published as f64 / days), "note": "publishes to main"}),
        json!({"name": "Lead time", "value": lead.map_or("-".to_string(), mins),
            "grade": lead.map(|l| grade("lead", l as f64 / HOUR as f64)), "note": "first build to publish, median"}),
        json!({"name": "Change failure", "value": fail_pct.map_or("-".to_string(), |v| format!("{v:.0}%")),
            "grade": fail_pct.map(|v| grade("failure", v)), "note": "publishes followed by main red or a revert"}),
        json!({"name": "Time to restore", "value": restore.map_or("-".to_string(), mins),
            "grade": restore.map(|r| grade("restore", r as f64 / HOUR as f64)), "note": "main red to green, median"}),
    ];
    let per = |v: i64| (published > 0).then(|| v / published);
    Ok(json!({
        "project": p, "since_ms": from, "until_ms": until, "published": published,
        "refused": refusals.len(), "refused_issues": refused_issues, "redone": redone, "causes": causes,
        "jobs": all.len(), "tokens": tokens, "new_tokens": new_tokens, "cache_read_tokens": cache_read,
        "money": money_total,
        "tokens_per_publish": per(tokens), "new_tokens_per_publish": per(new_tokens),
        "tokens_by_spend": per_publish_by,
        "build_tokens_by_attempt": by_attempt,
        "cache_read_pct": pct(cache_read, tokens),
        "jobs_per_publish": (published > 0).then(|| all.len() as f64 / published as f64),
        "money_per_publish": money_total.filter(|_| published > 0).map(|m| m / published as f64),
        "redo_rate": pct(redone, published),
        "reverts": reverts,
        "escape_rate": fail_pct,
        "reviews": reviews, "review_reject_rate": pct(verify_failed.len() as i64, reviews),
        "findings_per_lens": lenses,
        "lead_ms": lead, "restore_ms": restore, "dora": dora,
        "workers": cfg.num("workers")?,
    }))
}

/// Engine, model and job kind.
type AgentKey = (String, String, String);
/// Runs, exit 0, tokens, money, and whether any money was priced.
type AgentTally = (i64, i64, i64, f64, bool);

/// Per engine, model and job kind: runs, pass rate, tokens and money
/// (the Agents page; shown only, aiq never re-routes by it).
pub fn agents(project: &str, from: i64) -> Result<Vec<Value>> {
    let prices = crate::telemetry::prices()?;
    let mut by: BTreeMap<AgentKey, AgentTally> = BTreeMap::new();
    for j in jobs(project, from)? {
        let key = (
            j.data["engine"].as_str().unwrap_or("-").to_string(),
            j.data["model"].as_str().unwrap_or("-").to_string(),
            j.kind.clone(),
        );
        let e = by.entry(key).or_default();
        e.0 += 1;
        if j.code == Some(0) {
            e.1 += 1;
        }
        e.2 += j.tokens;
        if let Some(m) = crate::costs::money(&prices, &j) {
            e.3 += m;
            e.4 = true;
        }
    }
    // Redo per kind: refusals after a build of that engine and model.
    Ok(by
        .into_iter()
        .map(|((engine, model, kind), (n, ok, t, m, priced))| {
            json!({"engine": engine, "model": model, "kind": kind, "runs": n,
                "pass_rate": ok * 100 / n.max(1), "tokens": t,
                "money": priced.then_some(m)})
        })
        .collect())
}

/// Where the time went for issues published since `from`: building,
/// waiting for review, review, waiting for the gate, gate, rework (ms).
pub fn time_split(project: &str, from: i64) -> Result<Value> {
    let pubs = events(project, "publish", "published", from)?;
    let started = events(project, "build", "started", 0)?;
    let submitted = events(project, "build", "submitted", 0)?;
    let refused = events(project, "integrate", "refused", 0)?;
    let vstart = events(project, "verify", "started", 0)?;
    let vpass = events(project, "verify", "passed", 0)?;
    let gates = events(project, "gate", "", 0)?;
    let mut sum: BTreeMap<&str, i64> = BTreeMap::new();
    let mut items = 0;
    for (at, id, _) in &pubs {
        let first = |v: &[(i64, String, Value)], m: &dyn Fn(&(i64, String, Value)) -> bool| {
            v.iter().filter(|e| m(e)).map(|e| e.0).min()
        };
        let last = |v: &[(i64, String, Value)], m: &dyn Fn(&(i64, String, Value)) -> bool| {
            v.iter().filter(|e| e.0 <= *at && m(e)).map(|e| e.0).max()
        };
        let mine = |e: &(i64, String, Value)| e.1 == *id;
        let parent = |e: &(i64, String, Value)| e.2["parent"] == id.as_str();
        let Some(b0) = first(&started, &mine) else {
            continue;
        };
        let Some(sub) = last(&submitted, &mine) else {
            continue;
        };
        let first_refusal = first(&refused, &mine);
        let vs = last(&vstart, &parent).filter(|v| *v >= sub);
        let vp = last(&vpass, &parent).filter(|v| *v >= sub);
        let g = gates
            .iter()
            .filter(|e| {
                e.0 <= *at
                    && e.2["members"]
                        .as_array()
                        .is_some_and(|m| m.iter().any(|x| x == id.as_str()))
            })
            .max_by_key(|e| e.0);
        let gate_ms = g.and_then(|e| e.2["seconds"].as_i64()).unwrap_or(0) * 1000;
        let gate_end = g.map_or(*at, |e| e.0);
        let rework = first_refusal.map_or(0, |r| (sub - r).max(0));
        items += 1;
        *sum.entry("building").or_default() += (sub - b0 - rework).max(0);
        *sum.entry("rework").or_default() += rework;
        let review_end = vp.unwrap_or(sub);
        *sum.entry("wait review").or_default() += vs.map_or(0, |v| (v - sub).max(0));
        *sum.entry("review").or_default() +=
            vs.map_or((review_end - sub).max(0), |v| (review_end - v).max(0));
        *sum.entry("wait gate").or_default() += (gate_end - gate_ms - review_end).max(0);
        *sum.entry("gate").or_default() += gate_ms;
    }
    let total: i64 = sum.values().sum();
    let parts: Vec<Value> = [
        "building",
        "wait review",
        "review",
        "wait gate",
        "gate",
        "rework",
    ]
    .iter()
    .map(|k| {
        let ms = sum.get(k).copied().unwrap_or(0);
        json!({"name": k, "ms": ms, "pct": if total > 0 { ms * 100 / total } else { 0 }})
    })
    .collect();
    Ok(json!({"items": items, "parts": parts}))
}

/// Samples of one project (or `*`, the machine) since `from`.
pub fn samples(project: &str, from: i64) -> Result<Vec<(i64, Value)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT at_ms, data FROM samples WHERE project = ?1 AND at_ms >= ?2 ORDER BY at_ms",
        )
        .db()?;
    st.query_map(params![project, from], |r| {
        let d: String = r.get(1)?;
        Ok((r.get(0)?, serde_json::from_str(&d).unwrap_or(Value::Null)))
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// Build-slot hours since `from`, from the samples, counted only in
/// scheduled hours (not paused, not peak hours).
#[derive(Debug, Default, Clone, Copy)]
pub struct Slots {
    /// Idle while work was ready.
    pub idle_ready: f64,
    /// Idle with nothing ready.
    pub idle_none: f64,
    /// Every slot-hour: the cap at the time times the hours.
    pub scheduled: f64,
}

impl Slots {
    /// Idle with work ready, as a share of the scheduled slot-hours.
    pub fn idle_ready_pct(&self) -> Option<f64> {
        (self.scheduled > 0.0).then(|| self.idle_ready * 100.0 / self.scheduled)
    }
}

pub fn idle_hours(project: &str, from: i64) -> Result<Slots> {
    idle_hours_between(project, from, i64::MAX)
}

pub fn idle_hours_between(project: &str, from: i64, until: i64) -> Result<Slots> {
    let (mut with, mut without, mut all) = (0i64, 0i64, 0i64);
    let s: Vec<(i64, Value)> = samples(project, from)?
        .into_iter()
        .filter(|(at, _)| *at < until)
        .collect();
    for w in s.windows(2) {
        let (at, d) = (&w[0].0, &w[0].1);
        // Idle counts only in scheduled hours: not paused, not peak hours.
        if d["paused"] == true || d["peak"] == true {
            continue;
        }
        let span = (w[1].0 - at).min(5 * 60_000);
        let cap = d["cap"].as_i64().unwrap_or(0);
        all += cap * span;
        let idle = (cap - d["builds"].as_i64().unwrap_or(0)).max(0);
        if d["ready"].as_i64().unwrap_or(0) > 0 {
            with += idle * span;
        } else {
            without += idle * span;
        }
    }
    let h = |v: i64| v as f64 / HOUR as f64;
    Ok(Slots {
        idle_ready: h(with),
        idle_none: h(without),
        scheduled: h(all),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lead_time_runs_from_each_issues_first_build() {
        let c = db::memory().unwrap();
        let job = |p: &str, kind: &str, issue: &str, started: i64| {
            c.execute(
                "INSERT INTO jobs(project, kind, issue, state, token, started) VALUES (?1, ?2, ?3, 'ok', 't', ?4)",
                params![p, kind, issue, started],
            )
            .unwrap();
        };
        let publish = |p: &str, issue: &str, at: i64| {
            c.execute(
                "INSERT INTO events(at_ms, project, issue, kind, to_state) VALUES (?1, ?2, ?3, 'publish', 'published')",
                params![at, p, issue],
            )
            .unwrap();
        };
        job("demo", "build", "APP-1", 100);
        job("demo", "build", "APP-1", 50); // built twice: the first counts
        job("demo", "review", "APP-1", 10); // not a build
        job("shop", "build", "APP-1", 5); // another project
        job("demo", "build", "APP-2", 300);
        publish("demo", "APP-1", 1_000);
        publish("demo", "APP-2", 1_300);
        publish("demo", "APP-3", 1_400); // never built here: no lead time
        publish("demo", "APP-2", 5_000); // outside the window
        publish("shop", "APP-1", 1_000); // another project
        let mut v = lead_times_in(&c, "demo", 0, 2_000).unwrap();
        v.sort_unstable();
        assert_eq!(v, vec![950, 1_000]);
    }
}
