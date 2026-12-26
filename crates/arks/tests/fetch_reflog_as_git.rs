//! `fetch`, `pull`, `push`, `clone` and `remote update` write an entry in the reflog of each
//! remote-tracking branch that they move, for a path and over the network alike.
//!
//! Git behaviour: git-reflog(1), `GIT_REFLOG_ACTION` in git(1), and git 2.43.0 and 2.56.1 with
//! the same steps.

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    c.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .env_remove("GIT_REFLOG_ACTION")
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

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A remote `up` and its clone.
struct Fixture {
    _tmp: TempDir,
    up: PathBuf,
    clone: PathBuf,
    url: String,
    _server: Option<Server>,
}

impl Fixture {
    fn new(network: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let up = tmp.path().join("up");
        std::fs::create_dir(&up).unwrap();
        ok(&up, &["init", "-q", "-b", "main"]);
        ok(&up, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let (url, server) = match network {
            true => serve(tmp.path()),
            false => (up.to_str().unwrap().to_string(), None),
        };
        ok(tmp.path(), &["clone", "-q", &url, "clone"]);
        Self {
            clone: tmp.path().join("clone"),
            _tmp: tmp,
            up,
            url,
            _server: server,
        }
    }

    /// One more commit on `main` of the remote.
    fn grow(&self, subject: &str) {
        ok(&self.up, &["commit", "-q", "--allow-empty", "-m", subject]);
    }

    /// The messages in the reflog of `name`, oldest first. Each entry begins at the commit where
    /// the one before it ended.
    fn log(&self, name: &str) -> Vec<String> {
        let path = self.clone.join(".git/logs").join(name);
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let mut at = None;
        let entry = |line: &str| {
            let (ids, message) = line.split_once('\t').unwrap();
            let mut ids = ids.split(' ').map(String::from);
            let old = ids.next().unwrap();
            assert!(at.is_none() || at == Some(old), "{name}: {text}");
            at = ids.next();
            message.to_string()
        };
        text.lines().map(entry).collect()
    }

    fn subject(&self, name: &str) -> String {
        ok(&self.clone, &["log", "-1", "--format=%s", name])
    }
}

fn serve(dir: &Path) -> (String, Option<Server>) {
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
    (format!("http://{listen}/"), Some(server))
}

const MAIN: &str = "refs/remotes/origin/main";

fn each_command_has_its_entry(network: bool) {
    let f = Fixture::new(network);
    let cloned = [format!("clone: from {}", f.url)];
    for name in ["HEAD", "refs/heads/main", "refs/remotes/origin/HEAD"] {
        assert_eq!(f.log(name), cloned, "{name}");
    }
    assert!(f.log(MAIN).is_empty());

    let upstream = ["branch", "-q", "--set-upstream-to=origin/main"];
    ok(&f.clone, &upstream);
    f.grow("two");
    ok(&f.up, &["branch", "new"]);
    ok(&f.clone, &["fetch"]);
    ok(&f.clone, &["fetch"]);
    assert_eq!(f.log("refs/remotes/origin/new"), ["fetch: storing head"]);
    ok(
        &f.up,
        &["commit", "-q", "--allow-empty", "--amend", "-m", "other"],
    );
    ok(&f.clone, &["fetch", "-q", "origin"]);
    // The way back to what the remote had before.
    assert_eq!(f.subject("origin/main@{1}"), "two");
    assert_eq!(f.subject("origin/main"), "other");

    ok(&f.up, &["reset", "-q", "--hard", "new"]);
    f.grow("three");
    ok(&f.clone, &["pull", "-q", "--ff-only"]);
    f.grow("four");
    ok(&f.clone, &["remote", "update"]);
    f.grow("five");
    let mut own_words = command(&f.clone, &["fetch", "-q"]);
    let done = own_words.env("GIT_REFLOG_ACTION", "my  words\n").status();
    assert!(done.unwrap().success());
    f.grow("six");
    ok(
        &f.clone,
        &["fetch", "-q", "--multiple", "--prune", "origin"],
    );
    assert_eq!(
        f.log(MAIN),
        [
            "fetch: fast-forward",
            "fetch -q origin: forced-update",
            "pull -q --ff-only: forced-update",
            "fetch --multiple --all: fast-forward",
            "my words : fast-forward",
            "fetch --append --no-auto-gc --no-write-commit-graph --prune -q origin: fast-forward",
        ]
    );
}

#[test]
fn each_command_has_its_entry_for_a_path() {
    each_command_has_its_entry(false);
}

#[test]
fn each_command_has_its_entry_over_the_network() {
    each_command_has_its_entry(true);
}

fn only_a_tag_with_a_log_gets_an_entry(network: bool) {
    let f = Fixture::new(network);
    let logs = f.clone.join(".git/logs/refs/tags");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("logged"), "").unwrap();
    f.grow("two");
    ok(&f.up, &["tag", "logged"]);
    ok(&f.up, &["tag", "plain"]);
    ok(&f.clone, &["fetch", "--tags"]);
    assert_eq!(f.log("refs/tags/logged"), ["fetch --tags: storing tag"]);
    assert!(!logs.join("plain").exists());
    assert_eq!(f.subject("plain"), "two");
}

#[test]
fn only_a_tag_with_a_log_gets_an_entry_for_a_path() {
    only_a_tag_with_a_log_gets_an_entry(false);
}

#[test]
fn only_a_tag_with_a_log_gets_an_entry_over_the_network() {
    only_a_tag_with_a_log_gets_an_entry(true);
}

fn without_its_entry_a_ref_stays(network: bool) {
    let f = Fixture::new(network);
    // The log cannot be written, because its name is a directory with a file.
    let log = f.clone.join(".git/logs").join(MAIN);
    std::fs::create_dir_all(&log).unwrap();
    std::fs::write(log.join("kept"), "").unwrap();
    f.grow("two");
    let out = run(&f.clone, &["fetch"]);
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{text}");
    let why = format!("cannot update the ref '{MAIN}'");
    assert!(text.contains(&why), "{text}");
    assert_eq!(f.subject("origin/main"), "one");
    // Empty directories make room.
    std::fs::remove_file(log.join("kept")).unwrap();
    std::fs::create_dir_all(log.join("a/b")).unwrap();
    ok(&f.clone, &["fetch"]);
    assert_eq!(f.log(MAIN), ["fetch: fast-forward"]);
}

#[test]
fn without_its_entry_a_ref_stays_for_a_path() {
    without_its_entry_a_ref_stays(false);
}

#[test]
fn without_its_entry_a_ref_stays_over_the_network() {
    without_its_entry_a_ref_stays(true);
}

fn a_push_has_its_entry(network: bool) {
    let f = Fixture::new(network);
    ok(&f.up, &["config", "http.receivepack", "true"]);
    ok(&f.clone, &["push", "-q", "origin", "main:mine"]);
    ok(&f.clone, &["commit", "-q", "--allow-empty", "-m", "two"]);
    for _ in 0..2 {
        ok(&f.clone, &["push", "-q", "origin", "main:mine"]);
    }
    let entries = f.log("refs/remotes/origin/mine");
    assert_eq!(entries, ["update by push", "update by push"]);
    assert_eq!(f.subject("origin/mine@{1}"), "one");
}

#[test]
fn a_push_has_its_entry_for_a_path() {
    a_push_has_its_entry(false);
}

#[test]
fn a_push_has_its_entry_over_the_network() {
    a_push_has_its_entry(true);
}
