//! End-to-end CLI tests: the plain-Git-remote refusal of `arks lane push --onto` and
//! `arks push --onto` names a command that works as written (#988).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.4 item 3.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Lane Tester")
        .env("GIT_AUTHOR_EMAIL", "lane@example.com")
        .env("GIT_COMMITTER_NAME", "Lane Tester")
        .env("GIT_COMMITTER_EMAIL", "lane@example.com")
        .env("ARKS_ACTOR", "lane-tester")
        .env("ARKS_PERSONALITY", "arks")
        .output()
        .expect("spawn arks")
}

fn ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn body(extra: &[&str]) -> String {
    let mut s: String = (1..=30).map(|n| format!("{n}\n")).collect();
    for e in extra {
        s.push_str(e);
        s.push('\n');
    }
    s
}

/// Workspace with lanes `la` (`pkg-a`) and `lb` (`pkg-b`), one commit each, and a local
/// bare repository as the plain Git remote `origin` holding `main`.
fn repo_with_plain_remote() -> (TempDir, PathBuf, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    let remote = dir.path().join("remote.git");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::create_dir_all(root.join("pkg-b")).unwrap();
    fs::create_dir_all(&remote).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("pkg-a/x"), body(&[])).unwrap();
    fs::write(root.join("pkg-b/y"), body(&[])).unwrap();
    ok(&run_arks(&root, &["add", "-A"]), "add");
    ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
    ok(&run_arks(&remote, &["init", "--bare"]), "init bare");
    ok(
        &run_arks(&root, &["remote", "add", "origin", "../remote.git"]),
        "remote add",
    );
    ok(&run_arks(&root, &["push", "origin", "main"]), "push main");
    for (lane, pkg, holder, file, line) in [
        ("la", "pkg-a", "a", "pkg-a/x", "a1"),
        ("lb", "pkg-b", "b", "pkg-b/y", "b1"),
    ] {
        ok(&run_arks(&root, &["lane", "create", lane]), "lane create");
        ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", pkg, "--lane", lane, "--holder", holder, "--ttl",
                    "600",
                ],
            ),
            "lease",
        );
        fs::write(root.join(file), body(&[line])).unwrap();
        ok(
            &run_arks(&root, &["lane", "commit", lane, "-m", "one"]),
            "lane commit",
        );
    }
    (dir, root, remote)
}

fn rev(cwd: &Path, name: &str) -> String {
    ok(&run_arks(cwd, &["rev-parse", name]), "rev-parse")
        .trim()
        .to_string()
}

/// The refusal text of a failing command, asserting it is the plain-remote refusal.
fn refusal(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(1), "plain remote must be refused");
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.contains("is a plain Git"), "unexpected refusal: {err}");
    err
}

/// The complete `arks push --onto ... --fallback` command the refusal names, as argv
/// without the leading `arks`.
fn advised_command(err: &str) -> Vec<String> {
    let start = err
        .find("`arks push --onto ")
        .unwrap_or_else(|| panic!("refusal names no complete fallback command: {err}"));
    let rest = &err[start + 1..];
    let cmd = &rest[..rest.find('`').expect("closing backtick")];
    assert!(cmd.ends_with(" --fallback"), "advised command: {cmd}");
    cmd.split_whitespace().skip(1).map(String::from).collect()
}

#[test]
fn lane_push_onto_refusal_names_a_command_that_works() {
    let (_dir, root, remote) = repo_with_plain_remote();
    let head = rev(&root, "refs/arks/lanes/la");

    let err = refusal(&run_arks(&root, &["lane", "push", "la", "--onto", "main"]));
    assert!(
        !err.contains("pass `--fallback`"),
        "refusal must not tell the user to pass a flag `arks lane push` rejects: {err}"
    );
    let advised = advised_command(&err);
    assert_eq!(
        advised,
        ["push", "--onto", "main", "-r", &head, "--fallback"],
        "refusal: {err}"
    );

    // `arks lane push` itself still has no `--fallback`.
    let rejected = run_arks(
        &root,
        &["lane", "push", "la", "--onto", "main", "--fallback"],
    );
    assert_eq!(rejected.status.code(), Some(2));

    // The advised command, run exactly as printed, lands the lane head on the remote.
    let argv: Vec<&str> = advised.iter().map(String::as_str).collect();
    ok(&run_arks(&root, &argv), "advised fallback command");
    assert_eq!(rev(&remote, "refs/heads/main"), head);
}

#[test]
fn lane_push_onto_refusal_keeps_the_remote_argument() {
    let (_dir, root, remote) = repo_with_plain_remote();
    let head = rev(&root, "refs/arks/lanes/la");

    let err = refusal(&run_arks(
        &root,
        &["lane", "push", "la", "--onto", "main", "--remote", "origin"],
    ));
    let advised = advised_command(&err);
    assert_eq!(
        advised,
        [
            "push",
            "--onto",
            "main",
            "origin",
            "-r",
            &head,
            "--fallback"
        ],
        "refusal: {err}"
    );
    let argv: Vec<&str> = advised.iter().map(String::as_str).collect();
    ok(&run_arks(&root, &argv), "advised fallback command");
    assert_eq!(rev(&remote, "refs/heads/main"), head);
}

#[test]
fn push_onto_refusal_names_its_own_fallback_invocation() {
    let (_dir, root, _remote) = repo_with_plain_remote();
    let err = refusal(&run_arks(&root, &["push", "--onto", "main"]));
    assert_eq!(
        advised_command(&err),
        ["push", "--onto", "main", "--fallback"],
        "refusal: {err}"
    );
}

#[test]
fn advised_fallback_refuses_a_moved_target() {
    let (_dir, root, remote) = repo_with_plain_remote();
    let lb_head = rev(&root, "refs/arks/lanes/lb");
    // Move the remote `main` to a sibling of the `la` head.
    ok(
        &run_arks(
            &root,
            &["push", "origin", &format!("{lb_head}:refs/heads/main")],
        ),
        "move remote main",
    );

    let err = refusal(&run_arks(&root, &["lane", "push", "la", "--onto", "main"]));
    let advised = advised_command(&err);
    let argv: Vec<&str> = advised.iter().map(String::as_str).collect();
    let out = run_arks(&root, &argv);
    assert!(
        !out.status.success(),
        "a standard push must not overwrite a moved target"
    );
    assert_eq!(rev(&remote, "refs/heads/main"), lb_head);
}
