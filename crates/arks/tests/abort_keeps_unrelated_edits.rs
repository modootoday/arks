//! End-to-end CLI tests: aborting or skipping a conflicted merge / cherry-pick
//! keeps uncommitted edits in paths the operation never touched (#1002).
//!
//! Git behaviour: git-merge(1) `--abort` and git-cherry-pick(1) `--abort` /
//! `--skip` restore with `reset --merge` semantics (git-reset(1)).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Abort Tester")
        .env("GIT_AUTHOR_EMAIL", "abort@example.com")
        .env("GIT_COMMITTER_NAME", "Abort Tester")
        .env("GIT_COMMITTER_EMAIL", "abort@example.com")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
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

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel))
        .unwrap()
        .replace("\r\n", "\n")
}

const KEEP_WIP: &str = "k1\nwip\nk3\n";

/// `main` and `side` both change line 2 of `a` (a conflict); `side` also
/// appends to `b` (merges cleanly). `keep` carries an uncommitted edit.
fn conflicting_branches_with_a_local_edit() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("a"), "a1\na2\na3\n").unwrap();
    fs::write(root.join("b"), "b1\n").unwrap();
    fs::write(root.join("keep"), "k1\nk2\nk3\n").unwrap();
    ok(&run_arks(&root, &["add", "a", "b", "keep"]), "add");
    ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    ok(
        &run_arks(&root, &["switch", "-c", "side"]),
        "switch -c side",
    );
    fs::write(root.join("a"), "a1\nside\na3\n").unwrap();
    fs::write(root.join("b"), "b1\nside-b\n").unwrap();
    ok(&run_arks(&root, &["commit", "-am", "side"]), "commit side");
    ok(&run_arks(&root, &["switch", "main"]), "switch main");
    fs::write(root.join("a"), "a1\nmain\na3\n").unwrap();
    ok(&run_arks(&root, &["commit", "-am", "main"]), "commit main");
    fs::write(root.join("keep"), KEEP_WIP).unwrap();
    (dir, root)
}

fn assert_restored(root: &Path, ctx: &str) {
    assert_eq!(read(root, "keep"), KEEP_WIP, "{ctx}: the local edit stays");
    assert_eq!(
        read(root, "a"),
        "a1\nmain\na3\n",
        "{ctx}: the conflict is undone"
    );
    assert_eq!(
        read(root, "b"),
        "b1\n",
        "{ctx}: the clean merge result is undone"
    );
    assert_eq!(
        ok(&run_arks(root, &["status", "--porcelain"]), "status").trim_end(),
        " M keep",
        "{ctx}"
    );
    for state in ["MERGE_HEAD", "CHERRY_PICK_HEAD"] {
        assert!(
            !root.join(".git").join(state).exists(),
            "{ctx}: {state} is gone"
        );
    }
}

#[test]
fn merge_abort_keeps_an_unrelated_local_edit() {
    let (_dir, root) = conflicting_branches_with_a_local_edit();
    let merge = run_arks(&root, &["merge", "side", "-m", "m"]);
    assert!(
        !merge.status.success(),
        "the merge must stop on the conflict"
    );
    ok(&run_arks(&root, &["merge", "--abort"]), "merge --abort");
    assert_restored(&root, "merge --abort");
}

#[test]
fn cherry_pick_abort_and_skip_keep_an_unrelated_local_edit() {
    for verb in ["--abort", "--skip"] {
        let (_dir, root) = conflicting_branches_with_a_local_edit();
        let pick = run_arks(&root, &["cherry-pick", "side"]);
        assert!(
            !pick.status.success(),
            "the cherry-pick must stop on the conflict"
        );
        ok(
            &run_arks(&root, &["cherry-pick", verb]),
            &format!("cherry-pick {verb}"),
        );
        assert_restored(&root, &format!("cherry-pick {verb}"));
    }
}
