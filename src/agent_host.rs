//! The host's routes for agents, on the `aiq serve --lan` listener: every
//! request carries the agent's device token (`X-Aiq-Token`, from
//! `aiq remote add <name>`), and the device's name is the machine's name.
//!
//! - `POST /agent/hello`: what the agent checked and offers; the answer
//!   lists the host's projects and what their jobs need on an agent.
//! - `POST /agent/poll`: the agent is alive; the answer hands it waiting
//!   tasks, and names tasks it must stop.
//! - `GET /agent/bundle/<task>?have=<sha>,...`: the commits a task needs.
//! - `POST /agent/file/<task>?name=<path>`: one file of a task's output.
//! - `POST /agent/done/<task>`: a task's result.
//! - `/agent/migrate/...`: handing the host role over (`src/migrate.rs`).

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::machines;
use crate::serve::{Here, Req, send};
use serde_json::{Value, json};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

/// How often agents poll, in milliseconds.
pub const POLL_MS: u64 = 2_000;

pub fn answer<S: Write>(h: &Here, s: &mut S, req: &Req, peer: IpAddr) {
    let device = req
        .header("x-aiq-token")
        .map(crate::remote::authenticate)
        .transpose()
        .ok()
        .flatten()
        .flatten();
    let Some(name) = device else {
        let e = json!({"error": {"code": "UNAUTHORIZED",
            "message": "this PC's token does not open this host (aiq remote add <name> on the host)"}});
        return send(s, 401, "application/json", "", e.to_string().as_bytes());
    };
    match route(h, req, &name, peer) {
        Ok(Reply::Json(v)) => send(s, 200, "application/json", "", v.to_string().as_bytes()),
        Ok(Reply::Bytes(b)) => send(s, 200, "application/octet-stream", "", &b),
        Err(e) => {
            let code = match e.code {
                "NOT_FOUND" => 404,
                "REFUSED" => 403,
                _ => 500,
            };
            let v = json!({"error": {"code": e.code, "message": e.message}});
            send(s, code, "application/json", "", v.to_string().as_bytes());
        }
    }
}

pub enum Reply {
    Json(Value),
    Bytes(Vec<u8>),
}

/// `?k=v&...` of a path.
pub fn query<'a>(path: &'a str, key: &str) -> Option<&'a str> {
    path.split_once('?')?
        .1
        .split('&')
        .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
}

fn body(req: &Req) -> Result<Value> {
    if req.body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&req.body).map_err(|e| AiqError::usage(format!("bad JSON: {e}")))
}

fn route(h: &Here, req: &Req, name: &str, peer: IpAddr) -> Result<Reply> {
    let path = req.path.split('?').next().unwrap_or("");
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (req.method.as_str(), parts.as_slice()) {
        ("POST", ["agent", "hello"]) => hello(h, name, &body(req)?, peer).map(Reply::Json),
        ("POST", ["agent", "poll"]) => poll(name, &body(req)?).map(Reply::Json),
        ("GET", ["agent", "bundle", id]) => bundle(name, id, query(&req.path, "have")),
        ("POST", ["agent", "file", id]) => {
            file(name, id, query(&req.path, "name").unwrap_or(""), &req.body).map(Reply::Json)
        }
        ("POST", ["agent", "done", id]) => done(name, id, &body(req)?).map(Reply::Json),
        (_, ["agent", "migrate", rest @ ..]) => {
            crate::migrate::host_route(h, req, name, rest, peer)
        }
        _ => Err(AiqError::new("NOT_FOUND", "no such route")),
    }
}

/// What every job of a project may need on an agent: its engines, the
/// gate's program and `agent_needs`.
fn needs(cfg: &Config) -> Vec<Value> {
    let first = |line: &str| crate::proc::split(line).ok()?.first().cloned();
    let mut v: Vec<Value> = Vec::new();
    let mut add = |prog: String, why: String| {
        if !v.iter().any(|x| x["program"] == prog.as_str()) {
            v.push(json!({"program": prog, "for": why}));
        }
    };
    for (k, line) in &cfg.values {
        let needed =
            k.starts_with("engine.") || k == "gate" || k == "holdout" || k == "evidence_check";
        if needed && let Some(p) = first(line) {
            add(p, k.clone());
        }
    }
    for p in cfg
        .get("agent_needs", "")
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        add(p.to_string(), "agent_needs".into());
    }
    v
}

fn hello(h: &Here, name: &str, b: &Value, peer: IpAddr) -> Result<Value> {
    let mut info = json!({"address": peer.to_string(), "draining": false});
    for k in [
        "version",
        "checks",
        "projects_ok",
        "fingerprint",
        "lan_port",
    ] {
        if !b[k].is_null() {
            info[k] = b[k].clone();
        }
    }
    if let Some(n) = b["slots"].as_u64().filter(|n| *n > 0) {
        info["slots"] = json!(n.min(64));
    }
    machines::record(name, &info)?;
    let mut projects = Vec::new();
    for (p, path) in crate::serve::projects(h.repo())? {
        let Ok(repo) = Repo::discover(&path) else {
            continue;
        };
        let cfg = Config::load(&repo, h.config_for(&p))?;
        projects.push(json!({"name": p, "main_branch": cfg.main_branch, "needs": needs(&cfg)}));
    }
    Ok(
        json!({"host": machines::this_pc(), "version": env!("CARGO_PKG_VERSION"),
        "name": name, "projects": projects, "poll_ms": POLL_MS}),
    )
}

fn poll(name: &str, b: &Value) -> Result<Value> {
    machines::record(name, &json!({"running": b["running"]}))?;
    let reported: Vec<String> = b["running"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let mut hand = Vec::new();
    let mut stop = Vec::new();
    let draining = crate::migrate::draining_to(name)?;
    for t in machines::tasks()?
        .into_iter()
        .filter(|t| t["machine"] == name)
    {
        let id = t["id"].as_str().unwrap_or("").to_string();
        match t["state"].as_str() {
            Some("waiting") if !draining => {
                if let Some(t) = machines::task_update(&id, |t| {
                    if t["state"] != "waiting" {
                        return false;
                    }
                    t["state"] = json!("running");
                    t["taken"] = json!(crate::events::now_i64());
                    true
                })? && t["state"] == "running"
                {
                    hand.push(t);
                }
            }
            Some("running") if t["stop"] == true => stop.push(id),
            Some("cancelled") if reported.contains(&id) => stop.push(id),
            _ => {}
        }
    }
    // A task the agent runs that the host no longer knows: stop it.
    for r in &reported {
        if machines::task(r)?.is_none() {
            stop.push(r.clone());
        }
    }
    Ok(json!({"tasks": hand, "stop": stop, "migrate": crate::migrate::for_agent(name)?}))
}

/// The task, if it is this agent's.
fn own(name: &str, id: &str) -> Result<Value> {
    machines::task(id)?
        .filter(|t| t["machine"] == name)
        .ok_or_else(|| AiqError::new("NOT_FOUND", format!("no task {id} for {name}")))
}

fn bundle(name: &str, id: &str, have: Option<&str>) -> Result<Reply> {
    let t = own(name, id)?;
    let spec = &t["spec"];
    let root = PathBuf::from(spec["root"].as_str().unwrap_or(""));
    let tip = spec["tip"]
        .as_str()
        .or_else(|| spec["commit"].as_str())
        .unwrap_or("");
    let haves: Vec<String> = have.unwrap_or("").split(',').map(str::to_string).collect();
    let tmp = crate::home::dir()?
        .join("tmp")
        .join(format!("out-{id}.bundle"));
    if let Some(d) = tmp.parent() {
        std::fs::create_dir_all(d)?;
    }
    if !crate::sync::bundle_commit(&root, tip, id, &haves, &tmp)? {
        return Ok(Reply::Bytes(Vec::new()));
    }
    let b = std::fs::read(&tmp)?;
    let _ = std::fs::remove_file(&tmp);
    Ok(Reply::Bytes(b))
}

/// A relative path with plain parts only (no `..`, no root, no drive).
pub fn safe_rel(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    let ok = !name.is_empty()
        && name.len() <= 200
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        && p.components().all(|c| matches!(c, Component::Normal(_)));
    ok.then(|| p.to_path_buf())
}

fn file(name: &str, id: &str, rel: &str, bytes: &[u8]) -> Result<Value> {
    let t = own(name, id)?;
    if t["state"] != "running" {
        return Ok(json!({"ignored": true}));
    }
    let rel = safe_rel(rel)
        .ok_or_else(|| AiqError::usage(format!("'{rel}' is not a plain relative file name")))?;
    let out = PathBuf::from(t["spec"]["out_dir"].as_str().unwrap_or(""));
    if out.as_os_str().is_empty() {
        return Err(AiqError::new("REFUSED", "this task takes no files"));
    }
    let to = out.join(rel);
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&to, bytes)?;
    Ok(json!({"saved": bytes.len()}))
}

fn done(name: &str, id: &str, result: &Value) -> Result<Value> {
    own(name, id)?;
    let t = machines::task_update(id, |t| {
        if t["state"] != "running" {
            return false;
        }
        t["state"] = json!("done");
        t["result"] = result.clone();
        t["ended"] = json!(crate::events::now_i64());
        true
    })?;
    Ok(json!({"state": t.map(|t| t["state"].clone())}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploaded_names_stay_inside_the_job_folder() {
        assert!(safe_rel("engine.log").is_some());
        assert!(safe_rel("results/passed-tests.txt").is_some());
        for bad in ["../x", "/etc/x", "a/../../b", "C:\\x", "", "a b", "./x"] {
            assert!(safe_rel(bad).is_none(), "{bad}");
        }
        assert_eq!(query("/a?have=x,y&name=z", "name"), Some("z"));
        assert_eq!(query("/a?have=x,y", "have"), Some("x,y"));
        assert_eq!(query("/a", "have"), None);
    }
}
