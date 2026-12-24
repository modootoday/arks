//! End-to-end CLI tests for the client hooks of `cherry-pick`, `revert`,
//! `rebase`, `pull --rebase`, `am` and `push --dry-run` (#1004).
//!
//! Git behaviour: githooks(5) <https://git-scm.com/docs/githooks>. The
//! sequencer commits with a given message, so it runs `prepare-commit-msg`
//! (source `message`) and `post-commit` but neither `pre-commit` nor
//! `commit-msg`; a rebase adds `post-checkout` for the new base and
//! `post-rewrite rebase` at the end.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const HOOKS: &[&str] = &[
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "post-rewrite",
    "post-checkout",
    "pre-rebase",
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-push",
];

fn arks_env(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Hook Tester")
        .env("GIT_AUTHOR_EMAIL", "hook@example.com")
        .env("GIT_COMMITTER_NAME", "Hook Tester")
        .env("GIT_COMMITTER_EMAIL", "hook@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_EDITOR")
        .env_remove("EDITOR");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

fn arks(cwd: &Path, args: &[&str]) -> Output {
    arks_env(cwd, args, &[])
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn write_hook(root: &Path, name: &str, body: &str) {
    let path = root.join(".git/hooks").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// The logging hook: `<name>` plus, per hook, what the tests look at.
/// `post-rewrite` and `pre-push` add the number of stdin lines, the message
/// hooks the source argument, `pre-rebase` its arguments.
fn logging_hook(name: &str) -> String {
    let detail = match name {
        "post-rewrite" | "pre-push" => "$1 $(wc -l | tr -d ' ')",
        "prepare-commit-msg" => "$2",
        "pre-rebase" => "$1 $2",
        "post-checkout" => "$3",
        "applypatch-msg" => "$(basename \"$1\")",
        _ => "",
    };
    format!("echo \"{name} {detail}\" >> \"$GIT_DIR/hooks.log\"")
}

/// `main`: base - m1. `topic`: base - t1 - t2. A bare `up.git` is `origin`.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    let commit = |name: &str| {
        fs::write(root.join(name), format!("{name}\n")).unwrap();
        out(&root, &["add", name]);
        out(&root, &["commit", "-qm", name]);
    };
    commit("base");
    out(&root, &["switch", "-q", "-c", "topic"]);
    commit("t1");
    commit("t2");
    out(&root, &["switch", "-q", "main"]);
    commit("m1");
    out(dir.path(), &["init", "-q", "--bare", "up.git"]);
    out(&root, &["remote", "add", "origin", "../up.git"]);
    for h in HOOKS {
        write_hook(&root, h, &logging_hook(h));
    }
    (dir, root)
}

/// Run `args` and return (exit code, the hook lines logged).
fn hooks_of_env(root: &Path, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, Vec<String>) {
    let log = root.join(".git/hooks.log");
    let _ = fs::remove_file(&log);
    let code = arks_env(root, args, env).status.code();
    let ran = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect();
    (code, ran)
}

fn hooks_of(root: &Path, args: &[&str]) -> (Option<i32>, Vec<String>) {
    hooks_of_env(root, args, &[])
}

fn subject(root: &Path) -> String {
    out(root, &["log", "-1", "--format=%s"]).trim().to_string()
}

const PICK: [&str; 2] = ["prepare-commit-msg message", "post-commit"];

#[test]
fn cherry_pick_and_revert_run_the_sequencer_commit_hooks() {
    let (_dir, root) = repo();
    assert_eq!(
        hooks_of(&root, &["cherry-pick", "topic"]),
        (Some(0), PICK.map(String::from).to_vec())
    );
    assert_eq!(
        hooks_of(&root, &["revert", "--no-edit", "HEAD"]),
        (Some(0), PICK.map(String::from).to_vec())
    );
    // Without a commit there is nothing for the hooks to see.
    assert_eq!(
        hooks_of(&root, &["cherry-pick", "-n", "topic~1"]),
        (Some(0), Vec::new())
    );
    out(&root, &["reset", "-q", "--hard"]);
    // One pair per commit.
    let (code, ran) = hooks_of(&root, &["cherry-pick", "topic~1"]);
    assert_eq!((code, ran.len()), (Some(0), 2));

    // prepare-commit-msg may edit the message.
    let (_dir, root) = repo();
    write_hook(
        &root,
        "prepare-commit-msg",
        "echo 'added by hook' >> \"$1\"",
    );
    out(&root, &["cherry-pick", "topic~1"]);
    assert_eq!(
        out(&root, &["log", "-1", "--format=%B"]).trim(),
        "t1\nadded by hook"
    );
}

#[test]
fn rebase_runs_checkout_commit_and_rewrite_hooks() {
    let expected = |pre_rebase: &str| -> Vec<String> {
        vec![
            pre_rebase.to_string(),
            "post-checkout 1".into(),
            PICK[0].into(),
            PICK[1].into(),
            PICK[0].into(),
            PICK[1].into(),
            "post-rewrite rebase 2".into(),
        ]
    };
    let (_dir, root) = repo();
    out(&root, &["switch", "-q", "topic"]);
    assert_eq!(
        hooks_of(&root, &["rebase", "main"]),
        (Some(0), expected("pre-rebase main"))
    );
    // Nothing to do: no hook at all, not even pre-rebase.
    assert_eq!(hooks_of(&root, &["rebase", "main"]), (Some(0), Vec::new()));

    // `rebase <upstream> <branch>` switches as part of the rebase: one
    // post-checkout, for the new base.
    let (_dir, root) = repo();
    assert_eq!(
        hooks_of(&root, &["rebase", "main", "topic"]),
        (Some(0), expected("pre-rebase main topic"))
    );
    assert_eq!(out(&root, &["branch", "--show-current"]).trim(), "topic");

    // A refusing pre-rebase leaves the branch and the local change alone.
    let (_dir, root) = repo();
    write_hook(&root, "pre-rebase", "exit 1");
    fs::write(root.join("base"), "local edit\n").unwrap();
    let (code, ran) = hooks_of(&root, &["rebase", "--autostash", "main", "topic"]);
    assert_eq!(code, Some(1));
    assert_eq!(ran, Vec::<String>::new());
    assert_eq!(out(&root, &["branch", "--show-current"]).trim(), "main");
    assert_eq!(out(&root, &["status", "--porcelain"]), " M base\n");
    assert_eq!(out(&root, &["stash", "list"]), "");
    // ... and does not get a say when the branch is already up to date.
    out(&root, &["checkout", "-q", "--", "base"]);
    let o = arks(&root, &["rebase", "main~1", "topic"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// A refusing pre-rebase changes nothing: the edit is in the work tree, not in the stash.
/// Measured with git 2.56.1; 2.43.0 ends with 128 and keeps the edit in its state directory.
#[test]
fn an_edit_comes_back_when_pre_rebase_refuses() {
    for (at, args) in [
        ("topic", &["main", "topic"][..]),
        ("topic", &["main", "refs/heads/topic"]),
        ("topic", &["main"]),
        ("main", &["main", "topic"]),
        ("topic~1", &["main", "topic"]),
        ("topic~0", &["main"]),
    ] {
        for backend in ["--merge", "--apply"] {
            let (_dir, root) = repo();
            write_hook(&root, "pre-rebase", "exit 1");
            let state = || {
                let head = ["rev-parse", "--symbolic-full-name", "HEAD"];
                let commit = out(&root, &["rev-parse", "HEAD", "topic", "main"]);
                format!("{}{commit}", out(&root, &head))
            };
            out(&root, &["checkout", "-q", at]);
            let before = state();
            fs::write(root.join("base"), "local edit\n").unwrap();
            let call = [&["rebase", backend, "--autostash"][..], args].concat();
            let o = arks(&root, &call);
            assert_eq!(o.status.code(), Some(1), "{at} {call:?}");
            assert_eq!(state(), before, "{at} {call:?}");
            assert_eq!(out(&root, &["status", "--porcelain"]), " M base\n");
            assert_eq!(
                fs::read_to_string(root.join("base")).unwrap(),
                "local edit\n"
            );
            assert_eq!(out(&root, &["stash", "list"]), "", "{at} {call:?}");
            assert!(!root.join(".git/rebase-merge").exists());
            assert!(!root.join(".git/rebase-apply").exists());
        }
    }
}

#[test]
fn rebase_squash_reports_the_amend() {
    let (_dir, root) = repo();
    out(&root, &["switch", "-q", "topic"]);
    let (code, ran) = hooks_of_env(
        &root,
        &["rebase", "-i", "main"],
        &[
            ("GIT_SEQUENCE_EDITOR", "sed -i -e 2s/pick/squash/"),
            ("GIT_EDITOR", "true"),
        ],
    );
    assert_eq!(code, Some(0));
    assert_eq!(
        ran,
        [
            "pre-rebase main",
            "post-checkout 1",
            PICK[0],
            PICK[1],
            PICK[0],
            PICK[1],
            "post-rewrite amend 1",
            // Both originals map to the melded commit.
            "post-rewrite rebase 2",
        ]
        .map(|s| s.trim_end().to_string())
    );
    assert_eq!(
        out(&root, &["rev-list", "--count", "main..HEAD"]).trim(),
        "1"
    );
}

#[test]
fn pull_rebase_runs_the_rebase_hooks() {
    let (_dir, root) = repo();
    out(&root, &["switch", "-q", "topic"]);
    let (code, ran) = hooks_of(&root, &["pull", "--rebase", ".", "main"]);
    assert_eq!(code, Some(0));
    assert!(ran[0].starts_with("pre-rebase "), "{ran:?}");
    assert_eq!(
        ran[1..],
        [
            "post-checkout 1",
            PICK[0],
            PICK[1],
            PICK[0],
            PICK[1],
            "post-rewrite rebase 2"
        ]
    );
}

#[test]
fn am_runs_the_applypatch_hooks() {
    let (dir, root) = repo();
    let patches = dir.path().join("p");
    out(
        &root,
        &[
            "format-patch",
            "-q",
            "-2",
            "topic",
            "-o",
            patches.to_str().unwrap(),
        ],
    );
    let mut files: Vec<String> = fs::read_dir(&patches)
        .unwrap()
        .map(|e| e.unwrap().path().to_string_lossy().into_owned())
        .collect();
    files.sort();
    let one = [
        "applypatch-msg final-commit",
        "pre-applypatch",
        "post-applypatch",
    ];
    let (code, ran) = hooks_of(&root, &["am", &files[0], &files[1]]);
    assert_eq!(code, Some(0));
    assert_eq!(ran, [one, one].concat());
    assert_eq!(subject(&root), "t2");

    // applypatch-msg edits the message through the file it is given.
    out(&root, &["reset", "-q", "--hard", "HEAD~2"]);
    write_hook(&root, "applypatch-msg", "echo edited > \"$1\"");
    out(&root, &["am", &files[0]]);
    assert_eq!(subject(&root), "edited");

    // ... and stops the patch when it fails; nothing is applied.
    out(&root, &["reset", "-q", "--hard", "HEAD~1"]);
    write_hook(&root, "applypatch-msg", "exit 1");
    let o = arks(&root, &["am", &files[0]]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&o.stderr), "");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
    assert!(root.join(".git/rebase-apply").is_dir());
    out(&root, &["am", "--abort"]);

    // pre-applypatch sees the applied patch; when it fails the patch stays
    // applied and `am --continue` commits it.
    write_hook(&root, "applypatch-msg", "exit 0");
    write_hook(
        &root,
        "pre-applypatch",
        "test -f t1 || echo 'work tree not updated' >&2; exit 1",
    );
    let o = arks(&root, &["am", &files[0]]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&o.stderr), "");
    assert_eq!(out(&root, &["status", "--porcelain"]), "A  t1\n");
    assert_eq!(subject(&root), "m1");
    write_hook(&root, "pre-applypatch", "exit 0");
    out(&root, &["am", "--continue"]);
    assert_eq!(subject(&root), "t1");
    assert!(!root.join(".git/rebase-apply").exists());
}

#[test]
fn push_dry_run_still_asks_pre_push() {
    let (dir, root) = repo();
    let run = ["pre-push origin 1".to_string()];
    assert_eq!(
        hooks_of(&root, &["push", "--dry-run", "origin", "main"]),
        (Some(0), run.to_vec())
    );
    // Nothing was sent.
    assert_eq!(
        out(dir.path(), &["--git-dir", "up.git", "for-each-ref"]),
        ""
    );

    // The hook is handed a `GIT_DIR` a shell can use (it logged through it
    // above), and its refusal stops a dry run too.
    write_hook(&root, "pre-push", "exit 1");
    assert_eq!(
        arks(&root, &["push", "--dry-run", "origin", "main"])
            .status
            .code(),
        Some(1)
    );
    write_hook(&root, "pre-push", &logging_hook("pre-push"));
    assert_eq!(
        hooks_of(&root, &["push", "origin", "main"]),
        (Some(0), run.to_vec())
    );
    assert_ne!(
        out(dir.path(), &["--git-dir", "up.git", "for-each-ref"]),
        ""
    );
}
