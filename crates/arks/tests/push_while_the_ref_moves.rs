//! A push while somebody else changes the same ref: the ref must have the id that the push has
//! seen, else it stays as it is, also with `--force`.
//! Cite: <https://git-scm.com/docs/gitprotocol-pack> (the old id of a command). The results are
//! those of git 2.43.0 and 2.56.1. `pre-push` stands for the other person, a script for ssh, and
//! git is the receiving end of ssh.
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

struct Pair {
    tmp: TempDir,
}

impl Pair {
    /// `server` has `main`, `side` and the tag `t` at the first commit, and `theirs`, a second
    /// one. `client` has another second commit, `ours`, on `main` and `side`.
    fn new(over_ssh: bool) -> Pair {
        let pair = Pair {
            tmp: tempfile::tempdir().unwrap(),
        };
        let (server, client) = (pair.at("server"), pair.at("client"));
        fs::create_dir(&server).unwrap();
        fs::create_dir(&client).unwrap();
        ok(&server, &["init", "-q", "--bare", "-b", "theirs"]);
        ok(&client, &["init", "-q", "-b", "main"]);
        ok(&client, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let there = server.to_str().unwrap();
        ok(
            &client,
            &["push", "-q", there, "main", "main:side", "main:refs/tags/t"],
        );
        ok(&client, &["checkout", "-q", "-b", "other"]);
        ok(&client, &["commit", "-q", "--allow-empty", "-m", "theirs"]);
        ok(&client, &["push", "-q", there, "other:refs/heads/theirs"]);
        ok(&client, &["checkout", "-q", "main"]);
        ok(&client, &["branch", "-q", "-D", "other"]);
        ok(&client, &["commit", "-q", "--allow-empty", "-m", "ours"]);
        ok(&client, &["branch", "side"]);
        let url = match over_ssh {
            true => format!("ssh://host{there}"),
            false => there.to_string(),
        };
        ok(&client, &["remote", "add", "o", &url]);
        // host, then `git-receive-pack '<path>'`
        let ssh = "eval \"set -- $2\"\nexec git \"${1#git-}\" \"$2\"";
        script(&pair.at("ssh"), ssh);
        pair
    }

    fn at(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// What the other person does on the server while a push of `client` runs.
    fn meanwhile(&self, args: &str) {
        let hooks = self.at("client/.git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        let there = self.at("server");
        let text = format!(
            "cat >/dev/null\nunset GIT_DIR GIT_WORK_TREE\ncd '{}' && '{ARKS}' {args}",
            there.display()
        );
        script(&hooks.join("pre-push"), &text);
    }

    fn refs(&self) -> String {
        let format = "--format=%(refname:short) %(subject)";
        ok(&self.at("server"), &["for-each-ref", format])
    }

    fn set(&self, name: &str, to: &str) {
        ok(&self.at("server"), &["update-ref", name, to]);
    }

    fn refused(&self, args: &[&str], after: &str) -> String {
        let (code, _, err) = run(&self.at("client"), &[&["push"][..], args].concat());
        assert_eq!(code, Some(1), "{args:?}: {err}");
        assert!(err.contains(" ! [remote rejected] "), "{args:?}: {err}");
        assert_eq!(self.refs(), after, "{args:?}: {err}");
        err
    }
}

fn the_other_one_wins(over_ssh: bool) {
    let pair = Pair::new(over_ssh);
    let first = ok(&pair.at("server"), &["rev-parse", "main"]);
    let first = first.trim();

    pair.meanwhile("update-ref refs/heads/main theirs");
    let after = "main theirs\nside one\ntheirs theirs\nt one\n";
    let lease = format!("--force-with-lease=main:{first}");
    for args in [
        &["o", "main"][..],
        &["--force", "o", "main"],
        &["o", "+main"],
        &[&lease, "o", "main"],
    ] {
        pair.refused(args, after);
        pair.set("refs/heads/main", first);
    }
    // The other refs of the push go through.
    let both = "main theirs\nside ours\ntheirs theirs\nt one\n";
    pair.refused(&["o", "main", "side"], both);
    pair.set("refs/heads/main", first);
    pair.set("refs/heads/side", first);

    pair.meanwhile("update-ref refs/heads/side theirs");
    let moved = "main one\nside theirs\ntheirs theirs\nt one\n";
    pair.refused(&["o", ":side"], moved);
    pair.set("refs/heads/side", first);

    pair.meanwhile("update-ref refs/heads/new theirs");
    let new = "main one\nnew theirs\nside one\ntheirs theirs\nt one\n";
    pair.refused(&["o", "main:new"], new);
    ok(&pair.at("server"), &["update-ref", "-d", "refs/heads/new"]);

    pair.meanwhile("update-ref refs/tags/t theirs");
    let tag = "main one\nside one\ntheirs theirs\nt theirs\n";
    pair.refused(&["--force", "o", "main:refs/tags/t"], tag);
    pair.set("refs/tags/t", first);

    pair.meanwhile("update-ref -d refs/heads/main");
    pair.refused(&["o", "main"], "side one\ntheirs theirs\nt one\n");
    pair.set("refs/heads/main", first);

    pair.meanwhile("rev-parse -q --verify main");
    ok(&pair.at("client"), &["push", "-q", "o", "main", ":side"]);
    assert_eq!(pair.refs(), "main ours\ntheirs theirs\nt one\n");
}

#[test]
fn over_ssh() {
    the_other_one_wins(true);
}

#[test]
fn by_path() {
    the_other_one_wins(false);
}

#[test]
fn by_path_none_is_changed_with_atomic() {
    let pair = Pair::new(false);
    pair.meanwhile("update-ref refs/heads/side theirs");
    let after = "main one\nside theirs\ntheirs theirs\nt one\n";
    let err = pair.refused(&["--atomic", "o", "main", "side"], after);
    let all = "(atomic transaction failed)";
    assert_eq!(err.matches(all).count(), 2, "{err}");
}

#[test]
fn by_path_a_symbolic_ref_whose_branch_moves() {
    let pair = Pair::new(false);
    let alias = ["symbolic-ref", "refs/heads/alias", "refs/heads/side"];
    ok(&pair.at("server"), &alias);
    pair.meanwhile("update-ref refs/heads/side theirs");
    let after = "alias theirs\nmain one\nside theirs\ntheirs theirs\nt one\n";
    for refspec in ["+main:alias", ":alias"] {
        pair.refused(&["o", refspec], after);
        assert_eq!(ok(&pair.at("server"), &alias[..2]).trim(), alias[2]);
        pair.set("refs/heads/side", "main");
    }
}

#[test]
fn by_path_the_reason_is_told() {
    let pair = Pair::new(false);
    let id = |name| ok(&pair.at("server"), &["rev-parse", name]);
    let (first, theirs) = (id("main"), id("theirs"));
    pair.meanwhile("update-ref refs/heads/main theirs");
    let after = "main theirs\nside one\ntheirs theirs\nt one\n";
    let err = pair.refused(&["o", "main"], after);
    let why = format!(
        "remote: error: cannot lock ref 'refs/heads/main': is at {} but expected {}",
        theirs.trim(),
        first.trim()
    );
    assert!(err.starts_with(&why), "{err}");
    // git 2.43.0 has one reason for all.
    let short = ["incorrect old value provided", "failed to update ref"];
    let line = |s: &&str| err.contains(&format!(" ! [remote rejected] main -> main ({s})\n"));
    assert!(short.iter().any(line), "{err}");
}
