//! After `clone` from a server the branch follows the one of the same name there, so that
//! `pull` and `push` need no argument.
//!
//! Cite: <https://git-scm.com/docs/git-clone>. Every row was measured with git 2.43.0 and
//! 2.56.1.

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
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
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "a");
        command.env(format!("GIT_{who}_EMAIL"), "a@example.com");
    }
    command
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = command(dir, args).output().unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {text}");
    String::from_utf8(out.stdout).unwrap()
}

fn serve(dir: &Path) -> (String, Server) {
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
    (format!("http://{listen}/"), server)
}

/// A repository `up` with one commit on `branch`.
fn upstream(dir: &Path, branch: &str) {
    ok(dir, &["init", "-q", "-b", branch, "up"]);
    commit(&dir.join("up"), "one");
}

fn commit(dir: &Path, text: &str) {
    fs::write(dir.join("f"), text).unwrap();
    ok(dir, &["add", "f"]);
    ok(dir, &["commit", "-q", "-m", text]);
}

fn upstream_settings(clone: &Path) -> String {
    let out = command(clone, &["config", "--get-regexp", "^branch"]).output();
    String::from_utf8(out.unwrap().stdout).unwrap()
}

#[test]
fn the_branch_follows_the_server() {
    // A name with a `=` and a dot is one name.
    for branch in ["main", "a=b.c/d"] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        upstream(dir, branch);
        let (url, _server) = serve(dir);
        let expected =
            format!("branch.{branch}.remote origin\nbranch.{branch}.merge refs/heads/{branch}\n");
        for options in [
            &[][..],
            &["--no-checkout"],
            &["--no-tags"],
            &["-c", "core.x=1"],
        ] {
            let mut args = vec!["clone", "-q"];
            args.extend(options);
            args.extend([url.as_str(), "c"]);
            ok(dir, &args);
            assert_eq!(upstream_settings(&dir.join("c")), expected, "{options:?}");
            fs::remove_dir_all(dir.join("c")).unwrap();
        }
    }
}

#[test]
fn pull_needs_no_argument() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    upstream(dir, "main");
    let (url, _server) = serve(dir);
    ok(dir, &["clone", "-q", &url, "c"]);
    commit(&dir.join("up"), "two");
    let clone = dir.join("c");
    ok(&clone, &["pull", "-q"]);
    assert_eq!(fs::read_to_string(clone.join("f")).unwrap(), "two");
    let status = ok(&clone, &["status", "--porcelain=v2", "--branch"]);
    let upstream = "# branch.upstream origin/main";
    assert!(status.lines().any(|line| line == upstream), "{status}");
}
