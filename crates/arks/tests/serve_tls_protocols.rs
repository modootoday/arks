//! `arks serve` with a certificate: each listener offers the protocols that it speaks.

use rustls::pki_types::{CertificateDer, ServerName};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.local_addr().unwrap().port()
}

fn serve(dir: &Path, git: u16, forge: u16) -> Server {
    let program = env!("CARGO_BIN_EXE_arks");
    let made = Command::new(program)
        .args(["init", "-q", "--bare", "r.git"])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(made.success());
    let child = Command::new(program)
        .args(["serve", "--no-ssh", "--tls-cert", "cert.pem"])
        .args(["--tls-key", "key.pem", "--forge-data", "data"])
        .args(["--listen", &format!("127.0.0.1:{git}")])
        .args(["--forge-listen", &format!("127.0.0.1:{forge}")])
        .arg("r.git")
        .current_dir(dir)
        .env("HOME", dir)
        .env("ARKS_SERVE_CONFIG", dir.join("serve.conf"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Server(child)
}

fn connect(port: u16) -> TcpStream {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(stream) => return stream,
            Err(e) => assert!(Instant::now() < end, "port {port}: {e}"),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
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
    let mut tls = rustls::StreamOwned::new(conn, connect(port));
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
    let (git, forge) = (free_port(), free_port());
    let _server = serve(dir.path(), git, forge);

    for alpn in [&["h2", "http/1.1"][..], &["http/1.1"], &[]] {
        let (agreed, answer) = ask(forge, &cert, alpn);
        let expected = (!alpn.is_empty()).then_some("http/1.1");
        assert_eq!(agreed.as_deref(), expected, "{alpn:?}");
        assert!(answer.starts_with("HTTP/1.1 200"), "{alpn:?}: {answer:?}");
    }
    let (agreed, _) = ask(git, &cert, &["h2", "http/1.1"]);
    assert_eq!(agreed.as_deref(), Some("h2"));
}
