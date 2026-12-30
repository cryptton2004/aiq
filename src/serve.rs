//! `aiq serve [--port n]` (design §5, §13, slice S8): the dashboard, on
//! 127.0.0.1 only. One page (`dashboard.html`, built in) with four views
//! (Bridge, Waits on me, Work, Project settings) over a small JSON API:
//!
//! - `GET /api/projects`, `GET /api/<project>/{bridge,waits,work,settings}`,
//!   `GET /api/<project>/job/<n>`;
//! - `POST /api/<project>/action` with `{"do": ...}`: delegate,
//!   clean_room, auto_promote, pause, resume, answer, allow, promote, drop,
//!   fix_link. Every action is the same code path as its command and is an
//!   event. A POST must come from the page itself (same origin, and the
//!   `X-Aiq` header a cross-site form cannot set).
//!
//! Plain std networking, one thread per request; a request that stalls is
//! dropped after 10 s. With `--lan` the same page and API are also served
//! to other devices over TLS, behind a device token (`src/lan.rs`).

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::output::Output;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

// The page is split to keep each file short: the main page, then the
// machines panel, the plan usage, the charts, a gate's steps and All
// settings.
const PAGE: &str = concat!(
    include_str!("dashboard.html"),
    "<script>\n",
    include_str!("dashboard_machines.js"),
    include_str!("dashboard_plan.js"),
    include_str!("dashboard_charts.js"),
    include_str!("dashboard_gate.js"),
    include_str!("dashboard_settings.js"),
    "</script>\n</body>\n</html>\n"
);

/// The projects the dashboard shows: the registry, else the repository it
/// was started in.
pub fn projects(here: &Repo) -> Result<Vec<(String, PathBuf)>> {
    let mut list: Vec<(String, PathBuf)> = crate::home::projects()?
        .into_iter()
        .map(|p| (p.name, p.path))
        .collect();
    if !list.iter().any(|(n, _)| *n == here.project) {
        list.insert(0, (here.project.clone(), here.root.clone()));
    }
    Ok(list)
}

/// The server's own project, the `--config` it was started with, and the
/// ports it listens on.
pub struct Here<'a> {
    repo: &'a Repo,
    config: Option<&'a str>,
    port: u16,
    lan_port: Option<u16>,
}

impl Here<'_> {
    pub fn repo(&self) -> &Repo {
        self.repo
    }

    /// The `--config` aiq serve was started with, for its own project.
    pub fn config_for(&self, name: &str) -> Option<&str> {
        if name == self.repo.project {
            self.config
        } else {
            None
        }
    }
}

/// `read`: a GET, which may use the repository's location from a minute
/// ago; an action asks git again.
fn open(h: &Here, name: &str, read: bool) -> Result<(Repo, Config)> {
    let here = h.repo;
    let (_, path) = projects(here)?
        .into_iter()
        .find(|(n, _)| n == name)
        .ok_or_else(|| AiqError::new("NOT_FOUND", format!("no project '{name}'")))?;
    let repo = discover(&path, read)?;
    // Loaded again for each request: dashboard settings apply at once.
    let explicit = if name == here.project { h.config } else { None };
    let cfg = Config::load(&repo, explicit)?;
    Ok((repo, cfg))
}

/// A project's repository. Where it is (two git starts) is asked of git
/// at most once a minute for a read: the page asks for two or more views
/// of the same project at once, and each git start costs tens of ms on
/// Windows. Its registration (name, ait) is read again every time.
fn discover(path: &std::path::Path, read: bool) -> Result<Repo> {
    type Found = HashMap<PathBuf, (Instant, Repo)>;
    static FOUND: OnceLock<Mutex<Found>> = OnceLock::new();
    let found = FOUND.get_or_init(|| Mutex::new(HashMap::new()));
    let kept = found.lock().ok().and_then(|m| {
        m.get(path)
            .filter(|(at, _)| read && at.elapsed() < Duration::from_secs(60))
            .map(|(_, r)| r.clone())
    });
    if let Some(mut r) = kept {
        r.register()?;
        return Ok(r);
    }
    let r = Repo::discover(path)?;
    if let Ok(mut m) = found.lock() {
        m.insert(path.to_path_buf(), (Instant::now(), r.clone()));
    }
    Ok(r)
}

/// The options of `aiq serve` past `--port`.
pub struct LanOpts<'a> {
    pub lan: bool,
    pub lan_port: Option<&'a str>,
    pub bind: Option<&'a str>,
    /// Restart on the new exe when this one's file is replaced (`aiq serve`
    /// itself; not a dashboard started inside another command).
    pub follow: bool,
}

pub fn cmd_serve(
    here: &Repo,
    config: Option<&str>,
    port: Option<&str>,
    o: &LanOpts,
) -> Result<Output> {
    if !o.lan && (o.lan_port.is_some() || o.bind.is_some()) {
        return Err(AiqError::usage("--lan-port and --bind go with --lan"));
    }
    let port: u16 = match port {
        Some(p) => p
            .parse()
            .map_err(|_| AiqError::usage(format!("--port {p} is not a port")))?,
        None => 7420,
    };
    // After an update the new aiq takes over the same port: the old one
    // exits right after answering, so it waits for the port briefly.
    let tries = if std::env::var_os("AIQ_SERVE_RETRY").is_some() {
        50
    } else {
        1
    };
    let mut bound = TcpListener::bind(("127.0.0.1", port));
    for _ in 1..tries {
        if bound.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
        bound = TcpListener::bind(("127.0.0.1", port));
    }
    let l = bound.map_err(|e| {
        AiqError::new("BUSY", format!("cannot listen on 127.0.0.1:{port}: {e}"))
            .next("aiq serve --port <another>")
    })?;
    let addr = l.local_addr()?;
    let url = format!("http://{addr}/");
    let lan = if o.lan {
        let cfg = Config::load(here, config)?;
        Some(crate::lan::prepare(
            here, &cfg, o.bind, o.lan_port, port, tries,
        )?)
    } else {
        None
    };
    let h = Here {
        repo: here,
        config,
        port: addr.port(),
        lan_port: lan.as_ref().map(|l| l.addr.port()),
    };
    // The first line says where it listens (tests and scripts read it).
    let mut first = json!({"url": url});
    if let Some(l) = &lan {
        first["lan"] = l.describe();
    }
    println!("{first}");
    let _ = std::io::stdout().flush();
    crate::ait::enable_cache();
    // Each request on its own thread: the page asks for its parts at once,
    // and a slow part does not hold up the others. At most 16 at a time.
    let busy = std::sync::atomic::AtomicUsize::new(0);
    let file = crate::installed::Exe::now()?;
    std::thread::scope(|sc| {
        if let Some(lan) = &lan {
            let h = &h;
            sc.spawn(move || crate::lan::run(h, lan));
        }
        if o.follow {
            // Any update (`aiq update`, a copied file, the panel) reaches
            // this dashboard too: it starts the new exe on the same port.
            let (h, file) = (&h, &file);
            sc.spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(5));
                    if file.replaced() || crate::installed::newer_db_and_exe() {
                        respawn(h);
                    }
                }
            });
        }
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            if busy.load(std::sync::atomic::Ordering::Relaxed) >= 16 {
                let _ = handle(&h, s);
                continue;
            }
            busy.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (h, busy) = (&h, &busy);
            sc.spawn(move || {
                let _ = handle(h, s);
                busy.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            });
        }
    });
    Ok(Output::new(json!({"url": url}), format!("served {url}")))
}

pub struct Req {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Read from the LAN listener (another device), not 127.0.0.1.
    pub lan: bool,
}

impl Req {
    /// Every value of the header `name`, in order.
    pub fn all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// One request. `lan`: from another device, where no body is larger than
/// 1 MB (uploading an aiq is for the host only).
pub fn read<S: Read>(s: &mut S, lan: bool) -> Option<Req> {
    let mut r = BufReader::new(s);
    let mut first = String::new();
    r.read_line(&mut first).ok()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = Vec::new();
    let mut len = 0usize;
    for _ in 0..100 {
        let mut l = String::new();
        r.read_line(&mut l).ok()?;
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().ok()?;
            }
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    // An uploaded aiq (the Update panel) may be larger than any JSON body.
    let max = if !lan && path.starts_with("/api/update/upload") {
        128 << 20
    } else if lan && path.starts_with("/agent/file/") {
        // An agent's job log, or the commits it made.
        512 << 20
    } else {
        1 << 20
    };
    if len > max {
        return None;
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    Some(Req {
        method,
        path,
        headers,
        body,
        lan,
    })
}

/// One answer; `extra` is more header lines, each ending in `\r\n`.
pub fn send<S: Write>(s: &mut S, code: u16, kind: &str, extra: &str, body: &[u8]) {
    let status = match code {
        200 => "OK",
        303 => "See Other",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        421 => "Misdirected Request",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

/// Whether the Host headers name this PC's own dashboard: exactly one,
/// `127.0.0.1`, `localhost` or `[::1]`, with no port or `port`.
fn local_host(hosts: &[&str], port: u16) -> bool {
    let [host] = hosts else {
        return false;
    };
    let host = host.trim().to_ascii_lowercase();
    let (name, p) = match host.rsplit_once(':') {
        Some((n, p)) if !n.is_empty() && !p.contains(']') => (n, Some(p)),
        _ => (host.as_str(), None),
    };
    matches!(name, "127.0.0.1" | "localhost" | "[::1]")
        && p.is_none_or(|p| p.parse::<u16>().ok() == Some(port))
}

fn handle(h: &Here, mut s: TcpStream) -> Option<()> {
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(10))).ok()?;
    let req = read(&mut s, false)?;
    let port = h.port;
    // A page on another site that points its own name at 127.0.0.1 (DNS
    // rebinding) sends its name as Host: it gets nothing.
    if !local_host(&req.all("host"), port) {
        send(
            &mut s,
            421,
            "text/plain",
            "",
            b"this dashboard answers only as 127.0.0.1 or localhost",
        );
        return Some(());
    }
    let origin_ok = req.header("origin").is_none_or(|o| {
        o == format!("http://127.0.0.1:{port}") || o == format!("http://localhost:{port}")
    });
    if respond(h, &mut s, &req, origin_ok) {
        drop(s);
        respawn(h);
    }
    Some(())
}

/// Answers one request: the page, or the API. `origin_ok`: the request's
/// `Origin` (if any) is the page's own. Returns whether aiq must restart
/// (after an update).
pub fn respond<S: Write>(h: &Here, s: &mut S, req: &Req, origin_ok: bool) -> bool {
    let path = req.path.split('?').next().unwrap_or("").to_string();
    let query = req.path.split_once('?').map(|(_, q)| q).unwrap_or("");
    if req.method == "GET" && (path == "/" || path == "/index.html") {
        send(s, 200, "text/html; charset=utf-8", "", PAGE.as_bytes());
        return false;
    }
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if parts.first() != Some(&"api") {
        send(s, 404, "text/plain", "", b"not found");
        return false;
    }
    if req.method == "POST" && (!origin_ok || req.header("x-aiq") != Some("1")) {
        send(s, 403, "text/plain", "", b"only the dashboard page may act");
        return false;
    }
    let range = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("range="))
        .filter(|r| matches!(*r, "24h" | "7d" | "30d" | "all"))
        .unwrap_or("24h")
        .to_string();
    // A read uses one aiq.db connection and asks git each thing once.
    let r = if req.method == "GET" {
        crate::db::shared(|| crate::git::remembered(|| route(h, req, &parts, &range)))
    } else {
        route(h, req, &parts, &range)
    };
    let restart = r.as_ref().is_ok_and(|v| v["restart"] == true);
    let (code, body) = match r {
        Ok(v) => (200, v),
        Err(e) => (
            if e.code == "NOT_FOUND" { 404 } else { 500 },
            json!({"error": {"code": e.code, "message": e.message}}),
        ),
    };
    send(s, code, "application/json", "", body.to_string().as_bytes());
    restart
}

/// Starts the (new) aiq's dashboard on the same port, then exits this one.
fn respawn(h: &Here) {
    let mut args: Vec<String> = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == "--port" || a == "--lan-port" {
            it.next();
        } else if !a.starts_with("--port=") && !a.starts_with("--lan-port=") {
            args.push(a);
        }
    }
    args.extend(["--port".to_string(), h.port.to_string()]);
    if let Some(p) = h.lan_port {
        args.extend(["--lan-port".to_string(), p.to_string()]);
    }
    let started = crate::update::current().and_then(|exe| {
        Ok(std::process::Command::new(exe)
            .args(&args)
            .env("AIQ_SERVE_RETRY", "1")
            .stdin(std::process::Stdio::null())
            .spawn()?)
    });
    if started.is_ok() {
        std::thread::sleep(Duration::from_millis(200));
        std::process::exit(0);
    }
}

fn route(h: &Here, req: &Req, parts: &[&str], range: &str) -> Result<Value> {
    match (req.method.as_str(), parts) {
        ("GET", ["api", "projects"]) => Ok(json!({"projects": projects(h.repo)?
            .iter()
            .map(|(n, p)| json!({"name": n, "path": p.to_string_lossy()}))
            .collect::<Vec<_>>()})),
        ("GET", ["api", "version"]) => crate::update::status(),
        ("GET", ["api", "machines"]) => crate::machines::view(),
        ("POST", ["api", "machines", "migrate"]) => {
            let body: Value = serde_json::from_slice(&req.body)
                .map_err(|_| AiqError::usage("the body is not JSON"))?;
            match body["to"].as_str() {
                Some(to) => crate::migrate::start(to),
                None => crate::migrate::cmd_migrate(None, true).map(|o| o.json),
            }
        }
        ("GET", ["api", "update", "latest"]) => crate::update::latest(),
        ("POST", ["api", "update"]) => {
            let body: Value = serde_json::from_slice(&req.body)
                .map_err(|_| AiqError::usage("the body is not JSON"))?;
            let mut v = crate::update::act(&body)?;
            v["restart"] = json!(v["up_to_date"] != true);
            Ok(v)
        }
        ("POST", ["api", "update", "upload"]) => {
            let mut v = crate::update::from_bytes(&req.body)?;
            v["restart"] = json!(true);
            Ok(v)
        }
        ("GET", ["api", "*", "bridge"]) => {
            let mut all = Vec::new();
            for (name, _) in projects(h.repo)? {
                let (repo, cfg) = open(h, &name, req.method == "GET")?;
                all.push(crate::views::bridge(&repo, &cfg, range)?);
            }
            Ok(json!({"all": all, "range": range}))
        }
        ("GET", ["api", p, "page", name]) => {
            let (repo, cfg) = open(h, p, req.method == "GET")?;
            crate::views_pages::page(&repo, &cfg, name, range)
        }
        ("GET", ["api", p, view]) => {
            let (repo, cfg) = open(h, p, req.method == "GET")?;
            match *view {
                "bridge" => crate::views::bridge(&repo, &cfg, range),
                // The page asks for the Bridge in two parts at once.
                "bridge_core" => crate::views::bridge_core(&repo, &cfg, range),
                "bridge_ait" => crate::views::bridge_ait(&repo, &cfg),
                "waits" => crate::views_waits::waits(&repo, &cfg),
                "work" => crate::views_work::work(&repo, &cfg),
                "settings" => crate::views_work::settings(&repo, &cfg),
                "measures" => crate::weekly::weeks(&repo, &cfg, 8),
                _ => Err(AiqError::new("NOT_FOUND", "no such view")),
            }
        }
        ("GET", ["api", p, "job", n]) => {
            let (repo, _) = open(h, p, req.method == "GET")?;
            let n: i64 = n
                .parse()
                .map_err(|_| AiqError::new("NOT_FOUND", "no such job"))?;
            crate::views::job(&repo, n)
        }
        ("POST", ["api", p, "action"]) => {
            let (repo, cfg) = open(h, p, req.method == "GET")?;
            let body: Value = serde_json::from_slice(&req.body)
                .map_err(|e| AiqError::usage(format!("bad JSON: {e}")))?;
            crate::views_work::act(&repo, &cfg, &body, req.lan)
        }
        _ => Err(AiqError::new("NOT_FOUND", "no such route")),
    }
}

#[cfg(test)]
mod tests {
    use super::local_host;

    #[test]
    fn only_this_pcs_own_names_reach_the_dashboard() {
        let ok = |h: &[&str]| local_host(h, 7420);
        for h in [
            "127.0.0.1",
            "127.0.0.1:7420",
            "LOCALHOST:7420",
            "[::1]",
            "[::1]:7420",
        ] {
            assert!(ok(&[h]), "{h}");
        }
        for h in [
            "evil.test",
            "evil.test:7420",
            "127.0.0.1:7421",
            "127.0.0.1.evil.test",
            "127.0.0.1:7420, evil.test",
            "",
        ] {
            assert!(!ok(&[h]), "{h}");
        }
        assert!(!ok(&[]), "no Host");
        assert!(!ok(&["127.0.0.1", "evil.test"]), "two Hosts");
    }
}
