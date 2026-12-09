//! Product in-process TLS terminate helpers (operator-supplied PEM).
//!
//! Used by `arks serve` HTTP (and exported for forge cohost). Design bar:
//! [[sot:root/arks-claimed-residual-gates]] B9. Ops reverse-proxy remains valid
//! but does not by itself satisfy B9. Never spawns openssl/git/gh.

use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;

/// Load a rustls `ServerConfig` from operator-supplied PEM cert + key paths.
pub fn load_server_config(
    cert_path: impl AsRef<Path>,
    key_path: impl AsRef<Path>,
) -> Result<Arc<ServerConfig>, String> {
    // arks uses rustls's ring provider intentionally for zero-CMake/NASM 8-target portability.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let certs = load_certs(cert_path.as_ref())?;
    let key = load_private_key(key_path.as_ref())?;
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("tls ServerConfig: {e}"))?;
    // Advertise HTTP/2 (h2) with HTTP/1.1 fallback so RFC 9113 clients negotiate h2
    // while HTTP/1.1 peers continue negotiating http/1.1 cleanly.
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn load_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    use rustls::pki_types::pem::PemObject;
    let f = File::open(path).map_err(|e| format!("tls cert open {}: {e}", path.display()))?;
    let mut reader = BufReader::new(f);
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_reader_iter(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("tls cert parse {}: {e}", path.display()))?;
    if certs.is_empty() {
        return Err(format!("tls cert PEM empty: {}", path.display()));
    }
    Ok(certs)
}

fn load_private_key(path: &Path) -> Result<PrivateKeyDer<'static>, String> {
    use rustls::pki_types::pem::PemObject;
    let f = File::open(path).map_err(|e| format!("tls key open {}: {e}", path.display()))?;
    let mut reader = BufReader::new(f);
    PrivateKeyDer::from_pem_reader(&mut reader)
        .map_err(|e| format!("tls key parse {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Write a fresh self-signed `localhost` certificate + key (test-only; no tracked PEMs).
    fn temp_pems(dir: &std::path::Path) -> (PathBuf, PathBuf) {
        let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("rcgen self-signed");
        let crt = dir.join("localhost.crt.pem");
        let key = dir.join("localhost.key.pem");
        std::fs::write(&crt, ck.cert.pem()).unwrap();
        std::fs::write(&key, ck.key_pair.serialize_pem()).unwrap();
        (crt, key)
    }

    #[test]
    fn load_server_config_rejects_missing() {
        let err = load_server_config("/no/such/cert.pem", "/no/such/key.pem").unwrap_err();
        assert!(err.contains("tls cert open"), "{err}");
    }

    #[test]
    fn load_server_config_from_testdata_pems() {
        let dir = tempfile::tempdir().unwrap();
        let (crt, key) = temp_pems(dir.path());
        let cfg = load_server_config(&crt, &key).expect("load generated PEMs");
        assert_eq!(
            cfg.alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        );
    }
}
