//! The machines aiq runs on: this PC (the host, which keeps the only aiq.db)
//! and the agents that joined it with `aiq agent` (design: several PCs).
//!
//! Both live in aiq.db's `kv`: `*machines/<name>` is what an agent said in
//! its last hello and when it was last seen; `*tasks/<id>` is one piece of
//! work handed to an agent (an engine job, or a gate step) with its state:
//! `waiting` (not yet taken), `running`, `done` (with its result) or
//! `cancelled`. The host decides everything; an agent only runs what it is
//! handed and reports back.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::now_i64;
use crate::output::Output;
use rusqlite::params;
use serde_json::{Value, json};

const MACHINES: &str = "*machines";
const TASKS: &str = "*tasks";
/// An agent not seen this long is offline (it polls every few seconds).
pub const ONLINE_MS: i64 = 30_000;
/// A task an agent took and then stopped reporting on for this long is lost.
const LOST_MS: i64 = 90_000;

/// [`LOST_MS`]; tests shorten it with `AIQ_TEST_LOST_MS`.
pub fn lost_ms() -> i64 {
    std::env::var("AIQ_TEST_LOST_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(LOST_MS)
}

/// This PC's name, as other machines see it.
pub fn this_pc() -> String {
    ["AIQ_MACHINE", "COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .map(|v| {
            v.chars()
                .filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c))
                .take(32)
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "host".to_string())
}

fn rows(c: &rusqlite::Connection, project: &str) -> Result<Vec<Value>> {
    let mut st = c
        .prepare("SELECT value FROM kv WHERE project = ?1 ORDER BY key")
        .db()?;
    let v = st
        .query_map(params![project], |r| r.get::<_, String>(0))
        .db()?
        .filter_map(|r| r.ok())
        .filter_map(|s| serde_json::from_str::<Value>(&s).ok())
        .collect();
    Ok(v)
}

/// Every agent that ever said hello, with `online` set.
pub fn agents() -> Result<Vec<Value>> {
    let c = db::open()?;
    let now = now_i64();
    let mut all = rows(&c, MACHINES)?;
    let tasks = rows(&c, TASKS)?;
    for m in &mut all {
        let name = m["name"].as_str().unwrap_or("").to_string();
        m["online"] = json!(now - m["seen"].as_i64().unwrap_or(0) < ONLINE_MS);
        m["busy"] = json!(
            tasks
                .iter()
                .filter(|t| t["machine"] == name.as_str() && active(t))
                .count()
        );
    }
    Ok(all)
}

pub fn agent(name: &str) -> Result<Option<Value>> {
    Ok(agents()?.into_iter().find(|m| m["name"] == name))
}

/// An agent's hello (or a poll's `touch`): its record, merged.
pub fn record(name: &str, info: &Value) -> Result<()> {
    let c = db::open()?;
    db::write(&c, |c| {
        let mut m = db::kv_get(c, MACHINES, name)?
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_else(|| json!({"name": name, "first_seen": now_i64()}));
        if let Some(o) = info.as_object() {
            for (k, v) in o {
                m[k] = v.clone();
            }
        }
        m["name"] = json!(name);
        m["seen"] = json!(now_i64());
        db::kv_set(c, MACHINES, name, &m.to_string())
    })
}

/// Forgets an agent (`aiq machines forget <name>`).
fn forget(name: &str) -> Result<bool> {
    let c = db::open()?;
    let n = c
        .execute(
            "DELETE FROM kv WHERE project = ?1 AND key = ?2",
            params![MACHINES, name],
        )
        .db()?;
    Ok(n > 0)
}

fn active(t: &Value) -> bool {
    matches!(t["state"].as_str(), Some("waiting" | "running"))
}

/// Hands a new task to `machine`; returns its id.
pub fn task_new(machine: &str, project: &str, kind: &str, spec: Value) -> Result<String> {
    let id = crate::tls::random_hex(8)?;
    let now = now_i64();
    let t = json!({"id": id, "machine": machine, "project": project, "kind": kind,
        "state": "waiting", "created": now, "spec": spec});
    let c = db::open()?;
    db::write(&c, |c| {
        // Finished tasks are kept a day, for the dashboard.
        let mut st = c
            .prepare("SELECT key, value FROM kv WHERE project = ?1")
            .db()?;
        let old: Vec<String> = st
            .query_map(params![TASKS], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .db()?
            .filter_map(|r| r.ok())
            .filter(|(_, v)| {
                serde_json::from_str::<Value>(v).is_ok_and(|t| {
                    !active(&t) && now - t["created"].as_i64().unwrap_or(0) > 86_400_000
                })
            })
            .map(|(k, _)| k)
            .collect();
        drop(st);
        for k in old {
            c.execute(
                "DELETE FROM kv WHERE project = ?1 AND key = ?2",
                params![TASKS, k],
            )
            .db()?;
        }
        db::kv_set(c, TASKS, &id, &t.to_string())
    })?;
    Ok(id)
}

pub fn task(id: &str) -> Result<Option<Value>> {
    let c = db::open()?;
    Ok(db::kv_get(&c, TASKS, id)?.and_then(|s| serde_json::from_str(&s).ok()))
}

/// Changes a task in one write; `f` returns false to leave it as it was.
pub fn task_update(id: &str, f: impl FnOnce(&mut Value) -> bool) -> Result<Option<Value>> {
    let c = db::open()?;
    db::write(&c, |c| {
        let Some(mut t) = db::kv_get(c, TASKS, id)?.and_then(|s| serde_json::from_str(&s).ok())
        else {
            return Ok(None);
        };
        if f(&mut t) {
            db::kv_set(c, TASKS, id, &t.to_string())?;
        }
        Ok(Some(t))
    })
}

pub fn tasks() -> Result<Vec<Value>> {
    let c = db::open()?;
    rows(&c, TASKS)
}

/// The online agents that serve `project` (their checks passed for it).
pub(crate) fn serving(project: &str) -> Result<Vec<Value>> {
    Ok(agents()?
        .into_iter()
        .filter(|m| {
            m["online"] == true
                && m["draining"] != true
                && m["projects_ok"]
                    .as_array()
                    .is_some_and(|p| p.iter().any(|x| x == project))
        })
        .collect())
}

/// The serving agents whose engine does not refuse its account: the ones
/// engine jobs may go to (a gate needs no engine).
fn answering(project: &str) -> Result<Vec<Value>> {
    let mut all = serving(project)?;
    let mut held = Vec::new();
    for m in &all {
        held.push(crate::account::hold_on(m["name"].as_str().unwrap_or(""))?.is_some());
    }
    let mut held = held.into_iter();
    all.retain(|_| !held.next().unwrap_or(false));
    Ok(all)
}

/// How many worker slots the agent `name` offers.
pub fn slots_of(name: &str) -> Result<u64> {
    Ok(agents()?
        .iter()
        .find(|m| m["name"] == name)
        .and_then(|m| m["slots"].as_u64())
        .unwrap_or(1))
}

fn free(m: &Value) -> usize {
    let slots = m["slots"].as_u64().unwrap_or(0) as usize;
    let free = slots.saturating_sub(m["busy"].as_u64().unwrap_or(0) as usize);
    // An account hold there that is due takes one job, its test.
    match crate::account::test_due(m["name"].as_str().unwrap_or("")) {
        Ok(true) => free.min(1),
        _ => free,
    }
}

/// Worker slots the agents add for `project`: their free slots, plus the
/// engine jobs of this project they run now.
pub fn remote_slots(project: &str) -> Result<usize> {
    let free: usize = answering(project)?.iter().map(free).sum();
    let mine = tasks()?
        .iter()
        .filter(|t| t["project"] == project && t["kind"] == "job" && active(t))
        .count();
    Ok(free + mine)
}

/// Where a new engine job of `project` runs: `None` here (while this PC
/// has room under the project's `workers` and the machine-wide cap), else
/// the serving agent with the most free slots.
pub fn place_job(repo: &Repo, cfg: &Config, job: i64) -> Result<Option<String>> {
    let c = db::open()?;
    let local = |sql: &str, p: &dyn rusqlite::ToSql| -> Result<usize> {
        let n: i64 = c.query_row(sql, params![p, job], |r| r.get(0)).db()?;
        Ok(usize::try_from(n).unwrap_or(0))
    };
    const MINE: &str =
        "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND id != ?2 AND kind != 'gate'
        AND state IN ('starting', 'running') AND json_extract(data, '$.machine') IS NULL";
    const ALL: &str = "SELECT COUNT(*) FROM jobs WHERE ?1 = ?1 AND id != ?2
        AND state IN ('starting', 'running') AND json_extract(data, '$.machine') IS NULL";
    let own = cfg.num("workers")? as usize;
    let room = local(MINE, &repo.project)? < own
        && crate::project::machine_cap()?.is_none_or(|cap| local(ALL, &1).is_ok_and(|n| n < cap));
    if room {
        return Ok(None);
    }
    Ok(answering(&repo.project)?
        .into_iter()
        .filter(|m| free(m) > 0)
        .max_by_key(free)
        .and_then(|m| m["name"].as_str().map(str::to_string)))
}

/// Where the next gate of `project` runs. `gate_machines = any` (the
/// default): on an idle serving agent while this PC runs engine jobs, else
/// here; `agents`: on an idle serving agent whenever there is one; `host`:
/// always here.
pub fn place_gate(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    let mode = cfg.get("gate_machines", "any");
    match mode.as_str() {
        "host" => return Ok(None),
        "any" => {
            let c = db::open()?;
            let here: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM jobs WHERE kind != 'gate' AND state IN ('starting', 'running')
                     AND json_extract(data, '$.machine') IS NULL",
                    [],
                    |r| r.get(0),
                )
                .db()?;
            if here == 0 {
                return Ok(None);
            }
        }
        "agents" => {}
        other => {
            return Err(AiqError::config(format!(
                "gate_machines = {other}: use any, agents or host"
            )));
        }
    }
    Ok(serving(&repo.project)?
        .into_iter()
        .find(|m| m["busy"] == 0 && free(m) > 0)
        .and_then(|m| m["name"].as_str().map(str::to_string)))
}

/// The machines as the dashboard and `aiq machines` show them: this PC
/// first, then each agent.
pub fn view() -> Result<Value> {
    let c = db::open()?;
    let local: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE state IN ('starting', 'running')
             AND json_extract(data, '$.machine') IS NULL",
            [],
            |r| r.get(0),
        )
        .db()?;
    let mut list = vec![json!({"name": this_pc(), "role": "host", "online": true,
        "busy": local, "version": env!("CARGO_PKG_VERSION")})];
    for mut m in agents()? {
        m["role"] = json!("agent");
        let missing: Vec<Value> = m["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["ok"] == false)
            .cloned()
            .collect();
        m["missing"] = json!(missing);
        list.push(m);
    }
    Ok(json!({"machines": list, "migrate": crate::migrate::state()?}))
}

/// `aiq machines [forget <name>]`.
pub fn cmd_machines(sub: &[String]) -> Result<Output> {
    if let Some(s) = sub.first() {
        if s != "forget" {
            return Err(AiqError::usage("machines [forget <name>]"));
        }
        let name = sub
            .get(1)
            .ok_or_else(|| AiqError::usage("machines forget <name>"))?;
        if !forget(name)? {
            return Err(
                AiqError::new("NOT_FOUND", format!("no agent '{name}'")).next("aiq machines")
            );
        }
        return Ok(Output::new(
            json!({"forgotten": name}),
            format!("forgot {name}; it comes back if it says hello again"),
        ));
    }
    let v = view()?;
    let mut t = String::new();
    for m in v["machines"].as_array().into_iter().flatten() {
        let state = if m["role"] == "host" {
            "host (this PC)".to_string()
        } else if m["online"] == true {
            format!(
                "agent, online, {} of {} slots busy",
                m["busy"],
                m["slots"].as_u64().unwrap_or(0)
            )
        } else {
            "agent, offline".to_string()
        };
        t.push_str(&format!("{} {state}\n", m["name"].as_str().unwrap_or("?")));
        for x in m["missing"].as_array().into_iter().flatten() {
            t.push_str(&format!(
                "  missing: {} ({})\n",
                x["name"].as_str().unwrap_or(""),
                x["fix"].as_str().unwrap_or("")
            ));
        }
    }
    if let Some(s) = v["migrate"]["state"].as_str() {
        t.push_str(&format!(
            "handing the host role to {}: {s}\n",
            v["migrate"]["to"].as_str().unwrap_or("?")
        ));
    }
    Ok(Output::new(v, t))
}
