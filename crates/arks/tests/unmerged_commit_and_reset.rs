//! End-to-end CLI tests around an unresolved merge (#1003): `commit` refuses
//! unmerged paths, `commit -a` / `add -u` resolve them, and a reset ends the
//! merge.
//!
//! Git behaviour: git-commit(1), git-add(1) `-u`, git-reset(1).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Merge Tester")
        .env("GIT_AUTHOR_EMAIL", "merge@example.com")
        .env("GIT_COMMITTER_NAME", "Merge Tester")
        .env("GIT_COMMITTER_EMAIL", "merge@example.com")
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

fn out(root: &Path, args: &[&str]) -> String {
    ok(&run_arks(root, args), &args.join(" "))
}

fn parents(root: &Path) -> usize {
    out(root, &["log", "-1", "--format=%P"])
        .split_whitespace()
        .count()
}

fn merge_head(root: &Path) -> bool {
    root.join(".git/MERGE_HEAD").exists()
}

/// A stopped merge of `side` into `main` with a conflict in `a`; `keep` holds
/// an unrelated uncommitted edit and `extra` is untracked.
fn stopped_merge() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), "a1\na2\na3\n").unwrap();
    fs::write(root.join("keep"), "k1\nk2\nk3\n").unwrap();
    out(&root, &["add", "a", "keep"]);
    out(&root, &["commit", "-m", "init"]);
    out(&root, &["switch", "-c", "side"]);
    fs::write(root.join("a"), "a1\nside\na3\n").unwrap();
    out(&root, &["commit", "-am", "side"]);
    out(&root, &["switch", "main"]);
    fs::write(root.join("a"), "a1\nmain\na3\n").unwrap();
    out(&root, &["commit", "-am", "main"]);
    fs::write(root.join("keep"), "k1\nwip\nk3\n").unwrap();
    fs::write(root.join("extra"), "untracked\n").unwrap();
    let merge = run_arks(&root, &["merge", "side", "-m", "m"]);
    assert!(
        !merge.status.success(),
        "the merge must stop on the conflict"
    );
    assert!(merge_head(&root));
    (dir, root)
}

#[test]
fn commit_refuses_unmerged_paths() {
    let (_dir, root) = stopped_merge();
    let head = out(&root, &["rev-parse", "HEAD"]);

    let commit = run_arks(&root, &["commit", "-m", "bad"]);
    assert_eq!(commit.status.code(), Some(128));
    let stderr = String::from_utf8_lossy(&commit.stderr);
    assert!(
        stderr.contains("Committing is not possible because you have unmerged files"),
        "{stderr}"
    );
    assert_eq!(
        out(&root, &["rev-parse", "HEAD"]),
        head,
        "no commit was made"
    );
    assert!(merge_head(&root), "the merge is still in progress");
    assert!(out(&root, &["status", "--porcelain"]).contains("UU a"));
}

#[test]
fn commit_all_and_add_update_resolve_unmerged_paths() {
    // `commit -a` concludes the merge with the working-tree content.
    let (_dir, root) = stopped_merge();
    out(&root, &["commit", "-am", "with markers"]);
    assert_eq!(parents(&root), 2, "a merge commit");
    assert!(!merge_head(&root));
    assert_eq!(
        out(&root, &["status", "--porcelain"]).trim_end(),
        "?? extra",
        "the index is clean and the untracked file was not added"
    );
    assert_eq!(
        out(&root, &["ls-tree", "--name-only", "HEAD", "a"]).trim(),
        "a"
    );

    // `add -u` stages the unmerged path at stage 0; a plain commit follows.
    let (_dir, root) = stopped_merge();
    out(&root, &["add", "-u"]);
    let status = out(&root, &["status", "--porcelain"]);
    assert!(
        status.contains("M  a") && !status.contains("UU"),
        "{status}"
    );
    out(&root, &["commit", "-m", "resolved"]);
    assert_eq!(parents(&root), 2);
}

#[test]
fn reset_ends_the_merge() {
    for mode in ["--hard", "--merge", "--mixed"] {
        let (_dir, root) = stopped_merge();
        out(&root, &["reset", mode]);
        assert!(!merge_head(&root), "reset {mode} removes MERGE_HEAD");
        if mode == "--merge" {
            assert_eq!(
                fs::read_to_string(root.join("keep"))
                    .unwrap()
                    .replace("\r\n", "\n"),
                "k1\nwip\nk3\n",
                "reset --merge keeps the unrelated edit"
            );
        }
        fs::write(root.join("keep"), "k1\nnext\nk3\n").unwrap();
        out(&root, &["add", "keep"]);
        out(&root, &["commit", "-m", "plain"]);
        assert_eq!(
            parents(&root),
            1,
            "after reset {mode} the next commit is ordinary"
        );
    }
}

/// The dry run shows the unmerged path. It leaves with 1 when no other path
/// can be committed, and with 0 when one can.
#[test]
fn commit_dry_run_and_short_show_unmerged_paths() {
    let (_dir, root) = stopped_merge();
    for staged in [false, true] {
        if staged {
            out(&root, &["add", "extra"]);
        }
        let index = fs::read(root.join(".git/index")).unwrap();
        for (arg, want) in [("--dry-run", "both modified:"), ("--short", "UU a")] {
            let run = run_arks(&root, &["commit", arg]);
            assert_eq!(run.status.code(), Some(i32::from(!staged)), "{arg}");
            let text = String::from_utf8_lossy(&run.stdout);
            assert!(text.contains(want), "{arg}: {text}");
        }
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    }
}

/// Outside a merge a named path is committed while another stays unmerged.
#[test]
fn a_named_path_is_committed_beside_an_unmerged_one() {
    let (_dir, root) = stopped_merge();
    fs::remove_file(root.join(".git/MERGE_HEAD")).unwrap();
    let run = run_arks(&root, &["commit", "-m", "keep", "keep"]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stdout).starts_with("a: needs merge\n"));
    assert_eq!(out(&root, &["show", "HEAD:keep"]), "k1\nwip\nk3\n");
    assert_eq!(out(&root, &["show", "HEAD:a"]), "a1\nmain\na3\n");
    assert!(out(&root, &["status", "--porcelain"]).contains("UU a\n"));

    // `--include` takes the whole index, so it refuses.
    fs::write(root.join("keep"), "again\n").unwrap();
    let run = run_arks(&root, &["commit", "-m", "x", "-i", "keep"]);
    assert_eq!(run.status.code(), Some(128));
}

/// Resolved by removing the file.
#[test]
fn commit_all_records_a_removed_conflicted_file_as_deleted() {
    let (_dir, root) = stopped_merge();
    fs::remove_file(root.join("a")).unwrap();
    out(&root, &["commit", "-am", "merge"]);
    assert_eq!(out(&root, &["ls-tree", "--name-only", "HEAD"]), "keep\n");
    assert_eq!(out(&root, &["status", "--porcelain"]), "?? extra\n");
}
