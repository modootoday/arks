//! The helper `own_server`: a server whose port another program takes gets a new one, one that
//! ends for another reason does not, and nothing answers on a closed port.

mod own_server;

use own_server::{ClosedPort, Server};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;

fn arks() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command.env("ARKS_PERSONALITY", "git");
    command
}

type OnPort = Box<dyn Fn(u16) -> Command>;

fn serve_http(repository: &Path) -> OnPort {
    let repository = repository.to_owned();
    Box::new(move |port| {
        let mut command = arks();
        command
            .args(["serve-http", "--listen", &format!("127.0.0.1:{port}")])
            .arg(&repository);
        command
    })
}

/// Says nothing at all when it ends.
fn daemon(dir: &Path) -> OnPort {
    let dir = format!("--base-path={}", dir.display());
    Box::new(move |port| {
        let mut command = arks();
        command
            .args(["daemon", "--listen=127.0.0.1", "--log-destination=none"])
            .args([&dir, &format!("--port={port}")]);
        command
    })
}

#[test]
fn a_server_that_loses_its_port_gets_a_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let bare = dir.path().join("r.git");
    let made = arks()
        .args(["init", "-q", "--bare"])
        .arg(&bare)
        .status()
        .unwrap();
    assert!(made.success());

    for command in [serve_http(&bare), daemon(dir.path())] {
        let mut other = None;
        let (_server, port) = Server::on_free_port(|port| {
            // Between the look at the port and the start another program takes it.
            other.get_or_insert_with(|| (TcpListener::bind(("127.0.0.1", port)).unwrap(), port));
            command(port)
        });
        assert_ne!(port, other.unwrap().1);
        TcpStream::connect(("127.0.0.1", port)).unwrap();
    }

    let (_server, port) = Server::on_free_port(serve_http(&bare));
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .write_all(b"GET /info/refs HTTP/1.1\r\nHost: r\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
}

#[test]
#[should_panic(expected = "the server ended")]
fn a_server_that_ends_for_another_reason_is_not_started_again() {
    let mut starts = 0;
    Server::on_free_port(|_| {
        starts += 1;
        assert_eq!(starts, 1, "started again");
        let mut command = arks();
        command.args(["serve-http", "--no-such-option"]);
        command
    });
}

#[test]
fn nothing_answers_on_a_closed_port() {
    let closed = ClosedPort::new();
    let why = TcpStream::connect(closed.address()).unwrap_err();
    assert_eq!(why.kind(), ErrorKind::ConnectionRefused);
    #[cfg(target_os = "linux")]
    {
        let why = TcpListener::bind(closed.address()).unwrap_err();
        assert_eq!(why.kind(), ErrorKind::AddrInUse);
        // No connect gets the port as its own and reaches itself.
        let range = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").unwrap();
        let lowest: u16 = range.split_whitespace().next().unwrap().parse().unwrap();
        assert!(closed.address().port() < lowest, "{range}");
    }
}
