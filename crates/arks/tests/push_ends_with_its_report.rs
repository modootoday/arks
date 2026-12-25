//! `receive-pack` answers a push while the client keeps its side of the connection open.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-pack>. The expected results are those of
//! stock git 2.43.0 and 2.56.1.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const ZERO: &str = "0000000000000000000000000000000000000000";

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn program(name: &str) -> Command {
    let mut c = Command::new(name);
    c.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("ARKS_PERSONALITY", "git");
    for who in ["AUTHOR", "COMMITTER"] {
        c.env(format!("GIT_{who}_NAME"), "t")
            .env(format!("GIT_{who}_EMAIL"), "t@example.com");
    }
    c
}

fn arks() -> Command {
    program(env!("CARGO_BIN_EXE_arks"))
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks().args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// `r.git` with `main` and `old` at the first of the two commits of `w`.
fn repositories(name: &str) -> (Dir, String, String) {
    let dir = std::env::temp_dir().join(format!("arks-push-ends-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    ok(&dir, &["init", "-q", "--bare", "r.git"]);
    ok(&dir, &["init", "-q", "-b", "main", "w"]);
    let w = dir.join("w");
    ok(&w, &["commit", "-q", "--allow-empty", "-m", "1"]);
    ok(&w, &["push", "-q", "../r.git", "main", "main:old"]);
    let first = ok(&w, &["rev-parse", "main"]);
    std::fs::write(w.join("f"), "x\n".repeat(100_000)).unwrap();
    ok(&w, &["add", "f"]);
    ok(&w, &["commit", "-q", "-m", "2"]);
    let second = ok(&w, &["rev-parse", "main"]);
    (Dir(dir), first, second)
}

fn line(text: &str) -> Vec<u8> {
    let mut line = format!("{:04x}", text.len() + 4).into_bytes();
    line.extend(text.as_bytes());
    line
}

/// The end of the output of `receive-pack`, whose input stays open until it has ended.
fn answer(dir: &Path, input: &[u8]) -> String {
    let mut child = arks()
        .args(["receive-pack", "r.git"])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut running = Running(child);
    stdin.write_all(input).unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let _ = stdout.read_to_end(&mut all);
        let _ = send.send(all);
    });
    let all = receive.recv_timeout(Duration::from_secs(60));
    let all = all.expect("receive-pack waits for the end of its input");
    assert!(running.0.wait().unwrap().success());
    drop(stdin);
    let all = String::from_utf8(all).unwrap();
    after_the_refs(&all).to_owned()
}

/// What follows the list of refs. Its packets are counted, since an id can have "0000" in it.
fn after_the_refs(mut all: &str) -> &str {
    loop {
        let length = usize::from_str_radix(&all[..4], 16).unwrap();
        all = &all[length.max(4)..];
        if length == 0 {
            return all;
        }
    }
}

fn branch(dir: &Path, name: &str) -> Option<String> {
    let name = format!("refs/heads/{name}");
    let out = arks()
        .args(["rev-parse", "--verify", "-q", &name])
        .current_dir(dir.join("r.git"))
        .output()
        .unwrap();
    let hash = String::from_utf8(out.stdout).unwrap();
    out.status.success().then(|| hash.trim().to_owned())
}

#[test]
fn a_push_is_answered_before_its_input_ends() {
    let (dir, first, second) = repositories("pipe");
    let dir = &dir.0;
    let caps = "\0report-status delete-refs";

    assert_eq!(answer(dir, b"0000"), "");

    let mut delete = line(&format!("{first} {ZERO} refs/heads/old{caps}"));
    delete.extend(b"0000");
    let report = answer(dir, &delete);
    assert_eq!(report, "000eunpack ok\n0016ok refs/heads/old\n0000");
    assert_eq!(branch(dir, "old"), None);

    let mut pack = arks()
        .args(["pack-objects", "--stdout", "--revs", "-q"])
        .current_dir(dir.join("w"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let wanted = format!("{second}\n^{first}\n");
    pack.stdin
        .take()
        .unwrap()
        .write_all(wanted.as_bytes())
        .unwrap();
    let pack = pack.wait_with_output().unwrap().stdout;
    let mut update = line(&format!("{first} {second} refs/heads/main{caps}"));
    update.extend(line(&format!("{ZERO} {second} refs/heads/new")));
    update.extend(b"0000");
    update.extend(pack);
    let report = answer(dir, &update);
    assert_eq!(
        report,
        "000eunpack ok\n0017ok refs/heads/main\n0016ok refs/heads/new\n0000"
    );
    assert_eq!(branch(dir, "main"), Some(second.clone()));
    assert_eq!(branch(dir, "new"), Some(second.clone()));

    let mut no_pack = line(&format!("{ZERO} {second} refs/heads/other{caps}"));
    no_pack.extend(b"0000this is no pack at all");
    assert!(answer(dir, &no_pack).contains("unpack "));
    assert_eq!(branch(dir, "other"), None);
}

/// `command`, ended with a failure when it takes a minute.
fn in_time(mut command: Command) -> Output {
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut running = Running(child);
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = running.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < end, "{command:?} does not end");
        std::thread::sleep(Duration::from_millis(20));
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    running
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    running
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut stderr)
        .unwrap();
    Output {
        status,
        stdout,
        stderr,
    }
}

/// `arks daemon` for the repositories in `dir`, and the URL of `r.git`.
fn daemon(dir: &Path) -> (Running, String) {
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let child = arks()
        .args(["daemon", "--export-all", "--enable=receive-pack"])
        .arg("--listen=127.0.0.1")
        .arg(format!("--port={port}"))
        .arg(format!("--base-path={}", dir.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let running = Running(child);
    let end = Instant::now() + Duration::from_secs(60);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < end, "the daemon does not listen");
        std::thread::sleep(Duration::from_millis(20));
    }
    (running, format!("git://127.0.0.1:{port}/r.git"))
}

#[test]
fn a_push_over_the_git_protocol_ends() {
    for client in ["git", env!("CARGO_BIN_EXE_arks")] {
        let (dir, first, second) = repositories(&format!("daemon-{}", client.len()));
        let dir = &dir.0;
        let (_daemon, url) = daemon(dir);
        let push = |refs: &[&str]| {
            let mut c = program(client);
            c.args(["push", "-q", &url])
                .args(refs)
                .current_dir(dir.join("w"));
            let out = in_time(c);
            assert!(out.status.success(), "{client} {refs:?}: {out:?}");
        };
        push(&["main:new"]);
        assert_eq!(branch(dir, "new"), Some(second.clone()));
        push(&["main"]);
        assert_eq!(branch(dir, "main"), Some(second.clone()));
        push(&["main"]);
        push(&[":old"]);
        assert_eq!(branch(dir, "old"), None);
        push(&[":new", &format!("{first}:refs/heads/again")]);
        assert_eq!(branch(dir, "new"), None);
        assert_eq!(branch(dir, "again"), Some(first));
    }
}

#[cfg(unix)]
#[test]
fn push_options_reach_the_hook_as_they_are_given() {
    use std::os::unix::fs::PermissionsExt;
    for client in ["git", env!("CARGO_BIN_EXE_arks")] {
        let (dir, _, _) = repositories(&format!("options-{}", client.len()));
        let dir = &dir.0;
        ok(
            &dir.join("r.git"),
            &["config", "receive.advertisePushOptions", "true"],
        );
        let hook = dir.join("r.git/hooks/pre-receive");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        let text = "#!/bin/sh\nprintf '%s|%s|%s' \"$GIT_PUSH_OPTION_COUNT\" \
                    \"$GIT_PUSH_OPTION_0\" \"$GIT_PUSH_OPTION_1\" >options\n";
        std::fs::write(&hook, text).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (_daemon, url) = daemon(dir);
        let mut c = program(client);
        c.args([
            "push",
            "-q",
            "-o",
            "a b",
            "-o",
            "push-option c",
            &url,
            "main",
        ])
        .current_dir(dir.join("w"));
        let out = in_time(c);
        assert!(out.status.success(), "{client}: {out:?}");
        let options = std::fs::read_to_string(dir.join("r.git/options")).unwrap();
        assert_eq!(options, "2|a b|push-option c", "{client}");
    }
}
