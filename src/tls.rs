//! TLS for `aiq serve --lan` (rustls, ring backend, TLS 1.3 only), the same
//! way ait does it: the host reads a self-signed certificate and key from
//! PEM files (made by `tools/make-cert.ps1`; aiq never creates them).

use crate::error::{AiqError, Result};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::path::Path;
use std::sync::Arc;

/// `n` bytes from the operating system's secure random source, as hex.
pub fn random_hex(n: usize) -> Result<String> {
    let mut buf = vec![0u8; n];
    rustls::crypto::ring::default_provider()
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
    let provider = Arc::new(rustls::crypto::ring::default_provider());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_tokens_differ() {
        let a = random_hex(16).unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, random_hex(16).unwrap());
    }
}
