//! `arks stack submit` pushes its branches with a lease. On a server that only stores files
//! (WebDAV, RFC 4918) that lease is the id in the own file of each branch, because the listing
//! `info/refs` stays as it was.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{fs, thread};

const CHANGE: &str = "layer\n\nChange-Id: I1111111111111111111111111111111111111111\n";

fn arks(dir: &Path, args: &[&str]) -> Output {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .args(["-c", "user.name=n", "-c", "user.email=n@example.invalid"])
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("ARKS_ACTOR", "tester");
    command.output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// The status and the body for one request. The forge beside the files answers each stack alike.
/// When there is a file `meanwhile`, its content is what another push writes at the first lock.
fn reply(root: &Path, method: &str, target: &str, moved_to: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let below = |path: &str| root.join(path.split('?').next().unwrap().trim_start_matches('/'));
    let file = below(target);
    let done = |end: std::io::Result<()>, status| (end.map_or(409, |()| status), Vec::new());
    match method {
        "GET" => fs::read(&file).map_or((404, Vec::new()), |content| (200, content)),
        "POST" => (200, br#"{"stack": {"id": 1, "items": []}}"#.to_vec()),
        "PROPFIND" => (207, Vec::new()),
        "MKCOL" if file.is_dir() => (405, Vec::new()),
        "MKCOL" => done(fs::create_dir(&file), 201),
        "PUT" => done(fs::write(&file, body), 201),
        "MOVE" => {
            let path = moved_to.splitn(4, '/').nth(3).unwrap();
            done(fs::rename(&file, below(path)), 201)
        }
        "LOCK" => {
            let _ = fs::rename(root.join("meanwhile"), &file);
            let open = fs::OpenOptions::new().append(true).create(true).open(&file);
            done(open.map(drop), 200)
        }
        "UNLOCK" => (204, Vec::new()),
        _ => (501, Vec::new()),
    }
}

fn answer(mut stream: TcpStream, root: &Path) -> std::io::Result<()> {
    let mut input = BufReader::new(stream.try_clone()?);
    let (mut head, mut length, mut moved_to) = (String::new(), 0, String::new());
    input.read_line(&mut head)?;
    loop {
        let mut line = String::new();
        input.read_line(&mut line)?;
        match line.trim().split_once(": ") {
            Some((n, v)) if n.eq_ignore_ascii_case("content-length") => length = v.parse().unwrap(),
            Some((n, v)) if n.eq_ignore_ascii_case("destination") => moved_to = v.into(),
            Some(_) => {}
            None => break,
        }
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    let words: Vec<&str> = head.split(' ').collect();
    let (status, content) = reply(root, words[0], words[1], &moved_to, &body);
    write!(
        stream,
        "HTTP/1.1 {status} Said\r\nContent-Length: {}\r\nContent-Type: text/plain\r\n\
         Lock-Token: <opaquelocktoken:one>\r\nConnection: close\r\n\r\n",
        content.len()
    )?;
    stream.write_all(&content)
}

/// `main` is on the server; the client has one commit above it, on `work`.
struct Case {
    _tmp: tempfile::TempDir,
    server: PathBuf,
    own: PathBuf,
    forge: String,
}

impl Case {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (server, own) = (tmp.path().join("srv"), tmp.path().join("own"));
        ok(tmp.path(), &["init", "-q", "-b", "main", "own"]);
        ok(&own, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ok(tmp.path(), &["clone", "-q", "--bare", "own", "srv/r.git"]);
        ok(&server.join("r.git"), &["update-server-info"]);
        fs::create_dir_all(server.join("r.git/refs/heads/arks/stack")).unwrap();
        ok(&own, &["checkout", "-q", "-b", "work"]);
        fs::write(own.join("f"), "first\n").unwrap();
        ok(&own, &["add", "f"]);
        ok(&own, &["commit", "-q", "-m", CHANGE]);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let forge = format!("http://{}", listener.local_addr().unwrap());
        let root = server.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = answer(stream, &root);
            }
        });
        ok(
            &own,
            &["remote", "add", "origin", &format!("{forge}/r.git")],
        );
        Self {
            _tmp: tmp,
            server,
            own,
            forge,
        }
    }

    fn head(&self) -> String {
        ok(&self.own, &["rev-parse", "HEAD"])
    }

    fn amend(&self) {
        fs::write(self.own.join("f"), "second\n").unwrap();
        ok(&self.own, &["add", "f"]);
        ok(&self.own, &["commit", "-q", "--amend", "--no-edit"]);
    }

    fn submit(&self) -> Output {
        let forge = ["--provider", "arks", "--api-base", &self.forge];
        let place = ["--repo", "o/r", "--token", "t", "--trunk", "main"];
        let all = [&["stack", "submit"][..], &forge, &place].concat();
        arks(&self.own, &all)
    }

    /// The ids in the files of the stack branches.
    fn stack(&self) -> Vec<String> {
        let dir = self.server.join("r.git/refs/heads/arks/stack");
        let files = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
        let ids = files.map(|f| fs::read_to_string(f).unwrap().trim().to_string());
        ids.collect()
    }
}

#[test]
fn a_stack_is_pushed_again_after_an_amend() {
    let case = Case::new();
    for _ in 0..2 {
        let out = case.submit();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(case.stack(), [case.head()]);
        case.amend();
    }
}

#[test]
fn a_stack_branch_that_somebody_else_moves_is_not_overwritten() {
    let case = Case::new();
    let out = case.submit();
    assert!(out.status.success(), "{out:?}");
    case.amend();
    let theirs = ok(&case.own, &["rev-parse", "main"]);
    fs::write(case.server.join("meanwhile"), format!("{theirs}\n")).unwrap();
    let out = case.submit();
    assert!(!out.status.success(), "{out:?}");
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.contains("but expected"), "{said}");
    assert_eq!(case.stack(), [theirs]);
}
