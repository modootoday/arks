//! The addresses in the answer to an LFS batch request: a client stores, checks and fetches an
//! object at exactly these, for one repository and with `serve --root`.
//!
//! Source: https://github.com/git-lfs/git-lfs/blob/main/docs/api/batch.md

mod own_server;

use own_server::Server;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;

const PAYLOAD: &str = "hello\n";
/// SHA-256 of `PAYLOAD`.
const OID: &str = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";

fn arks(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("ARKS_SERVE_CONFIG", dir.join("serve.conf"))
        .env("HOME", dir)
        .env_remove("ARKS_SERVE_PUBLIC_URL")
        .env_remove("ARKS_SERVE_LFS_BASE_URL");
    command
}

/// The code and the body of the answer.
fn ask(at: SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(at).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {at}\r\n\
         Content-Type: application/vnd.git-lfs+json\r\n\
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

/// The path that the answer to a batch request names for `action`. The address is one of the
/// server that was asked.
fn path_for(at: SocketAddr, repository: &str, operation: &str, action: &str) -> String {
    let size = PAYLOAD.len();
    let body =
        format!(r#"{{"operation":"{operation}","objects":[{{"oid":"{OID}","size":{size}}}]}}"#);
    let batch = format!("{repository}/info/lfs/objects/batch");
    let (code, answer) = ask(at, "POST", &batch, &body);
    assert_eq!(code, 200, "{batch}: {answer}");
    let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
    let address = answer["objects"][0]["actions"][action]["href"]
        .as_str()
        .unwrap_or_else(|| panic!("no address for {action}: {answer}"));
    let path = address.strip_prefix(&format!("http://{at}"));
    path.unwrap_or_else(|| panic!("{address} is not at {at}"))
        .to_string()
}

/// Store, check and fetch an object in each of `repositories`, at the addresses in the answers.
fn stores_and_fetches(serve: &[&str], repositories: &[&str], public: Option<&str>) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for repository in ["s/r.git", "s/plain.git", "s/team/r.git"] {
        fs::create_dir_all(dir.join(repository)).unwrap();
        let mut init = arks(dir);
        let init = init.args(["init", "-q", "--bare", repository]).output();
        assert!(init.unwrap().status.success());
    }
    let (_server, port) = Server::on_free_port(|port| {
        let mut command = arks(dir);
        command.args(["serve", "--no-forge", "--no-ssh", "--http"]);
        command.args(["--listen", &format!("127.0.0.1:{port}")]);
        command.args(serve);
        if let Some(public) = public {
            command.env("ARKS_SERVE_PUBLIC_URL", public);
        }
        command
    });
    let at = SocketAddr::from(([127, 0, 0, 1], port));
    for repository in repositories {
        let what = format!("{serve:?} {repository} {public:?}");
        let upload = path_for(at, repository, "upload", "upload");
        assert_eq!(
            upload,
            format!("{repository}/info/lfs/objects/{OID}"),
            "{what}"
        );
        let verify = path_for(at, repository, "upload", "verify");
        assert_eq!(ask(at, "PUT", &upload, PAYLOAD).0, 200, "{what}");
        let size = PAYLOAD.len();
        let object = format!(r#"{{"oid":"{OID}","size":{size}}}"#);
        assert_eq!(ask(at, "POST", &verify, &object).0, 200, "{what}: {verify}");
        let download = path_for(at, repository, "download", "download");
        let fetched = ask(at, "GET", &download, "");
        assert_eq!(fetched, (200, PAYLOAD.to_string()), "{what}: {download}");
    }
}

#[test]
fn of_one_repository() {
    for public in [None, Some("https://git.example.com")] {
        stores_and_fetches(&["s/r.git"], &["/r.git"], public);
    }
}

#[test]
fn of_each_repository_below_a_root() {
    // As the client names them: with `.git`, without it, and in a directory of their own.
    let repositories = ["/r.git", "/plain", "/team/r.git"];
    for public in [None, Some("https://git.example.com")] {
        stores_and_fetches(&["--root", "s"], &repositories, public);
    }
}
