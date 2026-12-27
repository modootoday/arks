//! `arks serve` with a certificate: each listener offers the protocols that it speaks.

mod own_server;

use own_server::Server;
use rustls::pki_types::{CertificateDer, ServerName};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

/// The server, the port of its Git listener and the one of its forge listener.
fn serve(dir: &Path) -> (Server, u16, u16) {
    let program = env!("CARGO_BIN_EXE_arks");
    let made = Command::new(program)
        .args(["init", "-q", "--bare", "r.git"])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(made.success());
    let (mut server, git) = Server::on_free_port(|git| {
        let mut command = Command::new(program);
        command
            .args(["serve", "--no-ssh", "--tls-cert", "cert.pem"])
            .args(["--tls-key", "key.pem", "--forge-data", "data"])
            .args(["--listen", &format!("127.0.0.1:{git}")])
            .args(["--forge-listen", "127.0.0.1:0"])
            .arg("r.git")
            .current_dir(dir)
            .env("HOME", dir)
            .env("ARKS_SERVE_CONFIG", dir.join("serve.conf"));
        command
    });
    let forge = server.address_after("arks forge API listening on https://");
    (server, git, forge.port())
}

/// Offer `alpn`; the protocol that was agreed on and the answer to an HTTP/1.1 request.
fn ask(port: u16, cert: &CertificateDer<'static>, alpn: &[&str]) -> (Option<String>, String) {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.as_bytes().to_vec()).collect();
    let name = ServerName::try_from("localhost").unwrap();
    let conn = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
    let mut tls = rustls::StreamOwned::new(conn, TcpStream::connect(("127.0.0.1", port)).unwrap());
    tls.conn.complete_io(&mut tls.sock).unwrap();
    let agreed = tls.conn.alpn_protocol();
    let agreed = agreed.map(|p| String::from_utf8_lossy(p).into_owned());
    if agreed.as_deref() == Some("h2") {
        return (agreed, String::new());
    }
    tls.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = Vec::new();
    // The server may end the connection without a TLS close.
    let _ = tls.read_to_end(&mut answer);
    (agreed, String::from_utf8_lossy(&answer).into_owned())
}

#[test]
fn the_forge_api_offers_http_1_only() {
    let dir = tempfile::tempdir().unwrap();
    let made = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    std::fs::write(dir.path().join("cert.pem"), made.cert.pem()).unwrap();
    std::fs::write(dir.path().join("key.pem"), made.key_pair.serialize_pem()).unwrap();
    let cert = made.cert.der().clone();
    let (_server, git, forge) = serve(dir.path());

    for alpn in [&["h2", "http/1.1"][..], &["http/1.1"], &[]] {
        let (agreed, answer) = ask(forge, &cert, alpn);
        let expected = (!alpn.is_empty()).then_some("http/1.1");
        assert_eq!(agreed.as_deref(), expected, "{alpn:?}");
        assert!(answer.starts_with("HTTP/1.1 200"), "{alpn:?}: {answer:?}");
    }
    let (agreed, _) = ask(git, &cert, &["h2", "http/1.1"]);
    assert_eq!(agreed.as_deref(), Some("h2"));
}
