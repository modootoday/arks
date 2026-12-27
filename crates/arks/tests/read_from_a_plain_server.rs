//! Reading from a server that only gives files (gitprotocol-http, "dumb clients"): what it does
//! not have, what a fetch of single objects takes along, and which tags come.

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

fn has(repo: &Path, id: &str) -> bool {
    arks(repo, &["cat-file", "-e", id], b"").status.success()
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

    /// A commit on no branch.
    fn apart(&self) -> String {
        ok(
            &self.work,
            &["commit-tree", "-p", "main", "-m", "apart", "main^{tree}"],
        )
    }

    fn clone(&self) -> PathBuf {
        ok(&self.top, &["clone", "-q", &self.url, "own"]);
        self.top.join("own")
    }

    /// What `fetch` starts to get single objects.
    fn get(&self, own: &Path, id: &str, name: &str) {
        arks(
            own,
            &["remote-http", "origin", &self.url],
            format!("fetch {id} {name}\n\n").as_bytes(),
        );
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

#[test]
fn single_objects_leave_the_refs_as_they_are() {
    let case = Case::new();
    case.list();
    let own = case.clone();
    let refs = ok(&own, &["for-each-ref"]);
    let apart = case.apart();
    ok(&case.work, &["commit", "-q", "--allow-empty", "-m", "two"]);
    let two = ok(&case.work, &["rev-parse", "main"]);
    ok(&case.work, &["update-ref", "refs/heads/side", &apart]);
    case.list();

    case.get(&own, &apart, "refs/heads/side");
    assert!(has(&own, &apart));
    assert!(!has(&own, &two), "main was not asked for");
    assert_eq!(ok(&own, &["for-each-ref"]), refs);
}

#[test]
fn a_tag_brings_the_commit_that_it_names() {
    let case = Case::new();
    case.list();
    let own = case.clone();
    let apart = case.apart();
    ok(&case.work, &["tag", "-a", "-m", "one", "v1", &apart]);
    let tag = ok(&case.work, &["rev-parse", "v1"]).trim().to_string();
    case.list();

    case.get(&own, &tag, "refs/tags/v1");
    assert!(has(&own, &tag));
    assert!(has(&own, &apart), "the tag names a commit that is not here");
}

/// The tag comes in a pack, and the commit that it names is on no branch.
#[test]
fn a_tag_apart_from_the_branches_is_not_followed() {
    let case = Case::new();
    let apart = case.apart();
    ok(&case.work, &["tag", "-a", "-m", "v1", "v1", &apart]);
    let tag = ok(&case.work, &["rev-parse", "v1"]);
    let args = ["pack-objects", "-q", ".git/objects/pack/pack"];
    let out = arks(&case.work, &args, format!("{tag}\n").as_bytes());
    assert!(out.status.success(), "{out:?}");
    ok(&case.work, &["update-server-info"]);
    ok(&case.top, &["init", "-q", "own"]);
    let own = case.top.join("own");
    ok(&own, &["remote", "add", "origin", &case.url]);

    ok(&own, &["fetch", "-q", "origin"]);
    assert_eq!(ok(&own, &["tag"]), "");
    ok(&own, &["fsck"]);
}

#[test]
fn a_tag_of_a_branch_is_followed() {
    let case = Case::new();
    ok(&case.work, &["tag", "-a", "-m", "v1", "v1", "main"]);
    ok(&case.work, &["repack", "-a", "-d", "-q"]);
    ok(&case.work, &["update-server-info"]);
    ok(&case.top, &["init", "-q", "own"]);
    let own = case.top.join("own");
    ok(&own, &["remote", "add", "origin", &case.url]);

    ok(&own, &["fetch", "-q", "origin"]);
    let main = ok(&case.work, &["rev-parse", "main"]);
    assert_eq!(ok(&own, &["rev-parse", "v1^{commit}"]), main);
    ok(&own, &["fsck"]);
}

/// The server's HEAD names a commit that is on no branch.
#[test]
fn a_head_apart_from_the_branches_does_not_stop_a_fetch() {
    let case = Case::new();
    let apart = case.apart();
    ok(&case.work, &["update-ref", "--no-deref", "HEAD", &apart]);
    ok(&case.work, &["update-server-info"]);
    ok(&case.top, &["init", "-q", "own"]);
    let own = case.top.join("own");
    ok(&own, &["remote", "add", "origin", &case.url]);

    ok(&own, &["fetch", "-q", "origin"]);
    let main = ok(&case.work, &["rev-parse", "main"]);
    assert_eq!(ok(&own, &["rev-parse", "origin/main"]), main);
    ok(&own, &["fsck"]);
}

/// The tag names a commit that is on no branch.
#[test]
fn tags_that_are_asked_for_come_along() {
    let one = "refs/tags/v1:refs/tags/v1";
    for packed in [false, true] {
        let case = Case::new();
        let apart = case.apart();
        ok(&case.work, &["tag", "-a", "-m", "v1", "v1", &apart]);
        if packed {
            ok(&case.work, &["repack", "-a", "-d", "-q"]);
        }
        ok(&case.work, &["update-server-info"]);
        let calls: [&[&str]; 3] = [
            &["fetch", "-q", "origin", one],
            &["fetch", "-q", "--no-tags", "origin", one],
            &["fetch", "-q", "--tags", "origin"],
        ];
        for (n, call) in calls.iter().enumerate() {
            let name = format!("own{n}");
            ok(&case.top, &["init", "-q", &name]);
            let own = case.top.join(name);
            ok(&own, &["remote", "add", "origin", &case.url]);
            ok(&own, call);
            assert_eq!(ok(&own, &["tag"]), "v1", "{call:?}");
            assert_eq!(
                ok(&own, &["log", "-1", "--format=%H %s", "v1"]),
                format!("{apart} apart")
            );
        }
    }
}

#[test]
fn a_branch_is_fetched_to_the_name_that_is_asked_for() {
    let case = Case::new();
    ok(&case.work, &["update-server-info"]);
    let own = case.clone();
    ok(&own, &["fetch", "-q", "origin", "main:refs/heads/mine"]);
    let id = ok(&case.work, &["rev-parse", "main"]);
    assert_eq!(ok(&own, &["rev-parse", "mine"]), id);
}
