//! Reading from a server that only gives files (gitprotocol-http, "dumb clients").

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{fs, thread};

fn arks(dir: &Path, args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(["-c", "user.name=n", "-c", "user.email=n@example.invalid"])
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that reads nothing may have ended already.
    let _ = child.stdin.take().unwrap().write_all(input);
    child.wait_with_output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args, b"");
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Answer one request with the file that it names, or with 404.
fn answer(stream: TcpStream, root: &Path) -> Option<()> {
    let mut input = BufReader::new(stream.try_clone().ok()?);
    let mut first = String::new();
    input.read_line(&mut first).ok()?;
    loop {
        let mut line = String::new();
        input.read_line(&mut line).ok()?;
        if line.trim().is_empty() {
            break;
        }
    }
    let path = first.split_whitespace().nth(1)?.split('?').next()?;
    let (status, body) = match fs::read(root.join(path.trim_start_matches('/'))) {
        Ok(content) => ("200 OK", content),
        Err(_) => ("404 Not Found", b"no such file\n".to_vec()),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: text/plain\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let mut stream = stream;
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(&body).ok()
}

struct Case {
    _tmp: tempfile::TempDir,
    top: PathBuf,
    /// The repository behind the server.
    work: PathBuf,
    url: String,
}

impl Case {
    /// One commit on `main`; every object is loose.
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().to_path_buf();
        let work = top.join("served");
        ok(&top, &["init", "-q", "-b", "main", "served"]);
        fs::write(work.join("f"), "one\n").unwrap();
        ok(&work, &["add", "f"]);
        ok(&work, &["commit", "-q", "-m", "one"]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/.git", listener.local_addr().unwrap());
        let root = work.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let root = root.clone();
                thread::spawn(move || answer(stream, &root));
            }
        });
        Self {
            _tmp: tmp,
            top,
            work,
            url,
        }
    }

    /// Renew the listing of the refs, and leave no list of packs.
    fn list(&self) {
        ok(&self.work, &["update-server-info"]);
        let _ = fs::remove_file(self.work.join(".git/objects/info/packs"));
    }

    fn clone(&self) -> PathBuf {
        ok(&self.top, &["clone", "-q", &self.url, "own"]);
        self.top.join("own")
    }
}

#[test]
fn clone_and_fetch_go_on_without_a_list_of_packs() {
    let case = Case::new();
    case.list();
    let own = case.clone();
    assert_eq!(ok(&own, &["log", "--format=%s"]), "one");

    ok(&case.work, &["commit", "-q", "--allow-empty", "-m", "two"]);
    case.list();
    ok(&own, &["fetch", "-q", "origin"]);
    assert_eq!(ok(&own, &["log", "--format=%s", "origin/main"]), "two\none");
    ok(&own, &["fsck"]);
}
