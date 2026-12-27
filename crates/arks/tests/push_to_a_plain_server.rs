//! Several pushes one after another to a server that only stores files (WebDAV, RFC 4918): a push
//! does not renew `info/refs` there, so the file of a ref is newer than the listing.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{fs, thread};

fn arks(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .args(["-c", "user.name=n", "-c", "user.email=n@example.invalid"])
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        );
    command.output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Answer one request, as a server that knows nothing about git. Each lock has the same token.
fn answer(stream: TcpStream, root: &Path) -> Option<()> {
    let mut input = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    input.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, target) = (words.next()?.to_string(), words.next()?.to_string());
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        input.read_line(&mut line).ok()?;
        let Some((name, value)) = line.trim().split_once(':') else {
            break;
        };
        headers.insert(name.to_ascii_lowercase(), value.trim().to_string());
    }
    let length = headers
        .get("content-length")
        .map_or(0, |n| n.parse().unwrap());
    let mut body = vec![0; length];
    input.read_exact(&mut body).ok()?;

    let below = |url: &str| {
        let path = url.split('?').next().unwrap();
        root.join(path.trim_start_matches('/'))
    };
    let file = below(&target);
    let mut reply = Vec::new();
    let status = match method.as_str() {
        "GET" if target.ends_with("/closed") => 403,
        "GET" => match fs::read(&file) {
            Ok(content) => {
                reply = content;
                200
            }
            Err(_) => 404,
        },
        "PROPFIND" => 207,
        "MKCOL" => fs::create_dir(&file).map_or(405, |()| 201),
        "PUT" => fs::write(&file, &body).map_or(409, |()| 201),
        "MOVE" => {
            let to = headers["destination"].split_once("://").unwrap().1;
            let to = below(to.split_once('/').unwrap().1);
            fs::rename(&file, to).map_or(409, |()| 201)
        }
        "DELETE" => fs::remove_file(&file).map_or(404, |()| 204),
        "LOCK" => {
            // A lock makes the file when there is none.
            let open = fs::OpenOptions::new().append(true).create(true).open(&file);
            open.map_or(409, |_| 200)
        }
        "UNLOCK" => {
            if fs::read(&file).is_ok_and(|content| content.is_empty()) {
                fs::remove_file(&file).unwrap();
            }
            204
        }
        _ => 501,
    };
    let head = format!(
        "HTTP/1.1 {status} Said\r\nContent-Length: {}\r\nContent-Type: text/plain\r\n\
         Lock-Token: <opaquelocktoken:one>\r\nConnection: close\r\n\r\n",
        reply.len()
    );
    let mut stream = stream;
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(&reply).ok()
}

struct Case {
    _tmp: tempfile::TempDir,
    server: PathBuf,
    own: PathBuf,
}

impl Case {
    /// `main` stands on the server, in a file of its own or packed, and is in the listing.
    fn new(packed: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (server, own) = (tmp.path().join("srv"), tmp.path().join("own"));
        ok(tmp.path(), &["init", "-q", "-b", "main", "own"]);
        ok(&own, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ok(tmp.path(), &["clone", "-q", "--bare", "own", "srv/r.git"]);
        let bare = server.join("r.git");
        ok(&bare, &["pack-refs", "--all"]);
        if !packed {
            let one = ok(&own, &["rev-parse", "HEAD"]);
            fs::create_dir_all(bare.join("refs/heads")).unwrap();
            fs::write(bare.join("refs/heads/main"), format!("{one}\n")).unwrap();
        }
        ok(&bare, &["update-server-info"]);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/r.git", listener.local_addr().unwrap());
        let root = server.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                answer(stream, &root);
            }
        });
        ok(&own, &["remote", "add", "origin", &url]);
        Self {
            _tmp: tmp,
            server: bare,
            own,
        }
    }

    fn commit(&self, args: &[&str]) -> String {
        let all = [&["commit", "-q", "--allow-empty"], args].concat();
        ok(&self.own, &all);
        ok(&self.own, &["rev-parse", "HEAD"])
    }

    fn push(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = arks(&self.own, &[&["push", "origin"], args].concat());
        let said = String::from_utf8(out.stderr).unwrap();
        (out.status.code(), said)
    }

    fn has(&self, branch: &str) -> Option<String> {
        let text = fs::read_to_string(self.server.join("refs/heads").join(branch)).ok()?;
        Some(text.trim().to_string())
    }
}

#[test]
fn a_push_knows_what_the_push_before_it_has_written() {
    for packed in [false, true] {
        let case = Case::new(packed);
        case.commit(&["-m", "two"]);
        assert_eq!(case.push(&["main"]).0, Some(0));
        let amended = case.commit(&["--amend", "-m", "three"]);

        let (code, said) = case.push(&["main"]);
        assert_eq!(code, Some(1), "{said}");
        assert!(said.contains("(non-fast-forward)"), "{said}");
        let (code, said) = case.push(&["--force", "main"]);
        assert_eq!(code, Some(0), "{said}");
        assert_eq!(case.has("main").as_ref(), Some(&amended));

        let next = case.commit(&["--amend", "-m", "four"]);
        let (code, said) = case.push(&[&format!("--force-with-lease=main:{amended}"), "main"]);
        assert_eq!(code, Some(0), "{said}");
        assert_eq!(case.has("main"), Some(next));
    }
}

#[test]
fn a_branch_that_was_just_pushed_can_be_deleted() {
    let case = Case::new(false);
    let two = case.commit(&["-m", "two"]);
    assert_eq!(case.push(&["main:side"]).0, Some(0));
    assert_eq!(case.has("side"), Some(two));
    let (code, said) = case.push(&[":side"]);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(case.has("side"), None);
}

#[test]
fn a_ref_that_cannot_be_read_ends_the_push_before_it_writes() {
    let case = Case::new(false);
    let one = case.has("main");
    case.commit(&["-m", "two"]);
    let (code, said) = case.push(&["main", "main:closed"]);
    assert!(code.is_some_and(|code| code != 0), "{said}");
    assert!(said.contains("403"), "{said}");
    assert_eq!(case.has("main"), one);
    assert_eq!(case.has("closed"), None);
}
