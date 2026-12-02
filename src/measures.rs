//! The measures (design §13, §16 item 8, §16 item 20): every number is a
//! query over aiq.db, computed here, shared by `aiq stats` and the
//! dashboard's pages.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;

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

fn count(sql: &str, project: &str, from: i64) -> Result<i64> {
    let c = db::open()?;
    c.query_row(sql, params![project, from], |r| r.get::<_, Option<i64>>(0))
        .db()
        .map(|v| v.unwrap_or(0))
}

/// Events of one kind and state since `from`: (at, issue, data).
pub fn events(project: &str, kind: &str, to: &str, from: i64) -> Result<Vec<(i64, String, Value)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT at_ms, COALESCE(issue, ''), data FROM events WHERE project = ?1 AND kind = ?2
             AND (to_state = ?3 OR ?3 = '') AND at_ms >= ?4 ORDER BY seq",
        )
        .db()?;
    st.query_map(params![project, kind, to, from], |r| {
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

/// First build to publish (ms) for each issue published since `from`.
pub fn lead_times(project: &str, from: i64) -> Result<Vec<i64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT p.at_ms - (SELECT MIN(started) FROM jobs j WHERE j.project = p.project
                 AND j.kind = 'build' AND j.issue = p.issue)
             FROM events p WHERE p.project = ?1 AND p.kind = 'publish' AND p.to_state = 'published'
               AND p.at_ms >= ?2",
        )
        .db()?;
    let v = st
        .query_map(params![project, from], |r| r.get::<_, Option<i64>>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(v.into_iter().flatten().filter(|d| *d >= 0).collect())
}

/// Main red to green (ms), each time since `from`.
pub fn recoveries(project: &str, from: i64) -> Result<Vec<i64>> {
    let red = events(project, "main", "red", from)?;
    let green = events(project, "main", "green", from)?;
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
    /// price of fresh input).
    pub fn cache_read(&self) -> i64 {
        self.data["engine_result"]["usage"]["cache_read_input_tokens"]
            .as_i64()
            .unwrap_or(0)
    }
}

pub fn jobs(project: &str, from: i64) -> Result<Vec<Job>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, kind, issue, started, ended, code,
                    COALESCE(tokens_in, 0) + COALESCE(tokens_out, 0), data, attempt
             FROM jobs WHERE project = ?1 AND started >= ?2 AND kind != 'gate' ORDER BY id",
        )
        .db()?;
    st.query_map(params![project, from], |r| {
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
        })
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// The money a job cost: by the owner's prices when one matches its model,
/// else what the engine itself reported (claude's `total_cost_usd`, in US
/// dollars); `None` when neither is known.
pub fn money(prices: &[Value], j: &Job) -> Option<f64> {
    crate::telemetry::job_cost(
        prices,
        j.data["model"].as_str().unwrap_or(""),
        &j.data["engine_result"]["usage"],
    )
    .or_else(|| j.data["digest"]["result"]["cost_usd"].as_f64())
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
    let p = repo.project.as_str();
    let now = now_i64();
    let days = ((now - from) as f64 / DAY as f64).max(1.0 / 24.0);
    let published = count(
        "SELECT COUNT(*) FROM events WHERE project = ?1 AND kind = 'publish' AND to_state = 'published' AND at_ms >= ?2",
        p,
        from,
    )?;
    let refusals = events(p, "integrate", "refused", from)?;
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
    let prices = crate::telemetry::prices()?;
    let all = jobs(p, from)?;
    let tokens: i64 = all.iter().map(|j| j.tokens).sum();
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
    let costs: Vec<f64> = all.iter().filter_map(|j| money(&prices, j)).collect();
    let money_total = (!costs.is_empty()).then(|| costs.iter().sum::<f64>());
    // Escapes: main went red after a publish (the gate let something
    // through that broke main), per publish.
    let reds = events(p, "main", "red", from)?.len() as i64;
    let verify_failed = events(p, "verify", "failed", from)?;
    let verify_passed = events(p, "verify", "passed", from)?;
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
    let lead = median(lead_times(p, from)?);
    let restore = median(recoveries(p, from)?);
    let pct = |a: i64, b: i64| (b > 0).then(|| (a * 100) as f64 / b as f64);
    // A revert on main counts as a failed change too (design §13).
    let reverts = {
        let since = format!("--since=@{}", from / 1000);
        let main = cfg.main_branch.as_str();
        crate::git::run(
            &repo.root,
            &["log", main, "--first-parent", &since, "--format=%s"],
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
    Ok(json!({
        "project": p, "since_ms": from, "published": published,
        "refused": refusals.len(), "refused_issues": refused_issues, "causes": causes,
        "jobs": all.len(), "tokens": tokens, "money": money_total,
        "tokens_per_publish": (published > 0).then(|| tokens / published),
        "tokens_by_spend": per_publish_by,
        "build_tokens_by_attempt": by_attempt,
        "cache_read_pct": pct(cache_read, tokens),
        "jobs_per_publish": (published > 0).then(|| all.len() as f64 / published as f64),
        "money_per_publish": money_total.filter(|_| published > 0).map(|m| m / published as f64),
        "redo_rate": pct(refused_issues, published + refused_issues),
        "reverts": reverts,
        "escape_rate": pct(reds + reverts, published),
        "reviews": reviews, "review_reject_rate": pct(verify_failed.len() as i64, reviews),
        "findings_per_lens": lenses,
        "lead_ms": lead, "restore_ms": restore, "dora": dora,
        "workers": cfg.number("workers", 2)?,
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
        if let Some(m) = money(&prices, &j) {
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

/// Tokens and money per day, and the costliest jobs (the Cost page).
pub fn cost(project: &str, from: i64) -> Result<Value> {
    let prices = crate::telemetry::prices()?;
    let mut days: BTreeMap<i64, (i64, f64)> = BTreeMap::new();
    let mut top: Vec<Value> = Vec::new();
    // Per issue: a review's jobs and every gate the issue was in are
    // charged to the issue reviewed or gated (owner, 2026-11-30).
    let mut issues: BTreeMap<String, (i64, f64, i64, i64)> = BTreeMap::new();
    for j in jobs(project, from)? {
        let m = money(&prices, &j);
        let charged = j.data["parent"]
            .as_str()
            .filter(|_| j.kind == "verify")
            .map(str::to_string)
            .or_else(|| j.issue.clone());
        if let Some(i) = charged {
            let e = issues.entry(i).or_default();
            e.0 += j.tokens;
            e.1 += m.unwrap_or(0.0);
            e.2 += 1;
        }
        let d = days.entry(j.started / DAY * DAY).or_default();
        d.0 += j.tokens;
        d.1 += m.unwrap_or(0.0);
        top.push(
            json!({"job": j.id, "kind": j.kind, "issue": j.issue, "tokens": j.tokens,
            "money": m, "boot": j.data["boot_tokens"], "model": j.data["model"]}),
        );
    }
    top.sort_by_key(|v| -v["tokens"].as_i64().unwrap_or(0));
    top.truncate(20);
    for (_, _, d) in events(project, "gate", "", from)? {
        let members: Vec<String> = d["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m.as_str().map(str::to_string))
            .collect();
        let secs = d["seconds"].as_i64().unwrap_or(0);
        for m in &members {
            // A batch's gate time is shared out between its members.
            issues.entry(m.clone()).or_default().3 += secs / members.len().max(1) as i64;
        }
    }
    let mut per_issue: Vec<Value> = issues
        .into_iter()
        .map(|(i, (t, m, n, g))| {
            json!({"issue": i, "tokens": t, "money": (m > 0.0).then_some(m), "jobs": n, "gate_seconds": g})
        })
        .collect();
    per_issue.sort_by_key(|v| -v["tokens"].as_i64().unwrap_or(0));
    per_issue.truncate(20);
    Ok(json!({
        "issues": per_issue,
        "days": days.into_iter().map(|(d, (t, m))| json!({"day_ms": d, "tokens": t, "money": m})).collect::<Vec<_>>(),
        "top": top, "prices": prices,
    }))
}

/// Tests known to be flaky in the last 30 days (see [`gates`]).
pub fn flaky_tests(project: &str) -> Result<Vec<String>> {
    let g = gates(project, now_i64() - 30 * DAY)?;
    Ok(g["flaky"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["test"].as_str().map(str::to_string))
        .collect())
}

/// Gate runs, their durations, and flaky tests: a test that failed on a
/// tree that later passed on the same tree.
pub fn gates(project: &str, from: i64) -> Result<Value> {
    let runs = events(project, "gate", "", from)?;
    let mut flaky: BTreeMap<String, i64> = BTreeMap::new();
    for (i, (_, _, d)) in runs.iter().enumerate() {
        if d["code"] == 0 || d["tree"].is_null() {
            continue;
        }
        let passed_later = runs[i + 1..]
            .iter()
            .any(|(_, _, e)| e["tree"] == d["tree"] && e["code"] == 0);
        if passed_later {
            for t in d["failed"].as_array().into_iter().flatten() {
                *flaky
                    .entry(t.as_str().unwrap_or("?").to_string())
                    .or_default() += 1;
            }
        }
    }
    let secs: Vec<i64> = runs
        .iter()
        .filter_map(|(_, _, d)| d["seconds"].as_i64())
        .collect();
    Ok(json!({
        "runs": runs.iter().rev().take(50).map(|(at, issue, d)| json!({"at_ms": at, "issue": issue,
            "green": d["code"] == 0, "seconds": d["seconds"], "members": d["members"],
            "failed": d["failed"], "cached": d["cached"]})).collect::<Vec<_>>(),
        "median_seconds": median(secs.clone()), "count": secs.len(),
        "flaky": flaky.into_iter().map(|(t, n)| json!({"test": t, "times": n})).collect::<Vec<_>>(),
    }))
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
        let vs = last(&vstart, &|e| e.1.is_empty() || parent(e)).filter(|v| *v >= sub);
        let vp = last(&vpass, &parent).filter(|v| *v >= sub);
        let g = gates
            .iter()
            .filter(|e| e.0 <= *at && e.2["members"].to_string().contains(id.as_str()))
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

/// Idle build-slot hours since `from`, from the samples: with work ready,
/// and with none.
pub fn idle_hours(project: &str, from: i64) -> Result<(f64, f64)> {
    let (mut with, mut without) = (0i64, 0i64);
    let s = samples(project, from)?;
    for w in s.windows(2) {
        let (at, d) = (&w[0].0, &w[0].1);
        // Idle counts only in scheduled hours: not paused, not peak hours.
        if d["paused"] == true || d["peak"] == true {
            continue;
        }
        let span = (w[1].0 - at).min(5 * 60_000);
        let idle = (d["cap"].as_i64().unwrap_or(0) - d["builds"].as_i64().unwrap_or(0)).max(0);
        if d["ready"].as_i64().unwrap_or(0) > 0 {
            with += idle * span;
        } else {
            without += idle * span;
        }
    }
    Ok((with as f64 / HOUR as f64, without as f64 / HOUR as f64))
}
