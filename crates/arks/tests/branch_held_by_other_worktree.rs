//! End-to-end CLI tests: a branch checked out in another worktree cannot be
//! checked out or deleted (#1006).
//!
//! Git behaviour: git-worktree(1) ("already used by worktree"), git-branch(1)
//! (`-d` / `-D` refuse a branch checked out in a worktree).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Worktree Tester")
        .env("GIT_AUTHOR_EMAIL", "worktree@example.com")
        .env("GIT_COMMITTER_NAME", "Worktree Tester")
        .env("GIT_COMMITTER_EMAIL", "worktree@example.com")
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

fn refused(out: &Output, code: i32, needle: &str, ctx: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(code), "{ctx}: {stderr}");
    assert!(stderr.contains(needle), "{ctx}: {stderr}");
}

fn head_ref(root: &Path) -> String {
    ok(&run_arks(root, &["symbolic-ref", "HEAD"]), "symbolic-ref")
        .trim()
        .to_string()
}

/// Primary checkout `r` on `main`; linked worktree `wt` on `feature`; a free
/// branch `other`.
fn repo_with_linked_worktree() -> (TempDir, PathBuf, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    let wt = dir.path().join("wt");
    fs::create_dir_all(&root).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("a"), "1\n").unwrap();
    ok(&run_arks(&root, &["add", "a"]), "add");
    ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    ok(&run_arks(&root, &["branch", "feature"]), "branch feature");
    ok(&run_arks(&root, &["branch", "other"]), "branch other");
    ok(
        &run_arks(&root, &["worktree", "add", "../wt", "feature"]),
        "worktree add",
    );
    (dir, root, wt)
}

#[test]
fn checkout_and_switch_refuse_a_branch_another_worktree_holds() {
    let (_dir, root, wt) = repo_with_linked_worktree();
    let needle = "'feature' is already used by worktree at";

    refused(
        &run_arks(&root, &["checkout", "feature"]),
        128,
        needle,
        "checkout",
    );
    refused(
        &run_arks(&root, &["switch", "feature"]),
        128,
        needle,
        "switch",
    );
    refused(
        &run_arks(&root, &["checkout", "-B", "feature"]),
        128,
        needle,
        "checkout -B",
    );
    assert_eq!(head_ref(&root), "refs/heads/main", "HEAD did not move");

    // The same rule from the linked worktree towards the primary checkout.
    refused(
        &run_arks(&wt, &["checkout", "main"]),
        128,
        "'main' is already used by worktree at",
        "checkout main from the linked worktree",
    );
    // A worktree may still check out the branch it already holds, and a free one.
    ok(
        &run_arks(&wt, &["checkout", "feature"]),
        "checkout own branch",
    );
    ok(
        &run_arks(&root, &["checkout", "other"]),
        "checkout a free branch",
    );
    assert_eq!(head_ref(&root), "refs/heads/other");
}

#[test]
fn branch_delete_refuses_a_branch_another_worktree_holds() {
    let (_dir, root, wt) = repo_with_linked_worktree();
    let needle = "cannot delete branch 'feature' used by worktree at";

    refused(
        &run_arks(&root, &["branch", "-D", "feature"]),
        1,
        needle,
        "branch -D",
    );
    refused(
        &run_arks(&root, &["branch", "-d", "feature"]),
        1,
        needle,
        "branch -d",
    );
    assert_eq!(
        head_ref(&wt),
        "refs/heads/feature",
        "the linked worktree keeps its branch"
    );
    ok(
        &run_arks(&wt, &["rev-parse", "--verify", "refs/heads/feature"]),
        "feature still exists",
    );

    ok(
        &run_arks(&root, &["branch", "-d", "other"]),
        "delete a free branch",
    );
}

#[test]
fn ignore_other_worktrees_takes_the_branch_anyway() {
    let (_dir, root, _wt) = repo_with_linked_worktree();
    for args in [
        &["checkout", "--ignore-other-worktrees", "feature"][..],
        &["switch", "--ignore-other-worktrees", "feature"],
        &["checkout", "--ignore-other-worktrees", "-B", "feature"],
        &["switch", "--ignore-other-worktrees", "-C", "feature"],
    ] {
        ok(&run_arks(&root, args), &args.join(" "));
        assert_eq!(head_ref(&root), "refs/heads/feature", "{args:?}");
        ok(&run_arks(&root, &["checkout", "main"]), "back to main");
    }
}

#[test]
fn a_worktree_without_a_commit_does_not_stop_a_checkout() {
    let (_dir, root, wt) = repo_with_linked_worktree();
    ok(&run_arks(&wt, &["switch", "--orphan", "empty"]), "orphan");
    // `feature` is free again, and `other` was free all along.
    for command in ["checkout", "switch"] {
        for branch in ["feature", "other"] {
            ok(&run_arks(&root, &[command, branch]), command);
            assert_eq!(head_ref(&root), format!("refs/heads/{branch}"));
        }
    }
    ok(&run_arks(&root, &["branch", "-d", "feature"]), "branch -d");
}

#[test]
fn a_worktree_without_a_commit_does_not_hide_the_others() {
    let (dir, root, _wt) = repo_with_linked_worktree();
    ok(
        &run_arks(&root, &["worktree", "add", "-b", "spare", "../empty"]),
        "worktree add",
    );
    let empty = dir.path().join("empty");
    ok(&run_arks(&empty, &["switch", "--orphan", "none"]), "orphan");
    for command in ["checkout", "switch"] {
        refused(
            &run_arks(&root, &[command, "feature"]),
            128,
            "'feature' is already used by worktree at",
            command,
        );
    }
}

#[test]
fn a_worktree_whose_directory_is_gone_keeps_its_branch_until_a_prune() {
    let (_dir, root, wt) = repo_with_linked_worktree();
    fs::remove_dir_all(&wt).unwrap();
    for command in ["checkout", "switch"] {
        refused(
            &run_arks(&root, &[command, "feature"]),
            128,
            "'feature' is already used by worktree at",
            command,
        );
    }
    ok(&run_arks(&root, &["worktree", "prune"]), "prune");
    ok(&run_arks(&root, &["switch", "feature"]), "switch");
}

#[test]
fn the_own_branch_is_not_refused_when_another_worktree_has_it_too() {
    let (_dir, root, _wt) = repo_with_linked_worktree();
    ok(
        &run_arks(&root, &["checkout", "--ignore-other-worktrees", "feature"]),
        "take the branch",
    );
    for args in [
        &["checkout", "feature"][..],
        &["switch", "feature"],
        &["checkout", "-B", "feature"],
        &["switch", "-C", "feature"],
    ] {
        ok(&run_arks(&root, args), &args.join(" "));
        assert_eq!(head_ref(&root), "refs/heads/feature", "{args:?}");
    }
}

#[test]
fn a_branch_being_rebased_or_bisected_elsewhere_is_held() {
    let (_dir, root, wt) = repo_with_linked_worktree();
    let held = |what: &str| {
        for command in ["checkout", "switch"] {
            refused(
                &run_arks(&root, &[command, "feature"]),
                128,
                "'feature' is already used by worktree at",
                what,
            );
        }
        refused(
            &run_arks(&root, &["branch", "-D", "feature"]),
            1,
            "cannot delete branch 'feature' used by worktree at",
            what,
        );
    };
    for (dir, text) in [(&root, "main\n"), (&wt, "feature\n")] {
        fs::write(dir.join("a"), text).unwrap();
        ok(&run_arks(dir, &["commit", "-am", text.trim()]), "commit");
    }
    assert!(!run_arks(&wt, &["rebase", "main"]).status.success());
    assert!(
        !run_arks(&wt, &["symbolic-ref", "-q", "HEAD"])
            .status
            .success()
    );
    held("rebase");
    ok(&run_arks(&wt, &["rebase", "--abort"]), "rebase --abort");
    assert_eq!(head_ref(&wt), "refs/heads/feature");

    for i in 0..4 {
        fs::write(wt.join("a"), format!("{i}\n")).unwrap();
        ok(&run_arks(&wt, &["commit", "-am", "step"]), "commit");
    }
    ok(
        &run_arks(&wt, &["bisect", "start", "HEAD", "HEAD~4"]),
        "bisect start",
    );
    assert!(
        !run_arks(&wt, &["symbolic-ref", "-q", "HEAD"])
            .status
            .success()
    );
    held("bisect");
    ok(&run_arks(&wt, &["bisect", "reset"]), "bisect reset");
    ok(&run_arks(&wt, &["checkout", "other"]), "leave the branch");
    ok(&run_arks(&root, &["checkout", "feature"]), "free again");
}

#[test]
fn the_primary_checkout_with_a_separate_git_dir_holds_its_branch() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    let store = dir.path().join("store");
    ok(
        &run_arks(
            dir.path(),
            &[
                "init",
                "-b",
                "main",
                "--separate-git-dir",
                store.to_str().unwrap(),
                "r",
            ],
        ),
        "init",
    );
    fs::write(root.join("a"), "1\n").unwrap();
    ok(&run_arks(&root, &["add", "a"]), "add");
    ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    ok(
        &run_arks(&root, &["worktree", "add", "-b", "feature", "../wt"]),
        "worktree add",
    );
    let wt = dir.path().join("wt");
    for command in ["checkout", "switch"] {
        refused(
            &run_arks(&wt, &[command, "main"]),
            128,
            "'main' is already used by worktree at",
            command,
        );
    }
}

/// `-f`, `-M` and `-C` onto a branch that a worktree has checked out (#1456). git refuses
/// these since a version after 2.34.1, so what is expected here is fixed.
#[test]
fn a_branch_that_a_worktree_holds_is_not_replaced() {
    let (_dir, root, wt) = repo_with_linked_worktree();
    fs::write(root.join("a"), "2\n").unwrap();
    ok(&run_arks(&root, &["commit", "-am", "second"]), "commit");
    let tips = || {
        ok(
            &run_arks(
                &root,
                &["for-each-ref", "--format=%(refname) %(objectname)"],
            ),
            "for-each-ref",
        )
    };
    let before = tips();
    for (at, held, args) in [
        (&root, "feature", &["branch", "-f", "feature", "main"][..]),
        (&root, "feature", &["branch", "-M", "other", "feature"]),
        (&root, "feature", &["branch", "-M", "feature"]),
        (&root, "feature", &["branch", "-C", "other", "feature"]),
        (&root, "main", &["branch", "-f", "main", "other"]),
        (&wt, "main", &["branch", "-f", "main", "other"]),
        (&wt, "main", &["branch", "-M", "other", "main"]),
        (&wt, "main", &["branch", "-M", "main"]),
        (&wt, "main", &["branch", "-C", "other", "main"]),
    ] {
        let why = format!("cannot force update the branch '{held}' used by worktree at");
        refused(&run_arks(at, args), 128, &why, &format!("{args:?}"));
        assert_eq!(tips(), before, "{args:?}");
    }
    assert_eq!(head_ref(&wt), "refs/heads/feature");
    assert_eq!(head_ref(&root), "refs/heads/main");

    // A branch that no worktree holds is replaced as before.
    ok(&run_arks(&root, &["branch", "-f", "other", "main"]), "-f");
    assert_ne!(tips(), before);
    ok(&run_arks(&root, &["branch", "-C", "main", "other"]), "-C");
    ok(&run_arks(&wt, &["branch", "-M", "other", "last"]), "-M");
    assert!(tips().contains("refs/heads/last ") && !tips().contains("refs/heads/other "));
}

#[test]
fn a_branch_that_is_rebased_or_bisected_is_not_replaced_renamed_or_deleted() {
    let (_dir, root, wt) = repo_with_linked_worktree();
    let commit = |dir: &Path, text: &str| {
        fs::write(dir.join("a"), format!("{text}\n")).unwrap();
        ok(&run_arks(dir, &["commit", "-am", text]), "commit");
    };
    commit(&root, "main");
    for text in ["one", "two", "three", "four"] {
        commit(&wt, text);
    }
    let tips = || ok(&run_arks(&root, &["branch", "-v"]), "branch -v").replace(['*', '+'], " ");
    let refused_everywhere = |what: &str| {
        let before = tips();
        let used = "cannot force update the branch 'feature' used by worktree at";
        let doing = format!("branch refs/heads/feature is being {what} at");
        let delete = "cannot delete branch 'feature' used by worktree at";
        for (args, code, why) in [
            (&["branch", "-f", "feature", "main"][..], 128, used),
            (&["branch", "-M", "other", "feature"], 128, used),
            (&["branch", "-C", "other", "feature"], 128, used),
            (&["branch", "-M", "feature", "other"], 128, &doing),
            (&["branch", "-m", "feature", "new"], 128, &doing),
            (&["branch", "-D", "feature"], 1, delete),
        ] {
            for dir in [&wt, &root] {
                refused(&run_arks(dir, args), code, why, &format!("{what} {args:?}"));
                assert_eq!(tips(), before, "{what} {args:?}");
            }
        }
    };
    assert!(!run_arks(&wt, &["rebase", "main"]).status.success());
    refused_everywhere("rebased");
    ok(&run_arks(&wt, &["rebase", "--abort"]), "rebase --abort");
    ok(
        &run_arks(&wt, &["bisect", "start", "HEAD", "HEAD~4"]),
        "bisect start",
    );
    refused_everywhere("bisected");
    ok(&run_arks(&wt, &["bisect", "reset"]), "bisect reset");
    ok(&run_arks(&wt, &["branch", "-m", "feature", "new"]), "-m");
    assert_eq!(head_ref(&wt), "refs/heads/new");
}

#[test]
fn the_branch_of_a_bare_repository_can_be_replaced_and_deleted() {
    let (dir, root, _wt) = repo_with_linked_worktree();
    fs::write(root.join("a"), "2\n").unwrap();
    ok(&run_arks(&root, &["commit", "-am", "second"]), "commit");
    ok(
        &run_arks(dir.path(), &["clone", "--bare", "r", "b.git"]),
        "clone",
    );
    let bare = dir.path().join("b.git");
    for args in [
        &["branch", "-f", "main", "other"][..],
        &["branch", "-C", "other", "main"],
        &["branch", "-D", "main"],
    ] {
        ok(&run_arks(&bare, args), &format!("{args:?}"));
    }
}
