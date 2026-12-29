//! An answer of an `http://` server that ends before the length that the server named is an error,
//! and nothing of it is taken.
//!
//! Git behaviour: git 2.43.0 and 2.56.1 with the same steps.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["http_proxy", "all_proxy", "ALL_PROXY"] {
        c.env_remove(name);
    }
    c.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-file"))
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com");
    c
}

fn run(dir: &Path, args: &[&str]) -> Output {
    command(dir, args).output().expect("spawn arks")
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The exit code, and what stderr says.
fn ends(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = run(dir, args);
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// What the server does to the answer of a request whose first line has the text.
#[derive(Clone, Copy)]
enum Fault {
    /// It names 100 bytes more than it sends.
    Length(&'static str),
    /// It leaves out the last bytes.
    Cut(&'static str, usize),
    /// It leaves them out and names no length.
    CutWithoutLength(&'static str, usize),
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `up` behind a smart server at `/up`, and as plain files at `/files`.
struct Fixture {
    tmp: TempDir,
    _server: Server,
    address: String,
    fault: Arc<Mutex<Option<Fault>>>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        ok(dir, &["init", "-q", "-b", "main", "up"]);
        let up = dir.join("up");
        ok(&up, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ok(&up, &["branch", "aa"]);
        ok(&up, &["branch", "zz"]);
        ok(&up, &["update-server-info"]);
        let free_port = TcpListener::bind("127.0.0.1:0").unwrap();
        let listen = free_port.local_addr().unwrap().to_string();
        drop(free_port);
        let server = command(dir, &["serve-http", "--listen", &listen, "up"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let server = Server(server.unwrap());
        let deadline = Instant::now() + Duration::from_secs(20);
        while TcpStream::connect(&listen).is_err() {
            assert!(Instant::now() < deadline, "serve-http did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        let front = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = front.local_addr().unwrap().to_string();
        let fault = Arc::new(Mutex::new(None));
        let (now, files) = (fault.clone(), up.join(".git"));
        std::thread::spawn(move || {
            for client in front.incoming().flatten() {
                let _ = answer(client, &listen, &files, *now.lock().unwrap());
            }
        });
        Self {
            _server: server,
            address,
            fault,
            tmp,
        }
    }

    fn url(&self, name: &str) -> String {
        format!("http://{}/{name}", self.address)
    }

    fn set(&self, fault: Fault) {
        *self.fault.lock().unwrap() = Some(fault);
    }

    /// A clone of `up` from before its branch `new`.
    fn clone_with_new_at_the_server(&self, name: &str) -> PathBuf {
        let dir = self.tmp.path();
        ok(dir, &["clone", "-q", &self.url(name), "c"]);
        let up = dir.join("up");
        ok(&up, &["checkout", "-q", "-b", "new"]);
        ok(&up, &["commit", "-q", "--allow-empty", "-m", "two"]);
        ok(&up, &["checkout", "-q", "main"]);
        ok(&up, &["update-server-info"]);
        dir.join("c")
    }

    /// `clone` ends with 128 and this message, and leaves nothing.
    fn clone_fails(&self, name: &str, message: &str) {
        let dir = self.tmp.path();
        let (code, stderr) = ends(dir, &["clone", "-q", &self.url(name), "d"]);
        assert_eq!(code, Some(128), "{stderr}");
        assert!(stderr.contains(message), "{stderr}");
        assert!(!dir.join("d").exists());
    }

    /// `fetch` ends with 128 and this message, and changes no ref.
    fn fetch_fails(&self, repo: &Path, message: &str) {
        let before = refs(repo);
        let (code, stderr) = ends(repo, &["fetch", "-q", "origin"]);
        assert_eq!(code, Some(128), "{stderr}");
        assert!(stderr.contains(message), "{stderr}");
        assert_eq!(refs(repo), before);
    }
}

fn refs(repo: &Path) -> String {
    ok(repo, &["for-each-ref", "--format=%(refname)"])
}

fn answer(client: TcpStream, server: &str, files: &Path, fault: Option<Fault>) -> Option<()> {
    let mut from = BufReader::new(client.try_clone().ok()?);
    let mut to = client;
    let mut request = String::new();
    from.read_line(&mut request).ok()?;
    let mut head = request.clone();
    let mut length = 0;
    loop {
        let mut header = String::new();
        from.read_line(&mut header).ok()?;
        if header.trim().is_empty() {
            head.push_str("Connection: close\r\n\r\n");
            break;
        }
        let name = header.to_ascii_lowercase();
        if let Some(value) = name.strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
        if !name.starts_with("connection:") {
            head.push_str(&header);
        }
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body).ok()?;
    let path = request.split(' ').nth(1)?;
    let whole = if let Some(file) = path.strip_prefix("/files/") {
        let file = files.join(file.split('?').next()?);
        match std::fs::read(file) {
            Ok(content) => [b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), content].concat(),
            Err(_) => b"HTTP/1.1 404 Not Found\r\n\r\n".to_vec(),
        }
    } else {
        let mut server = TcpStream::connect(server).ok()?;
        server.write_all(head.as_bytes()).ok()?;
        server.write_all(&body).ok()?;
        let mut whole = Vec::new();
        server.read_to_end(&mut whole).ok()?;
        whole
    };
    let end = whole.windows(4).position(|w| w == b"\r\n\r\n")?;
    let content = &whole[end + 4..];
    let (mut named, mut sent) = (Some(content.len()), content.len());
    match fault {
        Some(Fault::Length(what)) if request.contains(what) => named = Some(content.len() + 100),
        Some(Fault::Cut(what, n)) if request.contains(what) => {
            sent = sent.saturating_sub(n);
        }
        Some(Fault::CutWithoutLength(what, n)) if request.contains(what) => {
            (named, sent) = (None, sent.saturating_sub(n));
        }
        _ => {}
    }
    let mut out = String::new();
    for line in String::from_utf8_lossy(&whole[..end]).split("\r\n") {
        let name = line.to_ascii_lowercase();
        if !name.starts_with("content-length:") && !name.starts_with("connection:") {
            out.push_str(&format!("{line}\r\n"));
        }
    }
    if let Some(named) = named {
        out.push_str(&format!("Content-Length: {named}\r\n"));
    }
    out.push_str("Connection: close\r\n\r\n");
    to.write_all(out.as_bytes()).ok()?;
    to.write_all(&content[..sent]).ok()?;
    // End the answer, then wait for the client: on Windows a socket that is closed at once can
    // reset the connection, and the client reads that in the place of the end.
    to.shutdown(Shutdown::Write).ok()?;
    to.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let _ = from.read_to_end(&mut Vec::new());
    Some(())
}

const POST_FAILED: &str =
    "error: RPC failed; curl 18 transfer closed with 100 bytes remaining to read
fatal: the remote end hung up unexpectedly";

#[test]
fn a_list_of_refs_that_ends_too_early_is_not_taken() {
    let f = Fixture::new();
    let dir = f.tmp.path();
    for name in ["up", "files"] {
        f.set(Fault::Length("info/refs"));
        let url = f.url(name);
        let message = format!(
            "fatal: unable to access '{url}/': transfer closed with 100 bytes remaining to read"
        );
        let out = run(dir, &["ls-remote", &url]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(128), "{stderr}");
        assert!(stderr.contains(&message), "{stderr}");
        assert!(out.stdout.is_empty());
        f.clone_fails(name, &message);
    }
    // The last of the three lines is missing.
    f.set(Fault::Cut("info/refs", 55));
    let url = f.url("files");
    let message = format!(
        "fatal: unable to access '{url}/': transfer closed with 55 bytes remaining to read"
    );
    assert!(ends(dir, &["ls-remote", &url]).1.contains(&message));
    f.clone_fails("files", &message);
}

#[test]
fn fetch_takes_no_part_of_an_answer() {
    let f = Fixture::new();
    let repo = f.clone_with_new_at_the_server("up");
    f.set(Fault::Length("info/refs"));
    f.fetch_fails(&repo, "': transfer closed with 100 bytes remaining to read");
    f.set(Fault::Length("POST"));
    f.fetch_fails(&repo, POST_FAILED);
    f.clone_fails("up", POST_FAILED);
    f.set(Fault::Cut("POST", 4));
    f.fetch_fails(
        &repo,
        "error: RPC failed; curl 18 transfer closed with 4 bytes remaining to read",
    );
    f.set(Fault::CutWithoutLength("POST", 4));
    let before = refs(&repo);
    assert_ne!(ends(&repo, &["fetch", "-q", "origin"]).0, Some(0));
    assert_eq!(refs(&repo), before);
}

#[test]
fn an_object_that_ends_too_early_is_not_taken() {
    let f = Fixture::new();
    let repo = f.clone_with_new_at_the_server("files");
    let new = ok(&f.tmp.path().join("up"), &["rev-parse", "new"]);
    f.set(Fault::Cut("/objects/", 9));
    let message = format!(
        "error: Unable to find {new} under {}
Cannot obtain needed object {new}
error: fetch failed.",
        f.url("files")
    );
    f.fetch_fails(&repo, &message);
}

#[test]
fn a_head_that_ends_too_early_is_not_known() {
    let f = Fixture::new();
    f.set(Fault::Cut("/files/HEAD", 4));
    let dir = f.tmp.path();
    let (code, stderr) = ends(
        dir,
        &[
            "-c",
            "init.defaultBranch=none",
            "clone",
            "-q",
            &f.url("files"),
            "c",
        ],
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        stderr.trim(),
        "warning: remote HEAD refers to nonexistent ref, unable to checkout"
    );
    assert_eq!(
        refs(&dir.join("c")),
        "refs/remotes/origin/aa\nrefs/remotes/origin/main\nrefs/remotes/origin/zz"
    );
}

#[test]
fn push_says_that_the_answer_ended_too_early() {
    let f = Fixture::new();
    let dir = f.tmp.path();
    ok(dir, &["clone", "-q", &f.url("up"), "c"]);
    let repo = dir.join("c");
    f.set(Fault::Length("POST"));
    let (code, stderr) = ends(&repo, &["push", "-q", "origin", "main:refs/heads/other"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "error: RPC failed; curl 18 transfer closed with 100 bytes remaining to read"
        ),
        "{stderr}"
    );
    // The server has moved the ref; here nothing says so.
    assert!(refs(&dir.join("up")).contains("refs/heads/other"));
    assert!(!refs(&repo).contains("refs/remotes/origin/other"));
}
