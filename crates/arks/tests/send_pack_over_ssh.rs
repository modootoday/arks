//! `send-pack` to a server decides on each ref as `push` does, and sends nothing with
//! `--dry-run`. Cite: <https://git-scm.com/docs/git-send-pack>. The results are those of git
//! 2.43.0 and 2.56.1; a refused ref ends 2.43.0 with 255 and 2.56.1 with 1. A script stands for
//! ssh, and git is the receiving end.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(cwd: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(ARKS)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_SSH_COMMAND", cwd.join("../ssh"))
        .env("GIT_SSH_VARIANT", "simple")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let (code, out, err) = run(cwd, args);
    assert_eq!(code, Some(0), "{args:?}: {err}");
    out
}

fn script(path: &Path, text: &str) {
    fs::write(path, format!("#!/bin/sh\n{text}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

const BEFORE: &str = "main theirs\nside one\n";

/// `server` has `theirs` on `main`, which `client` does not have, and `side` at the first
/// commit. `client` has `ours` on both. The path of `client` and the address of `server`.
fn pair(tmp: &TempDir) -> (PathBuf, String) {
    let at = |name: &str| tmp.path().join(name);
    let (server, client) = (at("server"), at("client"));
    fs::create_dir(&server).unwrap();
    fs::create_dir(&client).unwrap();
    ok(&server, &["init", "-q", "--bare", "-b", "main"]);
    ok(&client, &["init", "-q", "-b", "main"]);
    ok(&client, &["commit", "-q", "--allow-empty", "-m", "one"]);
    let there = server.to_str().unwrap();
    ok(&client, &["push", "-q", there, "main", "main:side"]);
    ok(tmp.path(), &["clone", "-q", there, "other"]);
    ok(
        &at("other"),
        &["commit", "-q", "--allow-empty", "-m", "theirs"],
    );
    ok(&at("other"), &["push", "-q", "origin", "main"]);
    ok(&client, &["commit", "-q", "--allow-empty", "-m", "ours"]);
    ok(&client, &["branch", "side"]);
    // host, then `git-receive-pack '<path>'`
    let ssh = "eval \"set -- $2\"\nexec git \"${1#git-}\" \"$2\"";
    script(&at("ssh"), ssh);
    (client, format!("ssh://host{there}"))
}

fn refs(client: &Path) -> String {
    let format = "--format=%(refname:short) %(subject)";
    ok(&client.join("../server"), &["for-each-ref", format])
}

#[test]
fn a_ref_that_is_no_fast_forward_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (client, url) = pair(&tmp);
    let first = ok(&client, &["rev-parse", "main~1"]);
    let lease = format!("--force-with-lease=main:{}", first.trim());
    for args in [
        &[&url[..], "main:main"][..],
        &["--dry-run", &url, "main:main"],
        &["--atomic", &url, "main", "side"],
        &[&lease, &url, "main:main"],
    ] {
        let (code, _, err) = run(&client, &[&["send-pack"][..], args].concat());
        assert!(matches!(code, Some(1 | 255)), "{args:?}: {code:?} {err}");
        assert!(err.contains(" ! [rejected] "), "{args:?}: {err}");
        assert_eq!(refs(&client), BEFORE, "{args:?}");
    }
    // The other refs go through, and `--force` is the user's word.
    let (code, _, err) = run(&client, &["send-pack", "--all", &url]);
    assert!(matches!(code, Some(1 | 255)), "{code:?} {err}");
    assert_eq!(refs(&client), "main theirs\nside ours\n");
    ok(&client, &["send-pack", "--force", &url, "main:main"]);
    assert_eq!(refs(&client), "main ours\nside ours\n");
}

#[test]
fn a_dry_run_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (client, url) = pair(&tmp);
    for refspec in ["main:refs/heads/new", "side", ":side", "+main"] {
        ok(&client, &["send-pack", "--dry-run", &url, refspec]);
        assert_eq!(refs(&client), BEFORE, "{refspec}");
    }
    ok(
        &client,
        &["send-pack", &url, "main:refs/heads/new", ":side"],
    );
    assert_eq!(refs(&client), "main theirs\nnew ours\n");
}
