//! Handing the host role to an agent (`aiq migrate --to <agent>`, or the
//! dashboard's "Migrate host to this agent").
//!
//! 1. **Drain.** No new job or gate starts anywhere; running ones finish
//!    and are collected as usual.
//! 2. **Ready.** Once nothing runs, this PC copies aiq.db (`VACUUM INTO`)
//!    and stops ticking.
//! 3. **Hand over.** The agent takes the copy, every branch of each
//!    project (a git bundle: main, task branches), and the device list
//!    (`remotes.cfg`), plus a new token for this PC.
//! 4. **Swap.** The agent starts `aiq serve --lan` and `aiq run` and is the
//!    host; this PC's `aiq run` becomes its agent with that token.
//!
//! The state is kv `*/migrate`: `{to, state, ...}` with state `draining`,
//! `ready`, `done` or `failed`. `aiq migrate --cancel` ends a drain.

use crate::client::Host;
use crate::db;
use crate::error::{AiqError, Result};
use crate::events::now_i64;
use crate::output::Output;
use crate::serve::{Here, Req};
use serde_json::{Value, json};
use std::net::IpAddr;

const KEY: &str = "migrate";

fn get() -> Result<Value> {
    let c = db::open()?;
    Ok(db::kv_get(&c, "*", KEY)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null))
}

fn put(v: &Value) -> Result<()> {
    let c = db::open()?;
    db::kv_set(&c, "*", KEY, &v.to_string())
}

/// The state, without the token.
pub fn state() -> Result<Value> {
    let mut v = get()?;
    if let Some(o) = v.as_object_mut() {
        o.remove("token");
    }
    Ok(v)
}

/// Why nothing new may start: the host role is being handed over.
pub fn holding() -> Result<Option<String>> {
    let v = get()?;
    Ok(
        matches!(v["state"].as_str(), Some("draining" | "ready" | "done")).then(|| {
            format!(
                "handing the host role to {} (aiq migrate --cancel to stop that)",
                v["to"].as_str().unwrap_or("?")
            )
        }),
    )
}

/// This PC has handed the host role over: nothing may write here any more.
pub fn handed_over() -> Result<bool> {
    Ok(matches!(get()?["state"].as_str(), Some("ready" | "done")))
}

/// The new host, its certificate and this PC's token for it, once done.
pub fn moved() -> Result<Option<(String, String, String)>> {
    let v = get()?;
    if v["state"] != "done" {
        return Ok(None);
    }
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    Ok(Some((s("addr"), s("token"), s("fingerprint"))))
}

pub fn draining_to(name: &str) -> Result<bool> {
    let v = get()?;
    Ok(v["to"] == name && matches!(v["state"].as_str(), Some("draining" | "ready")))
}

/// Starts handing the host role to `to`.
pub fn start(to: &str) -> Result<Value> {
    let now = get()?;
    if matches!(now["state"].as_str(), Some("draining" | "ready")) {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "already handing the host role to {}",
                now["to"].as_str().unwrap_or("?")
            ),
        )
        .next("aiq migrate --cancel"));
    }
    let m = crate::machines::agent(to)?.ok_or_else(|| {
        AiqError::new("NOT_FOUND", format!("no agent '{to}'")).next("aiq machines")
    })?;
    if m["online"] != true {
        return Err(AiqError::new("REFUSED", format!("{to} is offline"))
            .next(format!("start aiq agent on {to}, then try again")));
    }
    if !m["fingerprint"].is_string() {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "{to} has no certificate of its own, so other PCs could not reach it as the host"
            ),
        )
        .next(format!(
            "on {to}: powershell -File tools\\make-cert.ps1, then restart aiq agent"
        )));
    }
    let names: Vec<String> = crate::home::projects()?
        .into_iter()
        .map(|p| p.name)
        .collect();
    let missing: Vec<&String> = names
        .iter()
        .filter(|n| {
            !m["projects_ok"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == n.as_str()))
        })
        .collect();
    if !missing.is_empty() {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "{to} cannot serve {}: its checks did not pass",
                missing
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
        .next(format!("on {to}: aiq agent --check ...")));
    }
    let v = json!({"to": to, "state": "draining", "started": now_i64(),
        "from": crate::machines::this_pc()});
    put(&v)?;
    Ok(v)
}

/// `aiq migrate --to <agent> | --cancel | (nothing: the state)`.
pub fn cmd_migrate(to: Option<&str>, cancel: bool) -> Result<Output> {
    if cancel {
        let v = get()?;
        if v["state"] == "done" {
            return Err(AiqError::new(
                "REFUSED",
                "the host role was already handed over",
            ));
        }
        put(&Value::Null)?;
        return Ok(Output::new(
            json!({"migrate": null}),
            "no handover: this PC stays the host",
        ));
    }
    if let Some(to) = to {
        let v = start(to)?;
        return Ok(Output::new(
            v,
            format!(
                "handing the host role to {to}: no new work starts; once running jobs end, {to} takes over"
            ),
        ));
    }
    let v = state()?;
    let t = match v["state"].as_str() {
        Some(s) => format!(
            "handing the host role to {}: {s}",
            v["to"].as_str().unwrap_or("?")
        ),
        None => "this PC is the host; no handover".to_string(),
    };
    Ok(Output::new(json!({"migrate": v}), t))
}

/// Nothing runs: no engine job, gate or agent task.
fn idle() -> Result<bool> {
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE state IN ('starting', 'running', 'exited')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| AiqError::new("DB", e.to_string()))?;
    let tasks = crate::machines::tasks()?
        .iter()
        .filter(|t| matches!(t["state"].as_str(), Some("waiting" | "running")))
        .count();
    Ok(n == 0 && tasks == 0)
}

fn snapshot() -> Result<std::path::PathBuf> {
    let dir = crate::home::dir()?.join("migrate");
    std::fs::create_dir_all(&dir)?;
    let f = dir.join("aiq.db");
    let _ = std::fs::remove_file(&f);
    let c = db::open()?;
    c.execute("VACUUM INTO ?1", [f.to_string_lossy().to_string()])
        .map_err(|e| AiqError::new("DB", format!("could not copy aiq.db: {e}")))?;
    Ok(f)
}

/// What a poll tells agent `name` about a handover; moves a finished
/// drain to `ready` (the copy is made then).
pub fn for_agent(name: &str) -> Result<Value> {
    let mut v = get()?;
    if v["to"] != name {
        return Ok(Value::Null);
    }
    if v["state"] == "draining" && idle()? {
        snapshot()?;
        v["state"] = json!("ready");
        v["token"] = json!(crate::tls::random_hex(16)?);
        put(&v)?;
    }
    Ok(json!({"state": v["state"], "to": v["to"]}))
}

pub fn host_route(
    h: &Here,
    req: &Req,
    name: &str,
    rest: &[&str],
    peer: IpAddr,
) -> Result<crate::agent_host::Reply> {
    use crate::agent_host::Reply;
    let v = get()?;
    if v["to"] != name || !matches!(v["state"].as_str(), Some("ready" | "done")) {
        return Err(AiqError::new("REFUSED", "no handover to this PC is ready"));
    }
    match (req.method.as_str(), rest) {
        ("GET", ["db"]) => Ok(Reply::Bytes(std::fs::read(
            crate::home::dir()?.join("migrate").join("aiq.db"),
        )?)),
        ("GET", ["git", project]) => {
            let (_, path) = crate::serve::projects(h.repo())?
                .into_iter()
                .find(|(n, _)| n == project)
                .ok_or_else(|| AiqError::new("NOT_FOUND", format!("no project {project}")))?;
            let haves: Vec<String> = crate::agent_host::query(&req.path, "have")
                .unwrap_or("")
                .split(',')
                .map(str::to_string)
                .collect();
            let f = crate::home::dir()?
                .join("migrate")
                .join(format!("{project}.bundle"));
            if !crate::sync::bundle_branches(&path, &haves, &f)? {
                return Ok(Reply::Bytes(Vec::new()));
            }
            Ok(Reply::Bytes(std::fs::read(&f)?))
        }
        ("GET", ["heads", project]) => {
            let (_, path) = crate::serve::projects(h.repo())?
                .into_iter()
                .find(|(n, _)| n == project)
                .ok_or_else(|| AiqError::new("NOT_FOUND", format!("no project {project}")))?;
            let heads = crate::sync::heads(&path)?;
            Ok(Reply::Json(json!({"heads": heads})))
        }
        ("GET", ["remotes"]) => {
            let me = v["from"].as_str().unwrap_or("host").to_string();
            let token = v["token"].as_str().unwrap_or("");
            let p = crate::home::dir()?.join("remotes.cfg");
            let mut text: String = std::fs::read_to_string(&p)
                .unwrap_or_default()
                .lines()
                .filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != me))
                .map(|l| format!("{l}\n"))
                .collect();
            text.push_str(&format!(
                "{me} = {}\n",
                crate::sha256::hex(token.as_bytes())
            ));
            Ok(Reply::Json(json!({"remotes": text, "old_host": me})))
        }
        ("POST", ["done"]) => {
            let b: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let mut v = v;
            let port = b["lan_port"].as_u64().unwrap_or(7421);
            v["state"] = json!("done");
            v["addr"] = json!(format!("{peer}:{port}"));
            v["fingerprint"] = b["fingerprint"].clone();
            v["ended"] = json!(now_i64());
            put(&v)?;
            Ok(Reply::Json(json!({"ok": true})))
        }
        ("POST", ["failed"]) => {
            let b: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            put(
                &json!({"to": name, "state": "failed", "reason": b["reason"], "ended": now_i64()}),
            )?;
            Ok(Reply::Json(json!({"ok": true})))
        }
        _ => Err(AiqError::new("NOT_FOUND", "no such route")),
    }
}

/// The agent's half: takes aiq.db, the branches and the device list, then
/// becomes the host. A failure is reported, and the old host carries on.
pub fn take_over(host: &Host, lan_port: u16) -> Result<Output> {
    crate::console::say(
        crate::console::Tone::Plain,
        &format!("aiq agent: taking over the host role from {}", host.addr),
    );
    match receive(host) {
        Ok(()) => {}
        Err(e) => {
            let _ = host.json(
                "POST",
                "/agent/migrate/failed",
                &json!({"reason": e.message}),
            );
            return Err(e);
        }
    }
    let fp = crate::tls::own_fingerprint();
    host.json(
        "POST",
        "/agent/migrate/done",
        &json!({"lan_port": lan_port, "fingerprint": fp}),
    )?;
    become_host(lan_port)
}

fn get_bytes(host: &Host, path: &str) -> Result<Vec<u8>> {
    let a = host.send("GET", path, &[])?;
    if a.code != 200 {
        return Err(crate::client::refused(&a, path));
    }
    Ok(a.body)
}

fn receive(host: &Host) -> Result<()> {
    let home = crate::home::dir()?;
    // The branches first: a project that cannot take them stops the
    // handover before anything here changes.
    for p in crate::home::projects()? {
        let repo = crate::config::Repo::discover(&p.path)?;
        let haves = crate::sync::haves(&repo.root)?.join(",");
        let b = get_bytes(host, &format!("/agent/migrate/git/{}?have={haves}", p.name))?;
        if !b.is_empty() {
            let f = home.join("tmp").join(format!("migrate-{}.bundle", p.name));
            if let Some(d) = f.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&f, &b)?;
            crate::sync::fetch_branches(&repo.root, &f)?;
            let _ = std::fs::remove_file(&f);
        }
        let heads = host.json(
            "GET",
            &format!("/agent/migrate/heads/{}", p.name),
            &json!({}),
        )?;
        let branches: Vec<(String, String)> = heads["heads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_str()?.to_string())))
            .collect();
        let trees = crate::git::worktrees(&repo.root)?;
        for (branch, sha) in branches {
            let full = format!("refs/heads/{branch}");
            match trees
                .iter()
                .find(|w| w.branch.as_deref() == Some(full.as_str()))
            {
                Some(w) => {
                    let r = crate::git::run(&w.path, &["merge", "--ff-only", "-q", &sha])?;
                    if !r.ok {
                        return Err(AiqError::new(
                            "REFUSED",
                            format!(
                                "{} has {branch} checked out and it cannot move to the host's {branch} ({})",
                                w.path.display(),
                                r.stderr
                            ),
                        )
                        .next(format!("commit or clean {}, then migrate again", w.path.display())));
                    }
                }
                None => {
                    crate::git::ok(&repo.root, &["update-ref", &full, &sha])?;
                }
            }
        }
    }
    let db = get_bytes(host, "/agent/migrate/db")?;
    let r = host.json("GET", "/agent/migrate/remotes", &json!({}))?;
    let stamp = now_i64();
    for f in ["aiq.db", "aiq.db-wal", "aiq.db-shm", "remotes.cfg"] {
        let p = home.join(f);
        if p.exists() {
            std::fs::rename(&p, home.join(format!("{f}.before-host-{stamp}")))?;
        }
    }
    std::fs::write(home.join("aiq.db"), db)?;
    std::fs::write(
        home.join("remotes.cfg"),
        r["remotes"].as_str().unwrap_or(""),
    )?;
    Ok(())
}

/// Serves the dashboard (`aiq serve --lan`, on a thread of this process)
/// and runs `aiq run` here: this PC is the host now.
fn become_host(lan_port: u16) -> Result<Output> {
    let list = crate::home::projects()?;
    let first = list
        .first()
        .ok_or_else(|| AiqError::config("no project is registered on this PC"))?;
    let here = crate::config::Repo::discover(&first.path)?;
    let port = lan_port.saturating_sub(1).to_string();
    let lp = lan_port.to_string();
    crate::console::say(
        crate::console::Tone::Plain,
        &format!("aiq agent: this PC is the host now (dashboard on port {port}, LAN {lp})"),
    );
    std::thread::spawn(move || {
        let lan = crate::serve::LanOpts {
            lan: true,
            lan_port: Some(&lp),
            bind: None,
            follow: false,
        };
        if let Err(e) = crate::serve::cmd_serve(&here, None, Some(&port), &lan) {
            crate::console::say(
                crate::console::Tone::Bad,
                &format!("aiq agent: the dashboard did not start: {}", e.message),
            );
        }
    });
    let mut projects = Vec::new();
    for p in &list {
        let repo = crate::config::Repo::discover(&p.path)?;
        let cfg = crate::config::Config::load(&repo, None)?;
        let _ = crate::install::cmd_install(&repo, &cfg);
        projects.push((repo, cfg));
    }
    crate::tick::cmd_run(&projects, None, None, None, false, true)
}
