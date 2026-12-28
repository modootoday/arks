//! `http-push` ends with an error before it sends anything for each form that it does not carry
//! out, and on a server that has no WebDAV lock for `info/refs`.
//!
//! <https://git-scm.com/docs/git-http-push>: `--dry-run` sends nothing and `-d` removes the ref.
//! git 2.56.1 and 2.43.0 end with 1 for every call on this server, "cannot lock existing
//! info/refs". What is pushed to a WebDAV server is in `push_to_a_plain_server.rs`.

mod own_server;

use own_server::Server;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn arks(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    c.current_dir(dir)
        .stdin(Stdio::null())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    c
}

fn run(dir: &Path, args: &[&str]) -> Output {
    arks(dir).args(args).output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `main` and `side` are at "one" on the server and `div` at "theirs"; the client has a commit of
/// its own on each of the three.
struct Pair {
    _server: Server,
    tmp: tempfile::TempDir,
    url: String,
}

impl Pair {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path();
        ok(top, &["init", "-q", "-b", "main", "w"]);
        let w = top.join("w");
        ok(&w, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ok(&w, &["branch", "side"]);
        ok(&w, &["checkout", "-q", "-b", "div"]);
        ok(&w, &["commit", "-q", "--allow-empty", "-m", "theirs"]);
        ok(top, &["clone", "-q", "--bare", "w", "server"]);
        ok(&top.join("server"), &["update-server-info"]);
        ok(&w, &["reset", "-q", "--hard", "main"]);
        for branch in ["div", "side", "main"] {
            ok(&w, &["checkout", "-q", branch]);
            ok(&w, &["commit", "-q", "--allow-empty", "-m", "ours"]);
        }
        let (server, port) = Server::on_free_port(|port| {
            let mut c = arks(top);
            c.args(["serve-http", "--listen", &format!("127.0.0.1:{port}")])
                .arg("server");
            c
        });
        Self {
            _server: server,
            tmp,
            url: format!("http://127.0.0.1:{port}/"),
        }
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    fn http_push(&self, before: &[&str], after: &[&str]) -> Output {
        let args = [&["http-push"], before, &[&self.url], after].concat();
        run(&self.dir("w"), &args)
    }

    fn branches(&self) -> String {
        let format = "--format=%(refname:short) %(subject)";
        ok(&self.dir("server"), &["for-each-ref", format])
    }
}

const BEFORE: &str = "div theirs\nmain one\nside one\n";

#[test]
fn what_it_does_not_do_is_refused_before_anything_is_sent() {
    let forms: [(&[&str], &[&str]); 13] = [
        (&["--dry-run"], &["main"]),
        (&["-d"], &["side"]),
        (&["-D"], &["side"]),
        (&["--dry-run", "-d"], &["side"]),
        (&["--all"], &[]),
        (&["--all"], &["main"]),
        (&["--force"], &["div"]),
        (&[], &[]),
        (&[], &["main", "side"]),
        (&[], &["HEAD"]),
        (&[], &["main:new"]),
        (&[], &["+div"]),
        (&[], &["main~1"]),
    ];
    let pair = Pair::new();
    for (before, after) in forms {
        let out = pair.http_push(before, after);
        let what = format!("{before:?} {after:?}: {out:?}");
        assert_eq!(out.status.code(), Some(128), "{what}");
        assert!(out.stdout.is_empty(), "{what}");
        assert_eq!(pair.branches(), BEFORE, "{what}");
    }
}

#[test]
fn a_server_that_does_not_lock_its_listing_is_left_alone() {
    let pair = Pair::new();
    for name in ["main", "refs/heads/side", "div"] {
        let out = pair.http_push(&["--verbose"], &[name]);
        assert_eq!(out.status.code(), Some(1), "{name}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("cannot lock existing info/refs"), "{err}");
        assert_eq!(pair.branches(), BEFORE, "{name}");
    }
}

#[test]
fn no_address_is_a_usage_error() {
    let tmp = tempfile::tempdir().unwrap();
    ok(tmp.path(), &["init", "-q"]);
    let out = run(tmp.path(), &["http-push"]);
    assert_eq!(out.status.code(), Some(129), "{out:?}");
    let out = run(tmp.path(), &["http-push", ".", "main"]);
    assert_eq!(out.status.code(), Some(128), "{out:?}");
}
