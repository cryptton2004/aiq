//! `aiq agent --host <address:port> --token <t> --fingerprint <sha256:...>`:
//! this PC joins the host's `aiq serve --lan` and runs the jobs and gate
//! steps the host hands it, in its own clones. The host keeps the only
//! aiq.db and decides everything.
//!
//! Before it takes any work it checks this PC (git, aiq's version, each
//! project's clone, its ait, the engines and the gate's programs, claude's
//! sign-in) and prints what is missing, with what to run. A project whose
//! checks fail is not served; with none left it stops (exit 7). `--check`
//! only prints the checks.

use crate::client::Host;
use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::output::Output;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Opts<'a> {
    pub host: &'a str,
    pub token: &'a str,
    pub fingerprint: &'a str,
    pub slots: Option<&'a str>,
    pub lan_port: Option<&'a str>,
    pub check: bool,
}

/// One line of the check list.
fn item(name: &str, ok: bool, detail: &str, fix: &str) -> Value {
    json!({"name": name, "ok": ok, "detail": detail, "fix": fix})
}

/// Runs `prog args` and waits up to `secs`; `None` when it cannot start or
/// does not end in time.
fn run_for(prog: &str, args: &[&str], dir: &Path, secs: u64) -> Option<std::process::Output> {
    let mut child = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let began = Instant::now();
    loop {
        if child.try_wait().ok()?.is_some() {
            return child.wait_with_output().ok();
        }
        if began.elapsed() > Duration::from_secs(secs) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Is `prog` a file, or on PATH (with Windows' program extensions)?
pub fn found(prog: &str, base: &Path) -> bool {
    let p = Path::new(prog);
    if prog.contains('/') || prog.contains('\\') {
        return if p.is_absolute() {
            p.is_file()
        } else {
            base.join(p).is_file()
        };
    }
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into())
            .split(';')
            .map(|e| e.to_lowercase())
            .chain([String::new()])
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .any(|d| exts.iter().any(|e| d.join(format!("{prog}{e}")).is_file()))
    })
}

/// git 2.38 or later (aiq's merges need `merge-tree --write-tree`).
fn git_ok(v: &str) -> bool {
    let n: Vec<u32> = v
        .split_whitespace()
        .nth(2)
        .unwrap_or("")
        .split('.')
        .take(2)
        .filter_map(|x| x.parse().ok())
        .collect();
    matches!(n.as_slice(), [a, b] if (*a, *b) >= (2, 38))
}

fn check_git() -> Value {
    let v = run_for("git", &["--version"], Path::new("."), 20)
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    match v {
        Some(v) if git_ok(&v) => item("git", true, &v, ""),
        Some(v) => item(
            "git",
            false,
            &v,
            "install git 2.38 or later (Git for Windows)",
        ),
        None => item(
            "git",
            false,
            "not found",
            "install Git for Windows and put it on PATH",
        ),
    }
}

/// claude's own sign-in report (`claude auth status`).
fn check_claude(prog: &str, dir: &Path) -> Value {
    let o = run_for(prog, &["auth", "status"], dir, 30);
    let v: Value = o
        .as_ref()
        .map(|o| serde_json::from_slice(&o.stdout).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    if v["loggedIn"] == true {
        item("claude sign-in", true, "signed in", "")
    } else {
        item(
            "claude sign-in",
            false,
            "claude is not signed in on this PC",
            "open a terminal and run: claude   (then /login), or claude auth login",
        )
    }
}

/// ait answers a read from a database on this PC.
fn own_db(ait: &[String], dir: &Path) -> bool {
    ait.split_first().is_some_and(|(prog, rest)| {
        let mut a: Vec<&str> = rest.iter().map(String::as_str).collect();
        a.extend(["activity", "--limit", "1", "--json"]);
        run_for(prog, &a, dir, 30).is_some_and(|o| o.status.success())
    })
}

/// The checks of one host project on this PC, prefixed with its name.
fn check_project(p: &Value) -> (Vec<Value>, bool) {
    let name = p["name"].as_str().unwrap_or("");
    let label = |s: &str| format!("{name}: {s}");
    let mut out = Vec::new();
    let reg = crate::home::projects()
        .ok()
        .and_then(|l| l.into_iter().find(|x| x.name == name));
    let Some(reg) = reg else {
        out.push(item(
            &label("clone"),
            false,
            "not registered on this PC",
            &format!("clone the repository, then: aiq project add <its folder> --name {name}"),
        ));
        return (out, false);
    };
    let loaded = Repo::discover(&reg.path).and_then(|r| Config::load(&r, None).map(|c| (r, c)));
    let (repo, cfg) = match loaded {
        Ok(x) => x,
        Err(e) => {
            out.push(item(
                &label("clone"),
                false,
                &e.message,
                "fix the clone, or register the right folder with aiq project add",
            ));
            return (out, false);
        }
    };
    out.push(item(
        &label("clone"),
        true,
        &repo.root.to_string_lossy(),
        "",
    ));
    let ait = crate::ait::resolve(&repo, &cfg)
        .map(|(w, _)| w)
        .unwrap_or_default();
    let v = ait
        .split_first()
        .and_then(|(prog, rest)| {
            let mut a: Vec<&str> = rest.iter().map(String::as_str).collect();
            a.extend(["version", "--json"]);
            run_for(prog, &a, &repo.root, 30)
        })
        .filter(|o| o.status.success())
        .map(|o| serde_json::from_slice::<Value>(&o.stdout).unwrap_or(Value::Null));
    match v {
        None => out.push(item(&label("ait"), false, "ait does not answer here",
            &format!("aiq project add {} --ait <path to ait.exe>", repo.root.display()))),
        Some(v) if v["mode"] == "remote" => {
            let to = v["remote"].as_str().unwrap_or("the host's ait");
            out.push(item(&label("ait"), true, &format!("sends commands to {to}"), ""));
        }
        Some(_) if own_db(&ait, &repo.root) => out.push(item(
            &label("ait"),
            true,
            "uses the database on this PC (this PC is ait's host, or AIT_DB names it)",
            "",
        )),
        Some(_) => out.push(item(&label("ait"), false,
            "ait here has no database: it must send its commands to ait's host",
            "set up ait's remote mode on this PC (ait's INSTALL.md, 'Add a second PC'): remote, remote_token_file, remote_fingerprint")),
    }
    for n in p["needs"].as_array().into_iter().flatten() {
        let prog = n["program"].as_str().unwrap_or("");
        let why = n["for"].as_str().unwrap_or("");
        if found(prog, &repo.root) {
            out.push(item(&label(prog), true, &format!("found ({why})"), ""));
            let base = Path::new(prog)
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if base == "claude" {
                let mut c = check_claude(prog, &repo.root);
                c["name"] = json!(label("claude sign-in"));
                out.push(c);
            }
        } else {
            out.push(item(
                &label(prog),
                false,
                &format!("not found on PATH ({why})"),
                &format!("install {prog} and put it on PATH"),
            ));
        }
    }
    let ok = out.iter().all(|c| c["ok"] == true);
    (out, ok)
}

/// Every check, and the host projects whose checks all pass.
fn checks(host: &Host, slots: u64, lan_port: u16) -> Result<(Vec<Value>, Vec<String>, Value)> {
    let first = host.json(
        "POST",
        "/agent/hello",
        &json!({"version": env!("CARGO_PKG_VERSION"), "slots": 0}),
    )?;
    let mut list = vec![
        item(
            "host",
            true,
            &format!(
                "{} answers and accepts this PC as '{}'",
                host.addr,
                first["name"].as_str().unwrap_or("?")
            ),
            "",
        ),
        check_git(),
    ];
    let hv = first["version"].as_str().unwrap_or("");
    let same = hv == env!("CARGO_PKG_VERSION");
    let mut v = item(
        "aiq version",
        same,
        &format!("this PC {}, host {hv}", env!("CARGO_PKG_VERSION")),
        "run aiq update on the older PC",
    );
    v["warn"] = json!(true);
    list.push(v);
    let fp = crate::tls::own_fingerprint();
    let mut t = item(
        "certificate",
        fp.is_some(),
        "this PC's own certificate (only needed to take over the host role)",
        "powershell -File tools\\make-cert.ps1   (only to take over the host role)",
    );
    t["warn"] = json!(true);
    list.push(t);
    let base_ok = list.iter().all(|c| c["ok"] == true || c["warn"] == true);
    let mut ok_projects = Vec::new();
    for p in first["projects"].as_array().into_iter().flatten() {
        let (items, ok) = check_project(p);
        list.extend(items);
        if ok && base_ok {
            ok_projects.push(p["name"].as_str().unwrap_or("").to_string());
        }
    }
    let hello = host.json(
        "POST",
        "/agent/hello",
        &json!({
            "version": env!("CARGO_PKG_VERSION"), "slots": slots, "checks": list,
            "projects_ok": ok_projects, "fingerprint": fp, "lan_port": lan_port,
        }),
    )?;
    Ok((list, ok_projects, hello))
}

fn text(list: &[Value]) -> String {
    lines(list).into_iter().map(|(_, l)| l + "\n").collect()
}

fn lines(list: &[Value]) -> Vec<crate::console::Line> {
    use crate::console::Tone;
    let mut t = Vec::new();
    for c in list {
        let (mark, tone) = if c["ok"] == true {
            ("[ok]     ", Tone::Plain)
        } else if c["warn"] == true {
            ("[note]   ", Tone::Plain)
        } else {
            ("[MISSING]", Tone::Bad)
        };
        let (name, detail) = (&c["name"], c["detail"].as_str().unwrap_or(""));
        let head = format!("{mark} {}: {detail}", name.as_str().unwrap_or(""));
        t.extend(crate::console::lines(tone, &head));
        if c["ok"] != true
            && let Some(f) = c["fix"].as_str().filter(|f| !f.is_empty())
        {
            let fix = format!("          to fix: {f}");
            t.extend(crate::console::lines(Tone::Plain, &fix));
        }
    }
    t
}

pub fn cmd_agent(o: &Opts) -> Result<Output> {
    let host = Host::new(o.host, o.token, o.fingerprint)?;
    let slots = match o.slots {
        Some(s) => s
            .parse::<u64>()
            .ok()
            .filter(|n| (1..=64).contains(n))
            .ok_or_else(|| AiqError::usage(format!("--slots {s} is not a number from 1 to 64")))?,
        None => 2,
    };
    let lan_port = match o.lan_port {
        Some(p) => p
            .parse::<u16>()
            .map_err(|_| AiqError::usage(format!("--lan-port {p} is not a port")))?,
        None => 7421,
    };
    let (list, ok, _) = checks(&host, if o.check { 0 } else { slots }, lan_port)?;
    let missing: Vec<&Value> = list
        .iter()
        .filter(|c| c["ok"] != true && c["warn"] != true)
        .collect();
    let summary =
        json!({"host": host.addr, "checks": list, "projects_ok": ok, "ready": !ok.is_empty()});
    if o.check || ok.is_empty() {
        let mut t = text(&list);
        if ok.is_empty() {
            t.push_str(
                "this PC cannot take work yet: fix the MISSING lines, then run aiq agent again\n",
            );
            let mut e = AiqError::new("CHECK_FAILED", t.trim_end().to_string())
                .next("fix the MISSING lines, then run aiq agent again");
            e.details = Some(summary);
            return Err(e);
        }
        if !missing.is_empty() {
            t.push_str("some projects are not served until their MISSING lines are fixed\n");
        }
        return Ok(Output::new(summary, t));
    }
    crate::console::err(&lines(&list));
    run(&host, slots, lan_port, &ok)
}

/// Serves the host until this PC takes the host role over (then it runs
/// as the host). The machine's run lock is held while it serves, so this
/// PC never runs `aiq run` and `aiq agent` at once.
pub fn run(host: &Host, slots: u64, lan_port: u16, ok: &[String]) -> Result<Output> {
    crate::console::say(
        crate::console::Tone::Plain,
        &format!(
            "aiq agent: serving {} for {} ({slots} slots)",
            ok.join(", "),
            host.addr
        ),
    );
    {
        let _lock =
            crate::tick::run_lock_for("aiq run or aiq agent is already running on this PC")?;
        serve(host, slots, lan_port)?;
    }
    crate::migrate::take_over(host, lan_port)
}

/// The old host's way back in: after handing its role over, its `aiq run`
/// joins the new host as an agent.
pub fn join(host: &Host, slots: u64, lan_port: u16) -> Result<Output> {
    let mut tries = 0;
    let (list, ok) = loop {
        match checks(host, slots, lan_port) {
            Ok((l, ok, _)) => break (l, ok),
            Err(e) if e.retryable && tries < 60 => {
                tries += 1;
                std::thread::sleep(Duration::from_secs(2));
            }
            Err(e) => return Err(e),
        }
    };
    crate::console::err(&lines(&list));
    if ok.is_empty() {
        return Err(
            AiqError::new("CHECK_FAILED", "this PC cannot serve the new host")
                .next("aiq agent --check ..."),
        );
    }
    run(host, slots, lan_port, &ok)
}

/// The agent loop: polls the host, runs what it is handed (each task on its
/// own thread), and hands back results; ends when the host is ready to
/// hand its role to this PC.
fn serve(host: &Host, slots: u64, lan_port: u16) -> Result<()> {
    let running: Arc<Mutex<BTreeMap<String, PathBuf>>> = Arc::default();
    let mut warned = false;
    let mut last_hello = Instant::now();
    loop {
        if last_hello.elapsed() > Duration::from_secs(300) {
            // Checks again now and then: a sign-in can lapse.
            if checks(host, slots, lan_port).is_ok() {
                last_hello = Instant::now();
            }
        }
        let ids: Vec<String> = running
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let answer = match host.json("POST", "/agent/poll", &json!({"running": ids})) {
            Ok(v) => {
                if warned {
                    crate::console::say(
                        crate::console::Tone::Plain,
                        "aiq agent: the host answers again",
                    );
                    warned = false;
                }
                v
            }
            Err(e) => {
                if !warned {
                    crate::console::say(
                        crate::console::Tone::Bad,
                        &format!("aiq agent: {} (retrying)", e.message),
                    );
                    warned = true;
                }
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };
        for id in answer["stop"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some(log) = running.lock().ok().and_then(|m| m.get(id).cloned()) {
                let _ = std::fs::write(crate::controls::stop_file(&log.to_string_lossy()), "stop");
            }
        }
        for t in answer["tasks"].as_array().into_iter().flatten() {
            let id = t["id"].as_str().unwrap_or("").to_string();
            let folder = crate::agent_run::folder(&id)?;
            if let Ok(mut m) = running.lock() {
                m.insert(id.clone(), folder.join("engine.log"));
            }
            let (h, t, r) = (host.clone(), t.clone(), Arc::clone(&running));
            std::thread::spawn(move || {
                crate::agent_run::run(&h, &t);
                if let Ok(mut m) = r.lock() {
                    m.remove(&id);
                }
            });
        }
        let m = &answer["migrate"];
        if m["state"] == "ready" && running.lock().is_ok_and(|r| r.is_empty()) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(poll_ms()));
    }
}

/// How often the agent polls (`AIQ_AGENT_POLL_MS`, else 2 s).
fn poll_ms() -> u64 {
    std::env::var("AIQ_AGENT_POLL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(crate::agent_host::POLL_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_versions() {
        assert!(git_ok("git version 2.45.1.windows.1"));
        assert!(git_ok("git version 2.38.0"));
        assert!(!git_ok("git version 2.37.9"));
        assert!(!git_ok("nonsense"));
    }
}
