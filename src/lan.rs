//! `aiq serve --lan`: the dashboard for other devices on the home network.
//!
//! Next to the plain dashboard on 127.0.0.1, a TLS 1.3 listener (default
//! `0.0.0.0`, port `--port + 1`) serves the same page and API. Each device
//! signs in once on `/login` with its own token (`aiq remote add <name>`);
//! the token is then kept in a cookie that only this site, over HTTPS, may
//! read or send. Without a valid token nothing but the login page answers.
//! Connections from outside `lan_allow` (default: private ranges and
//! loopback) are closed without a reply. Updating aiq stays on the host.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::serve::{Here, Req, send};
use serde_json::{Value, json};
use std::fmt;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const COOKIE: &str = "aiq_device";

/// An address range such as `192.168.1.0/24` (a bare address is one host).
#[derive(Debug, Clone, PartialEq)]
pub struct Cidr {
    net: IpAddr,
    bits: u8,
}

impl Cidr {
    pub fn parse(v: &str) -> std::result::Result<Cidr, String> {
        let bad = || format!("'{v}' is not an address range such as 192.168.1.0/24");
        let (addr, bits) = match v.trim().split_once('/') {
            Some((a, b)) => (a.trim(), Some(b.trim())),
            None => (v.trim(), None),
        };
        let net: IpAddr = addr.parse().map_err(|_| bad())?;
        let max = if net.is_ipv4() { 32 } else { 128 };
        let bits = match bits {
            None => max,
            Some(b) => b.parse::<u8>().ok().filter(|b| *b <= max).ok_or_else(bad)?,
        };
        Ok(Cidr { net, bits })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        // IPv4 addresses that arrive as IPv6 (`::ffff:a.b.c.d`) count as IPv4.
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        };
        match (self.net, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.bits)).unwrap_or(0);
                u32::from(n) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.bits))
                    .unwrap_or(0);
                u128::from(n) & mask == u128::from(a) & mask
            }
            _ => false,
        }
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.net, self.bits)
    }
}

/// Private ranges and loopback; never public addresses.
fn default_allow() -> Vec<Cidr> {
    let v4 = |a, b, c, d, bits| Cidr {
        net: IpAddr::V4(Ipv4Addr::new(a, b, c, d)),
        bits,
    };
    let v6 = |a, bits| Cidr {
        net: IpAddr::V6(Ipv6Addr::new(a, 0, 0, 0, 0, 0, 0, 0)),
        bits,
    };
    vec![
        v4(10, 0, 0, 0, 8),
        v4(172, 16, 0, 0, 12),
        v4(192, 168, 0, 0, 16),
        v4(127, 0, 0, 0, 8),
        Cidr {
            net: IpAddr::V6(Ipv6Addr::LOCALHOST),
            bits: 128,
        },
        // IPv6 unique-local and link-local addresses.
        v6(0xfc00, 7),
        v6(0xfe80, 10),
    ]
}

fn allowed(list: &[Cidr], ip: IpAddr) -> bool {
    list.iter().any(|c| c.contains(ip))
}

/// A bound, ready LAN listener.
pub struct Lan {
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    allow: Vec<Cidr>,
    pub addr: SocketAddr,
    fingerprint: String,
}

impl Lan {
    /// For the first line `aiq serve` prints.
    pub fn describe(&self) -> Value {
        json!({
            "url": format!("https://{}/", self.addr),
            "port": self.addr.port(),
            "fingerprint": self.fingerprint,
            "allow": self.allow.iter().map(ToString::to_string).collect::<Vec<_>>(),
        })
    }
}

/// Reads the certificate and binds the listener, before anything is
/// printed, so a missing certificate stops `aiq serve --lan` at once.
pub fn prepare(
    repo: &Repo,
    cfg: &Config,
    bind: Option<&str>,
    lan_port: Option<&str>,
    dashboard_port: u16,
    tries: u32,
) -> Result<Lan> {
    let bind: IpAddr = match bind {
        Some(b) => b
            .parse()
            .map_err(|_| AiqError::usage(format!("--bind {b} is not an IP address")))?,
        None => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    };
    let port: u16 = match lan_port {
        Some(p) => p
            .parse()
            .map_err(|_| AiqError::usage(format!("--lan-port {p} is not a port")))?,
        // Port 0 (any free port) stays 0; otherwise the next port.
        None if dashboard_port == 0 => 0,
        None => dashboard_port
            .checked_add(1)
            .ok_or_else(|| AiqError::usage("give --lan-port: --port is 65535"))?,
    };
    let allow = match cfg.values.get("lan_allow").filter(|v| !v.trim().is_empty()) {
        None => default_allow(),
        Some(v) => v
            .split(',')
            .map(Cidr::parse)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| AiqError::config(format!("lan_allow: {e}")))?,
    };
    let tls_dir = crate::home::dir()?.join("tls");
    let file = |key: &str, name: &str| match cfg.values.get(key) {
        Some(p) => crate::git::abs(&repo.root, p),
        None => tls_dir.join(name),
    };
    let (tls, fingerprint) =
        crate::tls::server_config(&file("tls_cert", "cert.pem"), &file("tls_key", "key.pem"))?;
    let mut bound = TcpListener::bind((bind, port));
    for _ in 1..tries {
        if bound.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
        bound = TcpListener::bind((bind, port));
    }
    let listener = bound.map_err(|e| {
        AiqError::new("BUSY", format!("cannot listen on {bind}:{port}: {e}"))
            .next("aiq serve --lan --lan-port <another>")
    })?;
    let addr = listener.local_addr()?;
    Ok(Lan {
        listener,
        tls,
        allow,
        addr,
        fingerprint,
    })
}

/// The accept loop: one thread per connection, at most 32 at a time.
pub fn run(h: &Here, lan: &Lan) {
    let busy = AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for s in lan.listener.incoming() {
            let Ok(s) = s else { continue };
            let ok_peer = s.peer_addr().is_ok_and(|p| allowed(&lan.allow, p.ip()));
            if !ok_peer || busy.load(Ordering::Relaxed) >= 32 {
                // Closed without a reply.
                let _ = s.shutdown(std::net::Shutdown::Both);
                continue;
            }
            busy.fetch_add(1, Ordering::Relaxed);
            let (busy, tls) = (&busy, Arc::clone(&lan.tls));
            sc.spawn(move || {
                let _ = handle(h, s, tls);
                busy.fetch_sub(1, Ordering::Relaxed);
            });
        }
    });
}

fn handle(h: &Here, s: TcpStream, tls: Arc<rustls::ServerConfig>) -> Option<()> {
    let peer = s.peer_addr().ok()?.ip();
    // Agents send and fetch job logs and commits: longer than a page.
    s.set_read_timeout(Some(Duration::from_secs(120))).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(120))).ok()?;
    let conn = rustls::ServerConnection::new(tls).ok()?;
    let mut s = rustls::StreamOwned::new(conn, s);
    // A failed handshake or a dropped connection: nothing to answer.
    let req = crate::serve::read(&mut s, true)?;
    if req.path.starts_with("/agent/") {
        crate::agent_host::answer(h, &mut s, &req, peer);
    } else {
        answer(h, &mut s, &req);
    }
    s.conn.send_close_notify();
    s.flush().ok()
}

fn answer<S: Write>(h: &Here, s: &mut S, req: &Req) {
    let path = req.path.split('?').next().unwrap_or("");
    if path == "/login" {
        return login(s, req);
    }
    let device = cookie(req)
        .map(crate::remote::authenticate)
        .transpose()
        .ok()
        .flatten()
        .flatten();
    if device.is_none() {
        if req.method == "GET" && !path.starts_with("/api/") {
            send(s, 303, "text/plain", "Location: /login\r\n", b"sign in");
        } else {
            let e = json!({"error": {"code": "UNAUTHORIZED",
                "message": "sign in on /login with this device's token (aiq remote add <name>)"}});
            send(s, 401, "application/json", "", e.to_string().as_bytes());
        }
        return;
    }
    if path.starts_with("/api/update") && path != "/api/update/latest" {
        let e = json!({"error": {"code": "REFUSED",
            "message": "updating aiq is done on the host PC (aiq update or its dashboard)"}});
        send(s, 403, "application/json", "", e.to_string().as_bytes());
        return;
    }
    // A POST must come from the page itself: its Origin (if sent) is this
    // very site, and the cookie is SameSite=Strict besides.
    let origin_ok = match (req.header("origin"), req.header("host")) {
        (None, _) => true,
        (Some(o), Some(host)) => o == format!("https://{host}"),
        (Some(_), None) => false,
    };
    // The update routes are refused above, so nothing here restarts aiq.
    let _ = crate::serve::respond(h, s, req, origin_ok);
}

/// The device token from the `aiq_device` cookie.
fn cookie(req: &Req) -> Option<&str> {
    req.header("cookie")?.split(';').find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == COOKIE).then_some(v.trim())
    })
}

/// `GET /login` shows the form; `POST /login` (`token=...`) checks the
/// token and keeps it in a cookie for a year.
fn login<S: Write>(s: &mut S, req: &Req) {
    if req.method != "POST" {
        return send(s, 200, "text/html; charset=utf-8", "", page("").as_bytes());
    }
    let body = String::from_utf8_lossy(&req.body);
    let token: String = body
        .split('&')
        .find_map(|kv| kv.strip_prefix("token="))
        .unwrap_or("")
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    match crate::remote::authenticate(&token) {
        Ok(Some(_)) => {
            let set = format!(
                "Location: /\r\nSet-Cookie: {COOKIE}={token}; Path=/; Max-Age=31536000; \
                 Secure; HttpOnly; SameSite=Strict\r\n"
            );
            send(s, 303, "text/plain", &set, b"signed in");
        }
        _ => {
            let p = page("That token does not open this dashboard.");
            send(s, 401, "text/html; charset=utf-8", "", p.as_bytes());
        }
    }
}

fn page(error: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>aiq: sign in</title>\
<style>body{{font-family:system-ui,sans-serif;max-width:28rem;margin:3rem auto;padding:0 1rem}}\
input{{font:inherit;width:100%;box-sizing:border-box;padding:.5rem;margin:.5rem 0}}\
button{{font:inherit;padding:.5rem 1rem}}.e{{color:#b00}}</style></head><body>\
<h1>aiq dashboard</h1><p>Type this device's token. Make one on the host PC with \
<code>aiq remote add &lt;name&gt;</code>.</p><p class=\"e\">{error}</p>\
<form method=\"post\" action=\"/login\"><input name=\"token\" autocomplete=\"off\" autofocus>\
<button>Sign in</button></form></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn default_allow_is_private_ranges_and_loopback_only() {
        let d = default_allow();
        for ok in [
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.49",
            "127.0.0.1",
            "::1",
            "::ffff:192.168.1.20",
            "fd12:3456::1",
            "fe80::1",
        ] {
            assert!(allowed(&d, ip(ok)), "{ok} should be allowed");
        }
        for bad in [
            "8.8.8.8",
            "172.32.0.1",
            "192.169.0.1",
            "::ffff:8.8.8.8",
            "2001:db8::1",
        ] {
            assert!(!allowed(&d, ip(bad)), "{bad} should be refused");
        }
    }

    #[test]
    fn configured_ranges() {
        let one = [Cidr::parse("192.168.1.0/24").unwrap()];
        assert!(allowed(&one, ip("192.168.1.255")));
        assert!(!allowed(&one, ip("192.168.2.1")));
        let host = [Cidr::parse("10.0.0.7").unwrap()];
        assert!(allowed(&host, ip("10.0.0.7")));
        assert!(!allowed(&host, ip("10.0.0.8")));
        assert_eq!(
            Cidr::parse(" 10.0.0.0/8 ").unwrap().to_string(),
            "10.0.0.0/8"
        );
        for bad in ["10.0.0.0/33", "::/129", "host/8", "10.0.0/8", ""] {
            assert!(Cidr::parse(bad).is_err(), "{bad}");
        }
    }
}
