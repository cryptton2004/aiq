//! The agent's side of the LAN link: HTTPS requests to the host's
//! `aiq serve --lan`, trusting only the host's pinned certificate and
//! sending this PC's device token (`aiq remote add <name>` on the host).

use crate::error::{AiqError, Result};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

/// Where the host is and how to reach it.
#[derive(Clone)]
pub struct Host {
    /// `host:port`, as typed (`192.168.1.49:7421`).
    pub addr: String,
    pub token: String,
    tls: Arc<rustls::ClientConfig>,
}

/// One answer: the status code and the body.
pub struct Answer {
    pub code: u16,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    /// The host's error message, for a refusal.
    pub fn message(&self) -> String {
        let v = self.json();
        v["error"]["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| {
                String::from_utf8_lossy(&self.body)
                    .chars()
                    .take(300)
                    .collect()
            })
    }
}

impl Host {
    pub fn new(addr: &str, token: &str, fingerprint: &str) -> Result<Host> {
        if !addr.contains(':') {
            return Err(AiqError::usage(format!(
                "--host {addr} needs a port: <address>:<port>, for example 192.168.1.49:7421"
            )));
        }
        let fingerprint = crate::tls::parse_fingerprint(fingerprint)?;
        let token: String = token
            .trim()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        if token.is_empty() {
            return Err(AiqError::usage(
                "--token is empty: make one on the host with aiq remote add <name>",
            ));
        }
        Ok(Host {
            addr: addr.to_string(),
            token,
            tls: crate::tls::client_config(&fingerprint)?,
        })
    }

    /// One request. An unreachable host or a wrong certificate is an error
    /// (retryable for the first); any HTTP answer is returned as it is.
    pub fn send(&self, method: &str, path: &str, body: &[u8]) -> Result<Answer> {
        let unreachable = |e: String| {
            AiqError::new(
                "UNREACHABLE",
                format!("cannot reach the host at {}: {e}", self.addr),
            )
            .retryable()
            .next("check that aiq serve --lan runs on the host and that the address is right")
        };
        let sock = self
            .addr
            .to_socket_addrs()
            .map_err(|e| unreachable(e.to_string()))?
            .next()
            .ok_or_else(|| unreachable("no address".into()))?;
        let tcp = TcpStream::connect_timeout(&sock, Duration::from_secs(5))
            .map_err(|e| unreachable(e.to_string()))?;
        tcp.set_read_timeout(Some(Duration::from_secs(300)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(300)))?;
        let name = rustls::pki_types::ServerName::try_from("aiq-host")
            .map_err(|e| AiqError::config(format!("TLS name: {e}")))?;
        let conn = rustls::ClientConnection::new(Arc::clone(&self.tls), name)
            .map_err(|e| AiqError::config(format!("TLS setup failed: {e}")))?;
        let mut s = rustls::StreamOwned::new(conn, tcp);
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nX-Aiq-Token: {}\r\n\
             Content-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.addr,
            self.token,
            body.len()
        );
        let wrote = s
            .write_all(head.as_bytes())
            .and_then(|()| s.write_all(body));
        if let Err(e) = wrote.and_then(|()| s.flush()) {
            return Err(tls_or(e, &self.addr, unreachable));
        }
        let mut raw = Vec::new();
        // The host ends with close_notify; a plain close also ends the answer.
        if let Err(e) = s.read_to_end(&mut raw)
            && raw.is_empty()
        {
            return Err(tls_or(e, &self.addr, unreachable));
        }
        parse(&raw).ok_or_else(|| {
            AiqError::new(
                "PROTOCOL",
                format!("the answer from {} was not understood", self.addr),
            )
        })
    }

    /// A JSON request that must answer 200; anything else is an error with
    /// the host's message.
    pub fn json(&self, method: &str, path: &str, body: &Value) -> Result<Value> {
        let a = self.send(method, path, body.to_string().as_bytes())?;
        if a.code != 200 {
            return Err(refused(&a, path));
        }
        Ok(a.json())
    }
}

/// The error for an answer other than 200.
pub fn refused(a: &Answer, path: &str) -> AiqError {
    match a.code {
        401 | 403 => AiqError::config(format!("the host refused this PC's token: {}", a.message()))
            .next("make a token on the host with aiq remote add <name>, then pass it with --token"),
        _ => AiqError::new(
            "REFUSED",
            format!("the host answered {} to {path}: {}", a.code, a.message()),
        ),
    }
}

fn tls_or(e: std::io::Error, addr: &str, unreachable: impl Fn(String) -> AiqError) -> AiqError {
    let text = e.to_string();
    if text.contains("certificate") || text.contains("Certificate") {
        AiqError::config(format!(
            "the certificate of {addr} does not match --fingerprint: {text}"
        ))
        .next("copy the fingerprint aiq serve --lan prints on the host")
    } else {
        unreachable(text)
    }
}

fn parse(raw: &[u8]) -> Option<Answer> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&raw[..end]);
    let code = head.split_whitespace().nth(1)?.parse().ok()?;
    let mut body = raw[end + 4..].to_vec();
    let len = head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case("content-length")
            .then(|| v.trim().parse::<usize>().ok())
            .flatten()
    });
    if let Some(n) = len {
        body.truncate(n);
    }
    Some(Answer { code, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read_by_their_length() {
        let a = parse(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}junk").unwrap();
        assert_eq!(a.code, 200);
        assert_eq!(a.body, b"{}");
        assert!(parse(b"garbage").is_none());
        assert!(Host::new("10.0.0.1", "t", &"a".repeat(64)).is_err());
        assert!(Host::new("10.0.0.1:7421", " ", &"a".repeat(64)).is_err());
    }
}
