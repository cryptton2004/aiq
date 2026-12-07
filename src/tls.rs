//! TLS for `aiq serve --lan` (rustls, ring backend, TLS 1.3 only), the same
//! way ait does it: the host reads a self-signed certificate and key from
//! PEM files (made by `tools/make-cert.ps1`; aiq never creates them).

use crate::error::{AiqError, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The ring crypto provider. rustls 0.23.48 deprecated it (no post-quantum
/// key exchange); aiq keeps it on purpose, as ait does, because TLS only
/// guards `aiq serve --lan` between the owner's own machines and the other
/// backend needs a heavier C build on Windows.
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// `n` bytes from the operating system's secure random source, as hex.
pub fn random_hex(n: usize) -> Result<String> {
    let mut buf = vec![0u8; n];
    ring_provider()
        .secure_random
        .fill(&mut buf)
        .map_err(|_| AiqError::new("INTERNAL", "no secure random source"))?;
    Ok(buf.iter().map(|x| format!("{x:02x}")).collect())
}

/// The server configuration plus the certificate's fingerprint
/// (`sha256:<64 hex>`, what a browser shows for the certificate).
pub fn server_config(cert: &Path, key: &Path) -> Result<(Arc<rustls::ServerConfig>, String)> {
    for p in [cert, key] {
        if !p.is_file() {
            return Err(AiqError::config(format!(
                "aiq serve --lan needs a TLS certificate and key; {} does not exist",
                p.display()
            ))
            .next("powershell -File tools\\make-cert.ps1   (or set tls_cert / tls_key)"));
        }
    }
    let bad = |what: &str, p: &Path, e: String| {
        AiqError::config(format!("cannot read the TLS {what} {}: {e}", p.display()))
    };
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .map_err(|e| bad("certificate", cert, e.to_string()))?
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| bad("certificate", cert, e.to_string()))?;
    let Some(first) = certs.first() else {
        return Err(bad(
            "certificate",
            cert,
            "no certificate in the file".into(),
        ));
    };
    let fp = format!("sha256:{}", crate::sha256::hex(first.as_ref()));
    let key_der = PrivateKeyDer::from_pem_file(key).map_err(|e| bad("key", key, e.to_string()))?;
    let provider = Arc::new(ring_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| AiqError::config(format!("TLS setup failed: {e}")))?
        .with_no_client_auth()
        .with_single_cert(certs, key_der)
        .map_err(|e| {
            AiqError::config(format!(
                "the TLS certificate {} and key {} do not work together: {e}",
                cert.display(),
                key.display()
            ))
        })?;
    Ok((Arc::new(cfg), fp))
}

/// `sha256:<hex>`, plain hex, any case, with or without `:` between bytes,
/// as the 64 lowercase hex characters.
pub fn parse_fingerprint(v: &str) -> Result<String> {
    let v = v.trim();
    let body = v
        .strip_prefix("sha256:")
        .or_else(|| v.strip_prefix("SHA256:"))
        .unwrap_or(v);
    let h: String = body
        .chars()
        .filter(|c| *c != ':')
        .collect::<String>()
        .to_ascii_lowercase();
    if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(h)
    } else {
        Err(AiqError::usage(
            "--fingerprint must be sha256:<64 hex characters> (aiq serve --lan prints it)",
        ))
    }
}

/// This PC's own LAN certificate (`AIQ_HOME/tls/cert.pem` and `key.pem`):
/// its fingerprint when both files are there, so it can become the host.
pub fn own_fingerprint() -> Option<String> {
    let dir = crate::home::dir().ok()?.join("tls");
    if !dir.join("key.pem").is_file() {
        return None;
    }
    let cert: PathBuf = dir.join("cert.pem");
    let first = CertificateDer::pem_file_iter(&cert).ok()?.next()?.ok()?;
    Some(format!("sha256:{}", crate::sha256::hex(first.as_ref())))
}

/// Accepts exactly one server certificate, by its SHA-256, and still checks
/// the handshake signature with that certificate's key (as ait does).
#[derive(Debug)]
struct Pinned {
    want: String,
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if crate::sha256::hex(end_entity.as_ref()) == self.want {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// An agent's TLS 1.3 client that trusts only the host's pinned certificate
/// (`fingerprint`: 64 lowercase hex characters).
pub fn client_config(fingerprint: &str) -> Result<Arc<rustls::ClientConfig>> {
    let p = Arc::new(ring_provider());
    let pinned = Arc::new(Pinned {
        want: fingerprint.to_string(),
        algs: p.signature_verification_algorithms,
    });
    let cfg = rustls::ClientConfig::builder_with_provider(p)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| AiqError::config(format!("TLS setup failed: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(pinned)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_tokens_differ() {
        let a = random_hex(16).unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, random_hex(16).unwrap());
    }

    #[test]
    fn fingerprints_parse_in_common_spellings() {
        let h = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(parse_fingerprint(&format!("sha256:{h}")).unwrap(), h);
        assert_eq!(parse_fingerprint(&h.to_ascii_uppercase()).unwrap(), h);
        let colons: Vec<String> = h
            .as_bytes()
            .chunks(2)
            .map(|c| String::from_utf8_lossy(c).to_string())
            .collect();
        assert_eq!(
            parse_fingerprint(&format!("SHA256:{}", colons.join(":"))).unwrap(),
            h
        );
        assert!(parse_fingerprint("sha256:abc").is_err());
    }
}
