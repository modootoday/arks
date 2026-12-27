//! `arks serve ssh-smoke` diagnostic (queue unit Q21; bar in
//! [[sot:root/arks-claimed-residual-gates]] §Q21). Host-advisory twin of the Docker
//! receipt: banner check against a running `arks serve` SSH listener, the
//! `--git-pack` self-listener path, and a non-zero exit when nothing listens.

mod own_server;

use own_server::{ClosedPort, Server};
use std::process::{Command, Output};

fn arks() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    c.env("ARKS_PERSONALITY", "git");
    c
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn ssh_smoke_reports_banner_of_running_serve() {
    let dir = tempfile::tempdir().unwrap();
    let bare = dir.path().join("repo.git");
    let init = arks()
        .args(["init", "-q", "--bare", bare.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(init.status.success(), "init: {init:?}");
    let mut command = arks();
    command
        .args(["serve", "--no-http", "--no-forge"])
        .args(["--ssh-listen", "127.0.0.1:0"])
        .arg(&bare)
        .env("HOME", dir.path())
        .env("USERPROFILE", dir.path())
        .env("ARKS_SERVE_CONFIG", dir.path().join("serve.conf"));
    let mut serve = Server::start(command);
    let listen = serve.address_after("SSH durable listen on ").to_string();

    let out = arks()
        .args(["serve", "ssh-smoke", "--listen", &listen])
        .env("ARKS_SERVE_CONFIG", dir.path().join("serve.conf"))
        .output()
        .unwrap();
    let text = stdout(&out);
    assert!(out.status.success(), "{out:?}");
    assert!(text.contains("ssh_banner=ok"), "{text}");
    assert!(text.contains("banner_preview=SSH-2.0-arks"), "{text}");
    assert!(!text.contains("Missing"), "{text}");
}

#[test]
fn ssh_smoke_git_pack_reads_kexinit() {
    let dir = tempfile::tempdir().unwrap();
    let out = arks()
        .args(["serve", "ssh-smoke", "--git-pack"])
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("USERPROFILE", dir.path())
        .output()
        .unwrap();
    let text = stdout(&out);
    assert!(out.status.success(), "{out:?}");
    assert!(text.contains("server_kexinit=ok"), "{text}");
    assert!(text.contains("git_over_ssh_smoke=ok"), "{text}");
}

#[test]
fn ssh_smoke_fails_when_nothing_listens() {
    let closed = ClosedPort::new();
    let out = arks()
        .args([
            "serve",
            "ssh-smoke",
            "--listen",
            &closed.address().to_string(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("ssh_banner=none"), "{out:?}");
}
