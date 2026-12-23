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
    // The system configuration may ask for CRLF, as on Windows.
    let lf = ["config", "core.autocrlf", "false"];
    ok(&run_arks(&root, &lf), "config");
    fs::write(root.join("a"), "a1\na2\na3\n").unwrap();
    fs::write(root.join("b"), "b1\n").unwrap();
    fs::write(root.join("keep"), "k1\nk2\nk3\n").unwrap();
    fs::create_dir(root.join("d")).unwrap();
    fs::write(root.join("d/below"), "x\n").unwrap();
    fs::write(root.join("gone"), "x\n").unwrap();
    ok(
        &run_arks(&root, &["add", "a", "b", "keep", "d/below", "gone"]),
        "add",
    );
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

/// Deleted by us, changed by them: their version stays in the tree while the
/// merge is stopped, and an abort takes it away again.
#[test]
fn merge_abort_removes_a_file_the_target_does_not_have() {
    let (_dir, root) = conflicting_branches_with_a_local_edit();
    ok(&run_arks(&root, &["rm", "-q", "b"]), "rm b");
    ok(&run_arks(&root, &["commit", "-m", "drop b"]), "commit");
    let merge = run_arks(&root, &["merge", "side", "-m", "m"]);
    assert!(!merge.status.success(), "the merge must stop");
    ok(&run_arks(&root, &["merge", "--abort"]), "merge --abort");
    assert!(!root.join("b").exists(), "b is gone after the abort");
    assert_eq!(read(&root, "keep"), KEEP_WIP);
    assert_eq!(
        ok(&run_arks(&root, &["status", "--porcelain"]), "status").trim_end(),
        " M keep"
    );
}

/// Bytes of `a` after a stopped merge of `side` and `merge --abort`.
fn a_after_abort(prepare: impl Fn(&Path)) -> Vec<u8> {
    let (_dir, root) = conflicting_branches_with_a_local_edit();
    prepare(&root);
    let merge = run_arks(&root, &["merge", "side", "-m", "m"]);
    assert!(!merge.status.success(), "the merge must stop");
    ok(&run_arks(&root, &["merge", "--abort"]), "merge --abort");
    assert_eq!(read(&root, "keep"), KEEP_WIP);
    fs::read(root.join("a")).unwrap()
}

/// The files an abort rewrites are written as a checkout writes them.
#[test]
fn merge_abort_writes_files_in_checkout_form() {
    let config = |root: &Path, key: &str, value: &str| {
        ok(&run_arks(root, &["config", key, value]), "config");
    };
    let crlf = b"a1\r\nmain\r\na3\r\n";
    assert_eq!(
        a_after_abort(|root| {
            fs::write(root.join(".git/info/attributes"), "a text eol=crlf\n").unwrap();
        }),
        crlf
    );
    assert_eq!(
        a_after_abort(|root| config(root, "core.autocrlf", "true")),
        crlf
    );
    #[cfg(unix)]
    assert_eq!(
        a_after_abort(|root| {
            config(root, "filter.up.smudge", "tr a-z A-Z");
            config(root, "filter.up.clean", "tr A-Z a-z");
            fs::write(root.join(".gitattributes"), "a filter=up\n").unwrap();
        }),
        b"A1\nMAIN\nA3\n"
    );
}

/// An attribute file that the merge brought in no longer counts.
#[test]
fn merge_abort_converts_by_the_attributes_it_restores() {
    let (_dir, root) = conflicting_branches_with_a_local_edit();
    fs::write(root.join("keep"), "k1\nk2\nk3\n").unwrap();
    ok(&run_arks(&root, &["switch", "side"]), "switch side");
    fs::write(root.join(".gitattributes"), "a text eol=crlf\n").unwrap();
    ok(&run_arks(&root, &["add", ".gitattributes"]), "add");
    ok(&run_arks(&root, &["commit", "-m", "attributes"]), "commit");
    ok(&run_arks(&root, &["switch", "main"]), "switch main");
    let merge = run_arks(&root, &["merge", "side", "-m", "m"]);
    assert!(!merge.status.success(), "the merge must stop");
    ok(&run_arks(&root, &["merge", "--abort"]), "merge --abort");
    assert_eq!(fs::read(root.join("a")).unwrap(), b"a1\nmain\na3\n");
}

/// The index of a stopped merge names another submodule commit: the abort puts
/// the entry back and leaves the directory of the submodule alone.
#[test]
fn merge_abort_restores_a_submodule_entry() {
    let (_dir, root) = conflicting_branches_with_a_local_edit();
    let point_at = |digit: &str| {
        let info = format!("160000,{},sub", digit.repeat(40));
        ok(
            &run_arks(&root, &["update-index", "--add", "--cacheinfo", &info]),
            "update-index",
        );
    };
    point_at("1");
    ok(&run_arks(&root, &["commit", "-m", "sub"]), "commit");
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("sub/file"), "in the submodule\n").unwrap();
    // The state of a stopped merge, written by hand.
    let side = ok(&run_arks(&root, &["rev-parse", "side"]), "rev-parse");
    fs::write(root.join(".git/MERGE_HEAD"), side).unwrap();
    fs::write(root.join("a"), "a1\nmerged\na3\n").unwrap();
    ok(&run_arks(&root, &["add", "a"]), "add");
    point_at("2");

    ok(&run_arks(&root, &["merge", "--abort"]), "merge --abort");

    let staged = ok(&run_arks(&root, &["ls-files", "-s", "sub"]), "ls-files");
    assert!(
        staged.starts_with(&format!("160000 {} 0", "1".repeat(40))),
        "{staged}"
    );
    assert_eq!(read(&root, "sub/file"), "in the submodule\n");
    assert_eq!(read(&root, "keep"), KEEP_WIP);
    assert_eq!(read(&root, "a"), "a1\nmain\na3\n");
}

/// The merge staged a directory where the target has a file.
#[test]
fn merge_abort_puts_a_file_back_in_the_place_of_a_directory() {
    let (_dir, root) = conflicting_branches_with_a_local_edit();
    let merge = run_arks(&root, &["merge", "side", "-m", "m"]);
    assert!(!merge.status.success(), "the merge must stop");
    ok(&run_arks(&root, &["rm", "-q", "-f", "b"]), "rm b");
    fs::create_dir(root.join("b")).unwrap();
    fs::write(root.join("b/x"), "x\n").unwrap();
    ok(&run_arks(&root, &["add", "b/x"]), "add b/x");
    ok(&run_arks(&root, &["merge", "--abort"]), "merge --abort");
    assert_restored(&root, "merge --abort");
}

/// `merge`, `cherry-pick` and `revert` stop in `a`; the edits of the user are in
/// other files and are made before the command or after it stopped (#1382).
#[test]
fn every_kind_of_edit_beside_the_conflict_stays() {
    let starts = [
        ("merge", ["merge", "--no-edit", "side"]),
        ("cherry-pick", ["cherry-pick", "-x", "side"]),
        ("revert", ["revert", "--no-edit", "HEAD~1"]),
    ];
    for (verb, start) in starts {
        for before in [true, false] {
            let ctx = format!("{verb}, edits before: {before}");
            let (_dir, root) = conflicting_branches_with_a_local_edit();
            fs::write(root.join("keep"), "k1\nk2\nk3\n").unwrap();
            // For `revert`: HEAD~1 and HEAD change the same line.
            fs::write(root.join("a"), "a1\nsecond\na3\n").unwrap();
            ok(&run_arks(&root, &["commit", "-qam", "second"]), "commit");
            fs::write(root.join("a"), "a1\nthird\na3\n").unwrap();
            ok(&run_arks(&root, &["commit", "-qam", "third"]), "commit");
            let edit = || {
                fs::write(root.join("keep"), KEEP_WIP).unwrap();
                fs::write(root.join("d/below"), "mine\n").unwrap();
                fs::remove_file(root.join("gone")).unwrap();
                fs::write(root.join("untracked"), "mine\n").unwrap();
            };
            if before {
                edit();
            }
            assert!(!run_arks(&root, &start).status.success(), "{ctx}: stops");
            if !before {
                edit();
            }
            ok(&run_arks(&root, &[verb, "--abort"]), &ctx);
            assert_eq!(read(&root, "a"), "a1\nthird\na3\n", "{ctx}");
            assert_eq!(read(&root, "b"), "b1\n", "{ctx}");
            assert_eq!(read(&root, "untracked"), "mine\n", "{ctx}");
            assert_eq!(
                ok(&run_arks(&root, &["status", "--porcelain"]), "status"),
                " M d/below\n D gone\n M keep\n?? untracked\n",
                "{ctx}"
            );
        }
    }
}

/// `gone` stays out while the merge is stopped, after the abort, and after a merge that ends.
#[test]
fn files_outside_a_sparse_checkout_stay_out() {
    for command in ["merge", "cherry-pick"] {
        let (_dir, root) = conflicting_branches_with_a_local_edit();
        let stays_out = |when: &str| {
            assert!(!root.join("gone").exists(), "{command}, {when}");
            let listed = ok(&run_arks(&root, &["ls-files", "-v", "gone"]), "ls-files -v");
            assert_eq!(listed, "S gone\n", "{command}, {when}");
        };
        let set = ["sparse-checkout", "set", "--no-cone", "/*", "!/gone"];
        ok(&run_arks(&root, &set), "sparse-checkout set");
        stays_out("before");
        assert!(!run_arks(&root, &[command, "side"]).status.success());
        stays_out("stopped");
        ok(&run_arks(&root, &[command, "--abort"]), "abort");
        stays_out("aborted");
        ok(
            &run_arks(&root, &["reset", "-q", "--soft", "HEAD~1"]),
            "reset",
        );
        ok(
            &run_arks(&root, &["checkout", "-q", "HEAD", "--", "a"]),
            "checkout",
        );
        let other = ["commit", "-q", "--allow-empty", "-m", "other"];
        ok(&run_arks(&root, &other), "commit");
        ok(&run_arks(&root, &[command, "side"]), "without a conflict");
        stays_out("ended");
    }
}
