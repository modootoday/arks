//! `fetch` keeps a tag that names another object here, says so and ends with 1.
//!
//! Cite: <https://git-scm.com/docs/fetch-options> (`--tags`, `--force`, `--prune`) and
//! <https://git-scm.com/docs/git-fetch>. Measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "a");
        command.env(format!("GIT_{who}_EMAIL"), "a@example.com");
    }
    command
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    command
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = command(dir, args).output().unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {text}");
    String::from_utf8(out.stdout).unwrap()
}

fn commit(dir: &Path, text: &str) {
    fs::write(dir.join("f"), text).unwrap();
    ok(dir, &["add", "f"]);
    ok(dir, &["commit", "-q", "-m", text]);
}

/// `c` is a clone of `up`; since then `up` moved the tag `moved`, made `fresh` and deleted `gone`.
fn prepare(dir: &Path) {
    ok(dir, &["init", "-q", "-b", "main", "up"]);
    let up = dir.join("up");
    commit(&up, "one");
    for name in ["moved", "gone", "same"] {
        ok(&up, &["tag", name]);
    }
    ok(dir, &["clone", "-q", "up", "c"]);
    commit(&up, "two");
    ok(&up, &["tag", "-f", "moved"]);
    ok(&up, &["tag", "fresh"]);
    ok(&up, &["tag", "-d", "gone"]);
}

/// Runs in a copy of the clone. The exit code, the tags with their commits, `origin/main`.
fn row(dir: &Path, url: &str, args: &str) -> (String, Output) {
    let c = dir.join("c");
    for name in ["moved", "gone", "same"] {
        ok(&c, &["tag", "-f", name, "HEAD"]);
    }
    let _ = command(&c, &["tag", "-d", "fresh"]).output();
    let one = ok(&c, &["rev-parse", "same"]);
    ok(&c, &["update-ref", "refs/remotes/origin/main", one.trim()]);
    ok(&c, &["config", "remote.origin.url", url]);
    let args: Vec<_> = args.split_whitespace().collect();
    let out = command(&c, &args).output().unwrap();
    let format = "--format=%(refname:lstrip=2)=%(subject)";
    let refs = [
        "for-each-ref",
        format,
        "refs/tags",
        "refs/remotes/origin/main",
    ];
    let refs = ok(&c, &refs).lines().collect::<Vec<_>>().join(" ");
    (format!("[{}] {refs}", out.status.code().unwrap()), out)
}

const KEPT: &str = "[1] origin/main=two fresh=two gone=one moved=one same=one";
const MOVED: &str = "[0] origin/main=two fresh=two gone=one moved=two same=one";
const LINE: &str = " ! [rejected] moved      -> moved  (would clobber existing tag)";

/// The rows that hold for a path and for a server.
fn both(dir: &Path, url: &str) {
    for args in [
        "fetch --tags",
        "fetch -t origin",
        "fetch --all --tags",
        "-c remote.origin.tagOpt=--tags fetch",
    ] {
        let (state, out) = row(dir, url, args);
        assert_eq!(state, KEPT, "{url} {args}");
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(said.lines().any(|line| line == LINE), "{args}: {said}");
    }
    for args in ["fetch --tags --force", "fetch -f -t origin"] {
        assert_eq!(row(dir, url, args).0, MOVED, "{url} {args}");
    }
    let (_, out) = row(dir, url, "fetch -q --tags");
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    let (_, out) = row(dir, url, "fetch --tags --porcelain");
    let said = String::from_utf8(out.stdout).unwrap();
    let c = dir.join("c");
    let names = ["same", "fresh"].map(|name| ok(&c, &["rev-parse", name]).trim().to_string());
    let line = format!("! {} {} refs/tags/moved", names[0], names[1]);
    assert!(said.lines().any(|l| l == line), "{said}");

    // One tag by its name.
    let (state, out) = row(dir, url, "fetch origin tag moved");
    assert!(
        state.starts_with("[1]") && state.contains("moved=one"),
        "{state}"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("would clobber"));
    let head = fs::read_to_string(c.join(".git/FETCH_HEAD")).unwrap();
    let line = format!("{}\t\ttag 'moved' of ", names[1]);
    assert!(head.starts_with(&line), "{head}");
    for args in [
        "fetch -f origin tag moved",
        "fetch origin +refs/tags/moved:refs/tags/moved",
        "fetch origin +refs/tags/*:refs/tags/*",
    ] {
        let (state, _) = row(dir, url, args);
        assert!(
            state.starts_with("[0]") && state.contains("moved=two"),
            "{url} {args}: {state}"
        );
    }
    for (args, text) in [
        (
            "fetch origin tag nope",
            "fatal: couldn't find remote ref refs/tags/nope",
        ),
        ("fetch origin tag", "fatal: you need to specify a tag name"),
    ] {
        let (state, out) = row(dir, url, args);
        assert!(state.starts_with("[128]"), "{args}: {state}");
        assert_eq!(String::from_utf8(out.stderr).unwrap().trim(), text);
    }

    // `pull` stops, the branch stays where it is.
    let (state, _) = row(dir, url, "pull --tags");
    assert_eq!(state, KEPT);
    assert_eq!(ok(&c, &["log", "-1", "--format=%s"]), "one\n");
}

#[test]
fn a_tag_of_a_path_does_not_replace_the_own_one() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    prepare(dir);
    both(dir, "../up");

    // `--tags` alone removes no tag; `--prune-tags` does.
    let (state, _) = row(dir, "../up", "fetch --tags --prune");
    assert_eq!(state, KEPT);
    let (state, _) = row(dir, "../up", "fetch --prune --prune-tags");
    assert_eq!(state, KEPT.replace(" gone=one", ""));
    // With a refspec it removes none.
    for args in [
        "fetch --prune --prune-tags origin main",
        "fetch --prune --prune-tags origin tag same",
        "-c fetch.pruneTags=true fetch --prune origin main",
    ] {
        let (state, _) = row(dir, "../up", args);
        assert!(
            state.starts_with("[0]") && state.contains(" gone=one"),
            "{args}: {state}"
        );
    }
    // Nothing moves.
    let (state, _) = row(dir, "../up", "fetch --atomic --tags");
    assert_eq!(state, "[1] origin/main=one gone=one moved=one same=one");
}

#[test]
fn a_tag_of_a_server_does_not_replace_the_own_one() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    prepare(dir);
    let free_port = TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = free_port.local_addr().unwrap().to_string();
    drop(free_port);
    let server = command(dir, &["serve-http", "--listen", &listen, "up"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let _server = Server(server.unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(&listen).is_err() {
        assert!(Instant::now() < deadline, "serve-http did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let url = format!("http://{listen}/");
    both(dir, &url);

    // A tag moves a branch only where the branch of the remote may.
    let c = dir.join("c");
    let subject = |name: &str| ok(&c, &["log", "-1", "--format=%s", name]);
    ok(&c, &["branch", "behind", "same"]);
    ok(&c, &["checkout", "-q", "-b", "own", "same"]);
    commit(&c, "own");
    ok(&c, &["checkout", "-q", "main"]);
    for spec in [
        "refs/tags/fresh:refs/heads/own",
        "refs/tags/fresh:refs/heads/main",
        "+refs/tags/fresh:refs/heads/main",
    ] {
        let (state, _) = row(dir, &url, &format!("fetch origin {spec}"));
        assert!(state.starts_with("[128]"), "{spec}: {state}");
        assert_eq!(subject("own"), "own\n", "{spec}");
        assert_eq!(subject("main"), "one\n", "{spec}");
        assert_eq!(ok(&c, &["status", "--short", "-uno"]), "", "{spec}");
    }
    let (state, _) = row(dir, &url, "fetch origin refs/tags/fresh:refs/heads/behind");
    assert!(state.starts_with("[0]"), "{state}");
    assert_eq!(subject("behind"), "two\n");

    // A refspec of the configuration without `+` does not move a tag either.
    let spec = [
        "config",
        "--add",
        "remote.origin.fetch",
        "refs/tags/*:refs/tags/*",
    ];
    ok(&c, &spec);
    assert_eq!(row(dir, &url, "fetch").0, KEPT);
    assert_eq!(row(dir, &url, "fetch --force").0, MOVED);
}
