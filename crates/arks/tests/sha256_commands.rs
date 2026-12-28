//! Commands that read trees or patches in a repository with
//! `extensions.objectFormat = sha256` end in the state stock git leaves.

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn run(program: &str, cwd: &Path, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// `main` and `side` each have a commit of their own on top of a common one.
fn repo(root: &Path) -> PathBuf {
    let dir = root.join("repo");
    std::fs::create_dir_all(dir.join("d")).unwrap();
    let git = |args: &[&str]| run("git", &dir, args);
    git(&["init", "-q", "-b", "main", "--object-format=sha256"]);
    let commit = |file: &str| {
        std::fs::write(dir.join(file), format!("{file}\n")).unwrap();
        git(&["add", file]);
        git(&["commit", "-qm", file]);
    };
    commit("keep");
    commit("d/nested");
    git(&["branch", "side"]);
    commit("main-file");
    git(&["switch", "-q", "side"]);
    commit("d/side-file");
    git(&["switch", "-q", "main"]);
    dir
}

/// The tree of `HEAD`, the index and the work tree after `program args`.
fn state(program: &str, args: &[&str]) -> [String; 3] {
    let tmp = TempDir::new().unwrap();
    let dir = repo(tmp.path());
    run(program, &dir, args);
    run("git", &dir, &["fsck", "--full", "--strict"]);
    [
        run("git", &dir, &["rev-parse", "HEAD^{tree}"]),
        run("git", &dir, &["ls-files", "-s"]),
        run("git", &dir, &["status", "--porcelain"]),
    ]
}

#[test]
fn commands_that_read_trees_end_like_git() {
    for args in [
        &["merge", "-m", "merged", "side"][..],
        &["cherry-pick", "side"],
        &["revert", "--no-edit", "HEAD"],
        &["rm", "d/nested"],
        &["rm", "-r", "d"],
        &["reset", "--hard"],
        &["reset", "--hard", "side"],
        &["checkout", "-f", "side"],
        &["switch", "-f", "side"],
    ] {
        assert_eq!(
            state(env!("CARGO_BIN_EXE_arks"), args),
            state("git", args),
            "{args:?}"
        );
    }
}

#[test]
fn a_patch_made_in_the_repository_is_applied() {
    let arks = env!("CARGO_BIN_EXE_arks");
    for writer in ["git", arks] {
        let tmp = TempDir::new().unwrap();
        let dir = repo(tmp.path());
        let want = run("git", &dir, &["rev-parse", "HEAD^{tree}"]);
        let patch = run(writer, &dir, &["format-patch", "--stdout", "HEAD~1"]);
        let mail = tmp.path().join("mail");
        std::fs::write(&mail, patch).unwrap();
        run("git", &dir, &["reset", "-q", "--hard", "HEAD~1"]);
        run(arks, &dir, &["am", mail.to_str().unwrap()]);
        assert_eq!(
            run("git", &dir, &["rev-parse", "HEAD^{tree}"]),
            want,
            "{writer}"
        );
    }
}
