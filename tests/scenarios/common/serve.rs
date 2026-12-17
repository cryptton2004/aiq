//! `aiq serve` in the scenarios: the server, a plain HTTP client, and an
//! HTTPS client for `--lan` (rustls, trusting exactly one certificate, as a
//! browser told to trust it).

use super::{T, TIMEOUT};
use serde_json::Value;
use std::io::Read;
use std::process::{Child, Stdio};

/// `aiq serve --port 0` on the test repository, stopped when dropped.
pub struct Server {
    child: Child,
    pub port: u16,
    /// The first line `aiq serve` printed.
    pub first: Value,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl T {
    pub fn serve(&self) -> Server {
        self.serve_with(&[])
    }

    /// `aiq serve --port 0` with more options (`--lan`).
    pub fn serve_with(&self, more: &[&str]) -> Server {
        self.serve_env(more, &[])
    }

    /// [`T::serve_with`] with extra environment.
    pub fn serve_env(&self, more: &[&str], env: &[(&str, &str)]) -> Server {
        use std::io::BufRead;
        let c = self.cfg().to_string_lossy().to_string();
        let mut args = vec!["serve", "--port", "0", "--config", &c];
        args.extend(more);
        let mut child = self
            .aiq_cmd(&self.repo, &args, env)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::new(out);
            let mut l = String::new();
            let _ = r.read_line(&mut l);
            let _ = tx.send(l);
            // Read on: a dashboard that restarts itself prints its first
            // line again, into this same pipe.
            let _ = std::io::copy(&mut r, &mut std::io::sink());
        });
        let first = rx.recv_timeout(TIMEOUT).unwrap_or_default();
        let v: Value = serde_json::from_str(first.trim()).unwrap_or(Value::Null);
        let mut s = Server {
            child,
            port: 0,
            first: v.clone(),
        };
        let url = v["url"]
            .as_str()
            .unwrap_or_else(|| panic!("serve said: {first}"));
        s.port = url
            .trim_end_matches('/')
            .rsplit(':')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        s
    }
}

impl Server {
    /// One request; the status code and the body.
    pub fn http(&self, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
        self.http_as("127.0.0.1", method, path, headers, body)
    }

    /// [`Server::http`] with `host` as the Host header.
    pub fn http_as(
        &self,
        host: &str,
        method: &str,
        path: &str,
        headers: &str,
        body: &str,
    ) -> (u16, String) {
        use std::io::Write;
        let mut s = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(TIMEOUT)).unwrap();
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut text = String::new();
        s.read_to_string(&mut text).unwrap();
        let code = text
            .split_whitespace()
            .nth(1)
            .unwrap_or("0")
            .parse()
            .unwrap_or(0);
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or_default();
        (code, body)
    }

    pub fn json(&self, path: &str) -> Value {
        let (code, body) = self.http("GET", path, "", "");
        assert_eq!(code, 200, "GET {path}: {body}");
        serde_json::from_str(&body).unwrap()
    }

    pub fn act(&self, project: &str, body: &str) -> (u16, Value) {
        let (code, b) = self.http(
            "POST",
            &format!("/api/{project}/action"),
            "X-Aiq: 1\r\nContent-Type: application/json\r\n",
            body,
        );
        (code, serde_json::from_str(&b).unwrap_or(Value::Null))
    }
}

/// The ring provider aiq uses (deprecated in rustls 0.23.48; see src/tls.rs).
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Accepts exactly one server certificate, by its SHA-256 (as a browser
/// that was told to trust that one certificate).
#[derive(Debug)]
struct Pinned(String);

fn sha256_hex(data: &[u8]) -> String {
    let suite = rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256
        .tls13()
        .unwrap();
    let h = suite.common.hash_provider.hash(data);
    h.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

impl rustls::client::danger::ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if format!("sha256:{}", sha256_hex(end_entity.as_ref())) == self.0 {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("not the pinned certificate".into()))
        }
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let algs = ring_provider().signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(m, c, d, &algs)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let algs = ring_provider().signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(m, c, d, &algs)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        ring_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// An HTTPS answer: status code, header block and body.
pub struct Https {
    pub code: u16,
    pub head: String,
    pub body: String,
}

/// One HTTPS request to 127.0.0.1:`port`, trusting only the certificate
/// with `fingerprint` (`sha256:<hex>`).
pub fn https(
    port: u16,
    fingerprint: &str,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> Https {
    use std::io::Write;
    let provider = std::sync::Arc::new(ring_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(Pinned(fingerprint.to_string())))
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from("aiq-test").unwrap();
    let conn = rustls::ClientConnection::new(std::sync::Arc::new(cfg), name).unwrap();
    let tcp = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut s = rustls::StreamOwned::new(conn, tcp);
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = Vec::new();
    // The server ends with close_notify; a plain close also ends the answer.
    let _ = s.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    Https {
        code: head
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0),
        head: head.to_string(),
        body: body.to_string(),
    }
}
