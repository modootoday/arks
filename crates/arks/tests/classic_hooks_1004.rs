//! End-to-end CLI tests for the client hooks of the classic verbs (#1004):
//! `prepare-commit-msg`, `post-commit`, `post-rewrite`, `pre-merge-commit`,
//! `post-merge`, `post-checkout` and `pre-rebase`.
//!
//! Git behaviour: githooks(5) <https://git-scm.com/docs/githooks> (which hook
//! runs for which command, its arguments, and which ones gate the command).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const HOOKS: &[&str] = &[
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "post-rewrite",
];

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Hook Tester")
        .env("GIT_AUTHOR_EMAIL", "hook@example.com")
        .env("GIT_COMMITTER_NAME", "Hook Tester")
        .env("GIT_COMMITTER_EMAIL", "hook@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_EDITOR")
        .env_remove("EDITOR")
        .output()
        .expect("spawn arks")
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

/// `main` (a, b; b edited) and `side` (a edited) diverge from `init`; every
/// hook appends `<name> <argc> <arg2> <arg3>` to `.git/hooks.log`.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), "1\n2\n3\n").unwrap();
    fs::write(root.join("b"), "1\n2\n3\n").unwrap();
    out(&root, &["add", "a", "b"]);
    out(&root, &["commit", "-qm", "init"]);
    out(&root, &["switch", "-q", "-c", "side"]);
    fs::write(root.join("a"), "1\n2\nside\n").unwrap();
    out(&root, &["commit", "-qam", "side"]);
    out(&root, &["switch", "-q", "main"]);
    fs::write(root.join("b"), "main\n2\n3\n").unwrap();
    out(&root, &["commit", "-qam", "main"]);
    for h in HOOKS {
        write_hook(
            &root,
            h,
            &format!("echo \"{h} $# $2 $3\" >> \"$(git rev-parse --git-dir)/hooks.log\""),
        );
    }
    (dir, root)
}

/// Run `args` and return (success, the hooks that ran as `name argc arg2 arg3`).
fn hooks_of(root: &Path, args: &[&str]) -> (bool, Vec<String>) {
    let log = root.join(".git/hooks.log");
    let _ = fs::remove_file(&log);
    let ok = arks(root, args).status.success();
    let ran = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect();
    (ok, ran)
}

fn names(ran: &[String]) -> Vec<&str> {
    ran.iter()
        .map(|l| l.split(' ').next().unwrap_or(""))
        .collect()
}

#[test]
fn commit_runs_prepare_commit_msg_post_commit_and_post_rewrite() {
    let (_dir, root) = repo();
    fs::write(root.join("a"), "1\n2\n3\nx\n").unwrap();
    let (ok, ran) = hooks_of(&root, &["commit", "-qam", "c1"]);
    assert!(ok);
    assert_eq!(
        ran,
        [
            "pre-commit 0",
            "prepare-commit-msg 2 message",
            "commit-msg 1",
            "post-commit 0"
        ]
    );

    let (ok, ran) = hooks_of(&root, &["commit", "-q", "--amend", "-m", "c1b"]);
    assert!(ok);
    assert_eq!(
        names(&ran),
        [
            "pre-commit",
            "prepare-commit-msg",
            "commit-msg",
            "post-commit",
            "post-rewrite"
        ]
    );
    assert_eq!(ran[4], "post-rewrite 1");

    // --no-verify skips the two verifying hooks only.
    fs::write(root.join("a"), "1\n2\n3\ny\n").unwrap();
    let (ok, ran) = hooks_of(&root, &["commit", "-q", "--no-verify", "-am", "c2"]);
    assert!(ok);
    assert_eq!(names(&ran), ["prepare-commit-msg", "post-commit"]);
}

#[test]
fn prepare_commit_msg_can_edit_the_message_and_post_rewrite_gets_both_ids() {
    let (_dir, root) = repo();
    write_hook(&root, "prepare-commit-msg", "echo 'Ticket: T-1' >> \"$1\"");
    write_hook(
        &root,
        "post-rewrite",
        "cat > \"$(git rev-parse --git-dir)/rewrite.log\"",
    );
    fs::write(root.join("a"), "1\n2\n3\nx\n").unwrap();
    out(&root, &["commit", "-qam", "subject"]);
    let body = out(&root, &["log", "-1", "--format=%B"]);
    assert!(body.contains("Ticket: T-1"), "{body}");

    let old = out(&root, &["rev-parse", "HEAD"]).trim().to_string();
    out(&root, &["commit", "-q", "--amend", "-m", "again"]);
    let new = out(&root, &["rev-parse", "HEAD"]).trim().to_string();
    let log = fs::read_to_string(root.join(".git/rewrite.log")).unwrap();
    assert_eq!(log.trim(), format!("{old} {new}"));
}

#[test]
fn merge_runs_its_hooks_and_pre_merge_commit_gates() {
    let (_dir, root) = repo();
    let (ok, ran) = hooks_of(&root, &["merge", "-q", "side", "-m", "m"]);
    assert!(ok);
    assert_eq!(
        ran,
        [
            "pre-merge-commit 0",
            "prepare-commit-msg 2 merge",
            "commit-msg 1",
            "post-merge 1"
        ]
    );

    // A fast-forward makes no commit and runs post-merge only.
    let (_dir, root) = repo();
    out(&root, &["switch", "-q", "-c", "behind", "HEAD~1"]);
    let (ok, ran) = hooks_of(&root, &["merge", "-q", "main"]);
    assert!(ok);
    assert_eq!(names(&ran), ["post-merge"]);

    // A rejecting pre-merge-commit stops before the merge commit and leaves
    // the merge in progress.
    let (_dir, root) = repo();
    write_hook(&root, "pre-merge-commit", "exit 1");
    let merge = arks(&root, &["merge", "-q", "side", "-m", "m"]);
    assert_eq!(merge.status.code(), Some(1));
    assert_eq!(out(&root, &["log", "-1", "--format=%s"]).trim(), "main");
    assert!(root.join(".git/MERGE_HEAD").is_file());
    // --no-verify skips the gate.
    out(&root, &["merge", "--abort"]);
    out(&root, &["merge", "-q", "--no-verify", "side", "-m", "m2"]);
    assert_eq!(out(&root, &["log", "-1", "--format=%s"]).trim(), "m2");
}

#[test]
fn checkout_and_switch_run_post_checkout_with_the_branch_flag() {
    let (_dir, root) = repo();
    let main = out(&root, &["rev-parse", "main"]).trim().to_string();
    let side = out(&root, &["rev-parse", "side"]).trim().to_string();

    write_hook(
        &root,
        "post-checkout",
        "echo \"$1 $2 $3\" >> \"$(git rev-parse --git-dir)/checkout.log\"",
    );
    let last = |root: &Path| {
        fs::read_to_string(root.join(".git/checkout.log"))
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .to_string()
    };
    out(&root, &["checkout", "-q", "side"]);
    assert_eq!(last(&root), format!("{main} {side} 1"));
    out(&root, &["switch", "-q", "main"]);
    assert_eq!(last(&root), format!("{side} {main} 1"));
    out(&root, &["switch", "-q", "-c", "newb"]);
    assert_eq!(last(&root), format!("{main} {main} 1"));
    // A path checkout passes flag 0 and the same commit twice.
    fs::write(root.join("a"), "edited\n").unwrap();
    out(&root, &["checkout", "--", "a"]);
    assert_eq!(last(&root), format!("{main} {main} 0"));
    // The file is restored (line endings follow the host's `core.autocrlf`).
    let restored = fs::read_to_string(root.join("a")).unwrap();
    assert_eq!(restored.replace('\r', ""), "1\n2\n3\n");
}

#[test]
fn pre_rebase_gates_the_rebase() {
    let (_dir, root) = repo();
    out(&root, &["switch", "-q", "side"]);
    write_hook(
        &root,
        "pre-rebase",
        "echo \"$#:$1\" > \"$(git rev-parse --git-dir)/rebase.log\"; exit 1",
    );
    let rebase = arks(&root, &["rebase", "main"]);
    assert!(!rebase.status.success());
    assert!(
        String::from_utf8_lossy(&rebase.stderr).contains("The pre-rebase hook refused to rebase."),
        "{}",
        String::from_utf8_lossy(&rebase.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join(".git/rebase.log"))
            .unwrap()
            .trim(),
        "1:main"
    );
    // Nothing was rebased.
    assert_eq!(out(&root, &["log", "-1", "--format=%s"]).trim(), "side");
    assert_eq!(
        out(&root, &["rev-list", "--count", "HEAD..main"]).trim(),
        "1"
    );

    // --no-verify skips the gate.
    out(&root, &["rebase", "-q", "--no-verify", "main"]);
    assert_eq!(
        out(&root, &["rev-list", "--count", "HEAD..main"]).trim(),
        "0"
    );
}
