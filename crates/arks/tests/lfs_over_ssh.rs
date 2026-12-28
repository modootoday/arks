//! LFS over ssh: `git-lfs-authenticate` names the address of the HTTP listener and a header, and
//! this header stores and fetches an object of a private repository.
//!
//! Source: https://github.com/git-lfs/git-lfs/blob/main/docs/api/server-discovery.md
#![cfg(unix)]

mod own_server;

use own_server::Server;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Output};

const PAYLOAD: &str = "hello\n";
/// SHA-256 of `PAYLOAD`.
const OID: &str = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";
/// The account `u` with the password `password1`.
const ACCOUNT: &str = "Basic dTpwYXNzd29yZDE=";

fn done(out: Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// The code and the body of the answer.
fn ask(at: SocketAddr, method: &str, path: &str, auth: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(at).unwrap();
    let auth = if auth.is_empty() {
        String::new()
    } else {
        format!("Authorization: {auth}\r\n")
    };
    let kind = if body.starts_with('{') {
        "application/vnd.git-lfs+json"
    } else {
        "application/x-www-form-urlencoded"
    };
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {at}\r\n{auth}Content-Type: {kind}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    let code = head.split(' ').nth(1).unwrap().parse().unwrap();
    (code, body.to_string())
}

fn key(dir: &Path, name: &str) {
    let mut keygen = Command::new("ssh-keygen");
    keygen.args(["-q", "-t", "ed25519", "-N", "", "-f", name]);
    done(keygen.current_dir(dir).output().unwrap());
}

/// The address and the header that the server names for `operation`.
fn authenticate(dir: &Path, ssh: SocketAddr, operation: &str) -> (String, String) {
    let mut command = Command::new("ssh");
    command.args(["-F", "none", "-i", "k", "-p", &ssh.port().to_string()]);
    for option in [
        "BatchMode=yes",
        "StrictHostKeyChecking=no",
        "UserKnownHostsFile=/dev/null",
        "IdentityAgent=none",
        "LogLevel=ERROR",
    ] {
        command.args(["-o", option]);
    }
    command.args(["u@127.0.0.1", "git-lfs-authenticate", "/r.git", operation]);
    let answer = done(command.current_dir(dir).output().unwrap());
    let text = |after: &str| {
        let (_, rest) = answer.split_once(after).unwrap();
        rest.split_once('"').unwrap().0.to_string()
    };
    (text("\"href\":\""), text("\"Authorization\":\""))
}

#[test]
fn the_header_from_ssh_stores_and_fetches_an_object() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let arks = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        command
            .current_dir(dir)
            .env("ARKS_PERSONALITY", "git")
            .env("ARKS_SERVE_CONFIG", dir.join("serve.conf"))
            .env("HOME", dir)
            .env_remove("ARKS_SERVE_PUBLIC_URL")
            .env_remove("ARKS_SERVE_LFS_BASE_URL");
        command
    };
    done(
        arks()
            .args(["init", "-q", "--bare", "r.git"])
            .output()
            .unwrap(),
    );
    key(dir, "host");
    key(dir, "k");
    let public = fs::read_to_string(dir.join("k.pub")).unwrap();
    fs::write(dir.join("keys"), format!("# u (k)\n{public}")).unwrap();
    let mut serve = arks();
    serve
        .args(["serve", "--no-forge", "--listen", "127.0.0.1:0"])
        .args(["--ssh-listen", "127.0.0.1:0", "--ssh-host-key", "host"])
        .args(["--authorized-keys", "keys", "r.git"]);
    let mut server = Server::start(serve);
    let ssh = server.address_after("SSH durable listen on ");

    // The system chose the port of the HTTP listener: the answer has the real one.
    let (href, _) = authenticate(dir, ssh, "download");
    let http = href.strip_prefix("http://").unwrap();
    let http = http.strip_suffix("/r.git/info/lfs").unwrap();
    let http: SocketAddr = http.parse().unwrap();
    let account = "username=u&password=password1";
    assert_eq!(ask(http, "POST", "/register", "", account).0, 303);
    let private = ask(
        http,
        "POST",
        "/settings/access",
        ACCOUNT,
        "visibility=private",
    );
    assert_eq!(private.0, 303);

    let (_, download) = authenticate(dir, ssh, "download");
    let (_, upload) = authenticate(dir, ssh, "upload");
    let batch = |auth: &str, operation: &str| {
        let size = PAYLOAD.len();
        let body =
            format!(r#"{{"operation":"{operation}","objects":[{{"oid":"{OID}","size":{size}}}]}}"#);
        ask(http, "POST", "/r.git/info/lfs/objects/batch", auth, &body)
    };
    let object = format!("/r.git/info/lfs/objects/{OID}");
    let (code, text) = batch(&upload, "upload");
    assert_eq!(code, 200, "{text}");
    assert_eq!(ask(http, "PUT", &object, &upload, PAYLOAD).0, 200);
    let (code, text) = batch(&download, "download");
    assert_eq!(code, 200, "{text}");
    assert!(text.contains(OID), "{text}");
    let fetched = ask(http, "GET", &object, &download, "");
    assert_eq!(fetched, (200, PAYLOAD.to_string()));

    assert_eq!(batch(&download, "upload").0, 401);
    assert_eq!(batch("", "download").0, 401);
}
