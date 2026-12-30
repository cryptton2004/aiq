//! What a job cost, computed one way for every page: its own engine cost
//! (a resumed session reports its running total, so the earlier runs are
//! taken off), its tokens split into new tokens and cache reads (the main
//! session's and its subagents'), and the money by the owner's prices.

use crate::db::{self, Db};
use crate::error::Result;
use crate::measures::{DAY, Job, jobs};
use crate::money::{Cost, Source, Sum};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

/// The subagents' requests in a log, each counted once by its message id.
#[derive(Debug, Default, PartialEq)]
pub struct Sub {
    pub input: i64,
    pub cache_write: i64,
    pub cache_read: i64,
    pub out: i64,
    /// The same four counts per model the subagents ran.
    pub models: std::collections::BTreeMap<String, [i64; 4]>,
}

impl Sub {
    /// Every input token: fresh, cache writes and cache reads.
    pub fn tokens_in(&self) -> i64 {
        self.input + self.cache_write + self.cache_read
    }

    /// The form kept in a job's `engine_result.subagent_tokens`.
    pub fn json(&self) -> Value {
        let mut v = json!({"in": self.tokens_in(), "out": self.out, "input": self.input,
            "cache_write": self.cache_write, "cache_read": self.cache_read});
        if !self.models.is_empty() {
            v["models"] = self
                .models
                .iter()
                .map(|(m, n)| (m.clone(), usage_of_counts(n)))
                .collect::<serde_json::Map<_, _>>()
                .into();
        }
        v
    }
}

pub fn subagents(text: &str) -> Sub {
    let mut seen = crate::usage::Requests::default();
    let mut s = Sub::default();
    for v in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
    {
        if !v["parent_tool_use_id"].is_string() {
            continue;
        }
        let Some(n) = seen.add(&v) else {
            continue;
        };
        s.input += n[0];
        s.cache_write += n[1];
        s.cache_read += n[2];
        s.out += n[3];
        if let Some(m) = v["message"]["model"].as_str() {
            for (t, n) in s.models.entry(m.to_string()).or_default().iter_mut().zip(n) {
                *t += n;
            }
        }
    }
    s
}

/// Four counts as the engine's usage object names them.
fn usage_of_counts(n: &[i64; 4]) -> Value {
    json!({"input_tokens": n[0], "cache_creation_input_tokens": n[1],
        "cache_read_input_tokens": n[2], "output_tokens": n[3]})
}

/// Each job's own engine cost, from (job id, engine session, the cost the
/// engine reported) in job order. The engine reports the running total of
/// its session, so a resumed session's figure includes its earlier runs:
/// the figure the session's previous job reported is taken off. A figure
/// below that means the total started again, so it is kept whole. A job
/// with no session id is never grouped with another.
pub fn own_costs(rows: &[(i64, Option<String>, Option<f64>)]) -> HashMap<i64, f64> {
    let mut before: HashMap<&str, f64> = HashMap::new();
    let mut out = HashMap::new();
    for (id, session, cost) in rows {
        let Some(c) = cost else { continue };
        let own = match session.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => {
                let prev = before.insert(s, *c).unwrap_or(0.0);
                if *c >= prev { c - prev } else { *c }
            }
            None => *c,
        };
        out.insert(*id, own);
    }
    out
}

/// [`own_costs`] for every job of a project, all time (a window never
/// cuts a session's chain).
pub fn project_own_costs(project: &str) -> Result<HashMap<i64, f64>> {
    db::remember(&format!("own_costs|{project}"), || own_costs_now(project))
}

fn own_costs_now(project: &str) -> Result<HashMap<i64, f64>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, json_extract(data, '$.engine_result.session_id'),
                    json_extract(data, '$.digest.result.cost_usd')
             FROM jobs WHERE project = ?1 ORDER BY id",
        )
        .db()?;
    let rows = st
        .query_map(params![project], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1).ok().flatten(),
                r.get::<_, Option<f64>>(2).ok().flatten(),
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(own_costs(&rows))
}

/// The money a job cost: by the owner's price for its model when one
/// matches (the subagents' requests priced too, when their split is
/// known), else the engine's own figure for this run. A part with no price
/// leaves it incomplete, never counted as nothing.
pub fn cost_of(prices: &[Value], j: &Job) -> Cost {
    let model = model_of(j);
    let model = model.as_str().unwrap_or("");
    let er = &j.data["engine_result"];
    let engine = |complete| {
        j.own_cost
            .map_or(Cost::default(), |m| Cost::of(m, complete, Source::Engine))
    };
    let Some(main) = crate::telemetry::job_cost(prices, model, &er["usage"]) else {
        // Stopped after its last result: the engine's figure misses the
        // requests that followed.
        return engine(er["complete"] != false);
    };
    let sub = &er["subagent_tokens"];
    if sub["in"].as_i64().unwrap_or(0) + sub["out"].as_i64().unwrap_or(0) == 0 {
        return Cost::of(main, true, Source::Prices);
    }
    // Subagents that named their models are priced by their own: a cheaper
    // child model must not be charged at the job's.
    if let Some(models) = sub["models"].as_object().filter(|m| !m.is_empty()) {
        let parts: Vec<Option<f64>> = models
            .iter()
            .map(|(m, usage)| crate::telemetry::job_cost(prices, m, usage))
            .collect();
        // What no subagent put a model to is priced like the job itself, as
        // it is when none did.
        let of = |v: &Value, k: &str| v[k].as_i64().unwrap_or(0);
        let rest = |all: &str, one: &str| {
            let named: i64 = models.values().map(|u| of(u, one)).sum();
            (of(sub, all) - named).max(0)
        };
        let left = [
            rest("input", "input_tokens"),
            rest("cache_write", "cache_creation_input_tokens"),
            rest("cache_read", "cache_read_input_tokens"),
            rest("out", "output_tokens"),
        ];
        let more = if left == [0; 4] {
            Some(0.0)
        } else {
            crate::telemetry::job_cost(prices, model, &usage_of_counts(&left))
        };
        let known = main + parts.iter().flatten().sum::<f64>() + more.unwrap_or(0.0);
        let whole = more.is_some() && parts.iter().all(Option::is_some);
        return Cost::of(known, whole, Source::Prices);
    }
    if sub["cache_read"].is_i64() {
        let usage = json!({"input_tokens": sub["input"], "cache_creation_input_tokens": sub["cache_write"],
            "cache_read_input_tokens": sub["cache_read"], "output_tokens": sub["out"]});
        let more = crate::telemetry::job_cost(prices, model, &usage);
        return Cost::of(main + more.unwrap_or(0.0), more.is_some(), Source::Prices);
    }
    // An older job whose subagents' split is not known.
    match engine(true) {
        Cost { known: None, .. } => Cost::of(main, false, Source::Prices),
        c => c,
    }
}

/// What a job cost, only when all of it is known.
#[cfg(test)]
pub fn money(prices: &[Value], j: &Job) -> Option<f64> {
    Some(cost_of(prices, j)).filter(|c| c.complete)?.known
}

/// The model a job ran: the one its engine reported (Codex names it only
/// in its session file, crate::codex_session), else the job's own, which
/// can be a tier's word such as `default` that only the engine resolves.
/// A known model with no price leaves the job unpriced: a price for
/// `default` must not keep charging an old rate once the engine moved on.
pub fn model_of(j: &Job) -> Value {
    ran_model(&j.data)
}

/// [`model_of`] from a job's data.
pub fn ran_model(d: &Value) -> Value {
    match &d["engine_result"]["model"] {
        Value::String(m) if !m.trim().is_empty() => json!(m),
        _ => d["model"].clone(),
    }
}

/// What job `id` cost, the same way every page counts it.
pub fn run_cost(repo: &crate::config::Repo, id: i64, started: i64) -> Result<Cost> {
    let prices = crate::telemetry::prices()?;
    Ok(
        crate::measures::jobs_between(&repo.project, started, started + 1)?
            .iter()
            .find(|j| j.id == id)
            .map(|j| cost_of(&prices, j))
            .unwrap_or_default(),
    )
}

/// The issue a job is charged to: a review's jobs count for the issue
/// reviewed (owner, 2026-11-30).
pub fn charged(j: &Job) -> Option<String> {
    j.data["parent"]
        .as_str()
        .filter(|_| j.kind == "verify")
        .map(str::to_string)
        .or_else(|| j.issue.clone())
}

/// How many log bytes one call of [`backfill`] reads at most.
const BACKFILL_BYTES: u64 = 64 * 1024 * 1024;

/// Jobs whose subagents' split was not recorded (older aiq): read it from
/// the job's log while the log still exists, a few per call (at most
/// `limit` jobs and [`BACKFILL_BYTES`]). A job recorded before aiq counted
/// subagents at all gets their tokens added to its totals too. A job whose
/// log is gone is marked so it is not tried again: its subagents' tokens
/// then all count as new tokens (an upper bound). A log that exists but
/// cannot be read now (Windows sharing) is tried again next time.
pub fn backfill(project: &str, limit: i64) -> Result<usize> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, json_extract(data, '$.log'),
                    json_type(data, '$.engine_result.subagent_tokens') IS NULL
             FROM jobs WHERE project = ?1 AND state = 'exited'
               AND json_type(data, '$.engine_result.usage') = 'object'
               AND json_extract(data, '$.engine_result.subagent_tokens.cache_read') IS NULL
               AND json_extract(data, '$.engine_result.subagent_tokens.no_log') IS NULL
               AND (json_type(data, '$.engine_result.subagent_tokens') IS NULL
                    OR json_extract(data, '$.engine_result.subagent_tokens.in') > 0)
             ORDER BY id LIMIT ?2",
        )
        .db()?;
    let todo = st
        .query_map(params![project, limit], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut read: u64 = 0;
    let mut done = 0;
    for (id, log, legacy) in &todo {
        if read >= BACKFILL_BYTES {
            break;
        }
        let path = std::path::Path::new(log.as_deref().unwrap_or(""));
        let text = if log.is_some() && path.is_file() {
            // Unreadable now (Windows sharing): try again next time.
            let Ok(t) = std::fs::read_to_string(path) else {
                continue;
            };
            read += t.len() as u64;
            Some(t)
        } else {
            None
        };
        let (key, value, add) = fill(*legacy, text.as_deref());
        db::write(&c, |c| {
            c.execute(
                "UPDATE jobs SET data = json_set(data, ?1, json(?2)),
                        tokens_in = COALESCE(tokens_in, 0) + ?3, tokens_out = COALESCE(tokens_out, 0) + ?4
                 WHERE id = ?5",
                params![key, value.to_string(), add.tokens_in(), add.out, id],
            )
            .db()?;
            Ok(())
        })?;
        done += 1;
    }
    Ok(done)
}

/// What [`backfill`] writes for one job: the JSON path, its value, and
/// the tokens to add to the job's totals. `log` is `None` when the log is
/// gone.
fn fill(legacy: bool, log: Option<&str>) -> (&'static str, Value, Sub) {
    match (log, legacy) {
        (None, true) => (
            "$.engine_result.subagent_tokens",
            json!({"no_log": true}),
            Sub::default(),
        ),
        (None, false) => (
            "$.engine_result.subagent_tokens.no_log",
            json!(true),
            Sub::default(),
        ),
        (Some(t), _) => {
            let s = subagents(t);
            let v = s.json();
            (
                "$.engine_result.subagent_tokens",
                v,
                if legacy { s } else { Sub::default() },
            )
        }
    }
}

/// Tokens and money per day (UTC days), and the costliest jobs and issues
/// (the Cost page).
pub fn cost(project: &str, from: i64) -> Result<Value> {
    let prices = crate::telemetry::prices()?;
    let mut days: BTreeMap<i64, (i64, Sum)> = BTreeMap::new();
    let mut top: Vec<Value> = Vec::new();
    let mut starts: Vec<(i64, Option<f64>)> = Vec::new();
    // Per issue: tokens, money, jobs, and its share of every gate it was in.
    let mut issues: BTreeMap<String, (i64, Sum, i64, f64)> = BTreeMap::new();
    for j in jobs(project, from)? {
        let m = cost_of(&prices, &j);
        if let Some(i) = charged(&j) {
            let e = issues.entry(i).or_default();
            e.0 += j.tokens;
            e.1.add(&m, &j);
            e.2 += 1;
        }
        starts.push((j.started, Some(j.tokens as f64)));
        let d = days.entry(j.started / DAY * DAY).or_default();
        d.0 += j.tokens;
        d.1.add(&m, &j);
        top.push(
            json!({"job": j.id, "kind": j.kind, "issue": j.issue, "tokens": j.tokens,
            "new_tokens": j.new_tokens(), "money": m.known, "money_complete": m.complete || j.tokens == 0,
            "boot": j.data["boot_tokens"], "model": model_of(&j)}),
        );
    }
    top.sort_by_key(|v| -v["tokens"].as_i64().unwrap_or(0));
    top.truncate(20);
    // A batch's gate time is shared out between its members (one rule
    // with the Gate page).
    let gates = crate::gate_times::gate_events(project, from)?;
    for (i, (secs, _, _)) in crate::gate_times::issue_shares(&gates) {
        issues.entry(i).or_default().3 += secs;
    }
    let mut per_issue: Vec<Value> = issues
        .into_iter()
        .map(|(i, (t, m, n, g))| {
            json!({"issue": i, "tokens": t, "money": m.amount(),
                "money_complete": m.complete(), "jobs": n, "gate_seconds": g})
        })
        .collect();
    per_issue.sort_by_key(|v| -v["tokens"].as_i64().unwrap_or(0));
    per_issue.truncate(20);
    Ok(json!({
        "issues": per_issue,
        "days": days.into_iter().map(|(d, (t, m))| json!({"day_ms": d, "tokens": t, "money": m.amount(), "money_complete": m.complete()})).collect::<Vec<_>>(),
        "top": top, "prices": prices,
        "tokens_at": starts,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resumed_session_is_charged_only_for_its_own_run() {
        // A rework session resumed five times (2026-12-04): the engine
        // reported 31.37, 38.54, 42.48, 42.84, 42.84 (a run that read
        // nothing) and 44.79, its running total each time.
        let s = Some("s1".to_string());
        let rows = vec![
            (1, s.clone(), Some(31.37)),
            (2, Some("other".into()), Some(2.0)),
            (3, s.clone(), Some(38.54)),
            (4, s.clone(), Some(42.48)),
            (5, s.clone(), Some(42.84)),
            (6, s.clone(), Some(42.84)),
            (7, None, Some(1.5)),
            (8, s.clone(), Some(44.79)),
            (9, Some("other".into()), Some(0.5)),
        ];
        let own = own_costs(&rows);
        let s1: f64 = [1, 3, 4, 5, 6, 8].iter().map(|i| own[i]).sum();
        assert!((s1 - 44.79).abs() < 1e-9, "{own:?}");
        assert_eq!(own[&6], 0.0);
        assert_eq!(own[&7], 1.5);
        // Lower than before: the total started again, kept whole; the run
        // after that is charged from the new total.
        assert_eq!(own[&9], 0.5);
        let reset = own_costs(&[
            (1, s.clone(), Some(10.0)),
            (2, s.clone(), Some(2.0)),
            (3, s.clone(), Some(3.0)),
        ]);
        assert_eq!((reset[&2], reset[&3]), (2.0, 1.0));
    }

    #[test]
    fn older_jobs_get_their_subagents_from_the_log_once() {
        let log = r#"{"type":"assistant","parent_tool_use_id":"t","message":{"id":"s1","usage":{"input_tokens":1,"cache_creation_input_tokens":10,"cache_read_input_tokens":100,"output_tokens":5}}}"#;
        // Recorded before subagents were counted: totals grow by them.
        let (k, v, add) = fill(true, Some(log));
        assert_eq!(k, "$.engine_result.subagent_tokens");
        assert_eq!(
            (v["in"].clone(), v["cache_read"].clone()),
            (json!(111), json!(100))
        );
        assert_eq!((add.tokens_in(), add.out), (111, 5));
        // Counted already, split missing: only the split is written.
        let (_, v, add) = fill(false, Some(log));
        assert_eq!(v["cache_read"], 100);
        assert_eq!(add, Sub::default());
        // The log is gone: marked, so it is not tried again.
        assert_eq!(
            fill(false, None).0,
            "$.engine_result.subagent_tokens.no_log"
        );
        assert_eq!(fill(true, None).1, json!({"no_log": true}));
    }

    #[test]
    fn a_publish_is_redone_only_when_refused_before_it_was_published() {
        let pubs = vec![
            (100, "A".to_string()),
            (200, "B".to_string()),
            (300, "C".to_string()),
        ];
        let refusals = vec![
            (50, "A".to_string()),
            (250, "B".to_string()),
            (10, "Z".to_string()),
        ];
        // A was refused before its publish; B only after; Z never shipped.
        assert_eq!(crate::measures::redone(&pubs, &refusals), 1);
    }

    #[test]
    fn subagent_requests_split_into_new_tokens_and_cache_reads() {
        let lines = [
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","usage":{"input_tokens":5,"cache_read_input_tokens":80000,"output_tokens":10}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"t","message":{"id":"s1","usage":{"input_tokens":5,"cache_creation_input_tokens":1000,"cache_read_input_tokens":300000,"output_tokens":20}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"t","message":{"id":"s1","usage":{"input_tokens":5,"cache_creation_input_tokens":1000,"cache_read_input_tokens":300000,"output_tokens":20}}}"#,
        ];
        let s = subagents(&lines.join("\n"));
        assert_eq!(
            s,
            Sub {
                input: 5,
                cache_write: 1000,
                cache_read: 300_000,
                out: 20,
                models: Default::default(),
            }
        );
        assert_eq!(s.json()["in"], 301_005);
    }

    #[test]
    fn a_job_stopped_after_a_result_is_priced_whole_or_not_at_all() {
        let job = |complete: bool| Job {
            id: 1,
            kind: "build".into(),
            issue: None,
            started: 0,
            ended: None,
            code: None,
            tokens: 0,
            attempt: 1,
            data: json!({"model": "sonnet", "engine_result": {"complete": complete,
                "usage": {"input_tokens": 0, "cache_read_input_tokens": 1_000_000, "output_tokens": 0}}}),
            own_cost: Some(0.5),
        };
        let prices = [json!({"model": "sonnet", "cache_read": 0.3})];
        // With a price: every request, the ones after the last result too.
        assert_eq!(money(&prices, &job(false)), Some(0.3));
        // Without one: the engine's figure misses the tail, so unknown.
        assert_eq!(money(&[], &job(false)), None);
        assert_eq!(money(&[], &job(true)), Some(0.5));
    }

    #[test]
    fn subagents_are_priced_by_their_own_model_or_left_unknown() {
        let lines = [
            r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"id":"a","model":"haiku","usage":{"cache_read_input_tokens":1000000}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"id":"a","model":"haiku","usage":{"cache_read_input_tokens":1000000}}}"#,
        ];
        let sub = subagents(&lines.join("\n")).json();
        assert_eq!(sub["models"]["haiku"]["cache_read_input_tokens"], 1_000_000);
        let job = Job {
            id: 1,
            kind: "build".into(),
            issue: None,
            started: 0,
            ended: None,
            code: None,
            tokens: 0,
            attempt: 1,
            data: json!({"model": "sonnet", "engine_result": {"complete": true, "subagent_tokens": sub,
                "usage": {"input_tokens": 0, "cache_read_input_tokens": 1_000_000, "output_tokens": 0}}}),
            own_cost: None,
        };
        let both = [
            json!({"model": "sonnet", "cache_read": 0.3}),
            json!({"model": "haiku", "cache_read": 0.1}),
        ];
        let got = money(&both, &job).unwrap();
        assert!((got - 0.4).abs() < 1e-9, "{got}");
        // The child's model has no price: the job's money is not known.
        let one = [json!({"model": "sonnet", "cache_read": 0.3})];
        assert_eq!(money(&one, &job), None);
        assert_eq!(cost_of(&one, &job).known, Some(0.3), "what is known counts");
        // One more that named no model is priced as the job, never as nothing.
        let nameless = r#"{"type":"assistant","parent_tool_use_id":"t2","message":{"id":"b","usage":{"cache_read_input_tokens":1000000}}}"#;
        let mut job = job;
        let sub = subagents(&[lines[0], nameless].join("\n")).json();
        job.data["engine_result"]["subagent_tokens"] = sub;
        let got = money(&both, &job).unwrap();
        assert!((got - 0.7).abs() < 1e-9, "{got}");
    }
}
