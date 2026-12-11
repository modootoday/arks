//! End-to-end CLI tests: `swarm integrate` refuses to move a branch that another
//! worktree has checked out (#979).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.5 item 6.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Worktree Tester")
        .env("GIT_AUTHOR_EMAIL", "worktree@example.com")
        .env("GIT_COMMITTER_NAME", "Worktree Tester")
        .env("GIT_COMMITTER_EMAIL", "worktree@example.com")
        .env("ARKS_ACTOR", "worktree-tester")
        .env("ARKS_PERSONALITY", personality)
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

fn rev(root: &Path, name: &str) -> String {
    ok(&run_arks(root, &["rev-parse", name], "git"), "rev-parse")
        .trim()
        .to_string()
}

/// Primary checkout `ws` on `main`, linked worktree `desk` on branch `desk`
/// with a committed lane `ld`. Returns `(tempdir, ws, desk, lane head)`.
fn two_worktrees_with_a_lane() -> (TempDir, PathBuf, PathBuf, String) {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().join("ws");
    let desk = dir.path().join("desk");
    fs::create_dir_all(ws.join("pkg-c")).unwrap();
    ok(&run_arks(&ws, &["init", "-b", "main"], "git"), "init");
    fs::write(ws.join("pkg-c/z"), "c\n").unwrap();
    ok(&run_arks(&ws, &["add", "pkg-c/z"], "git"), "add");
    ok(&run_arks(&ws, &["commit", "-m", "init"], "git"), "commit");
    ok(&run_arks(&ws, &["kinetic", "enable"], "arks"), "enable");
    ok(
        &run_arks(
            &ws,
            &["worktree", "add", "../desk", "-b", "desk", "main"],
            "git",
        ),
        "worktree add",
    );
    ok(
        &run_arks(&desk, &["lane", "create", "ld"], "arks"),
        "lane create",
    );
    ok(
        &run_arks(
            &desk,
            &[
                "lease", "acquire", "--path", "pkg-c", "--lane", "ld", "--holder", "d", "--ttl",
                "600",
            ],
            "arks",
        ),
        "lease",
    );
    fs::write(desk.join("pkg-c/z"), "c\nd1\n").unwrap();
    ok(
        &run_arks(&desk, &["lane", "commit", "ld", "-m", "ld one"], "arks"),
        "lane commit",
    );
    let lane_head = rev(&desk, "refs/arks/lanes/ld");
    (dir, ws, desk, lane_head)
}

#[test]
fn integrate_refuses_a_branch_checked_out_in_another_worktree() {
    let (_dir, ws, desk, lane_head) = two_worktrees_with_a_lane();
    let main_before = rev(&ws, "refs/heads/main");

    let out = run_arks(
        &desk,
        &[
            "swarm",
            "integrate",
            &lane_head,
            "--onto",
            "main",
            "--linear",
        ],
        "arks",
    );
    assert!(!out.status.success(), "integrate must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("refusing to integrate onto `main`") && stderr.contains("checked out at"),
        "{stderr}"
    );
    assert_eq!(
        rev(&ws, "refs/heads/main"),
        main_before,
        "main did not move"
    );
    assert_eq!(
        ok(&run_arks(&ws, &["status", "--porcelain"], "git"), "status").trim(),
        "",
        "the primary checkout stays clean"
    );
}

#[test]
fn integrate_from_the_worktree_that_holds_the_branch_still_works() {
    let (_dir, ws, _desk, lane_head) = two_worktrees_with_a_lane();

    ok(
        &run_arks(
            &ws,
            &[
                "swarm",
                "integrate",
                &lane_head,
                "--onto",
                "main",
                "--linear",
            ],
            "arks",
        ),
        "integrate from the primary checkout",
    );
    // The replayed commit may get a new id (committer time); compare the tree.
    assert_eq!(
        rev(&ws, "refs/heads/main^{tree}"),
        rev(&ws, &format!("{lane_head}^{{tree}}"))
    );
    assert_eq!(
        fs::read_to_string(ws.join("pkg-c/z"))
            .unwrap()
            .replace("\r\n", "\n"),
        "c\nd1\n",
        "the checkout follows its branch"
    );
    assert_eq!(
        ok(&run_arks(&ws, &["status", "--porcelain"], "git"), "status").trim(),
        ""
    );
}

#[test]
fn integrate_onto_the_current_worktrees_own_branch_still_works() {
    let (_dir, _ws, desk, lane_head) = two_worktrees_with_a_lane();

    ok(
        &run_arks(
            &desk,
            &[
                "swarm",
                "integrate",
                &lane_head,
                "--onto",
                "desk",
                "--linear",
            ],
            "arks",
        ),
        "integrate onto the linked worktree's own branch",
    );
    assert_eq!(
        rev(&desk, "refs/heads/desk^{tree}"),
        rev(&desk, &format!("{lane_head}^{{tree}}"))
    );
}
