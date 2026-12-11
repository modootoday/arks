//! A workspace spawned from a sparse checkout follows its sparse patterns, as
//! `git worktree add` does (#981).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Sparse Tester")
        .env("GIT_AUTHOR_EMAIL", "sparse@example.com")
        .env("GIT_COMMITTER_NAME", "Sparse Tester")
        .env("GIT_COMMITTER_EMAIL", "sparse@example.com")
        .env("ARKS_PERSONALITY", personality)
        .env_remove("GIT_INDEX_FILE")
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
    String::from_utf8_lossy(&out.stdout).replace('\r', "")
}

fn git(root: &Path, args: &[&str]) -> String {
    ok(&run(root, args, "git"), &args.join(" "))
}

fn arks(root: &Path, args: &[&str]) -> String {
    ok(&run(root, args, "arks"), &args.join(" "))
}

fn skip_worktree_count(root: &Path) -> usize {
    git(root, &["ls-files", "-t"])
        .lines()
        .filter(|l| l.starts_with("S "))
        .count()
}

fn repo(root: &Path, sparse: bool) {
    fs::create_dir_all(root).unwrap();
    for i in 1..=4 {
        fs::create_dir_all(root.join(format!("d{i}"))).unwrap();
        fs::write(root.join(format!("d{i}/f.txt")), format!("{i}\n")).unwrap();
    }
    fs::write(root.join("root.txt"), "r\n").unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["add", "d1", "d2", "d3", "d4", "root.txt"]);
    git(root, &["commit", "-q", "-m", "init"]);
    if sparse {
        git(root, &["sparse-checkout", "set", "--cone", "d1", "d2"]);
    }
}

#[test]
fn spawned_workspace_keeps_the_sparse_cone() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("sp");
    repo(&root, true);
    assert_eq!(skip_worktree_count(&root), 2);

    for tier in ["--cow", "--physical"] {
        let ws = dir.path().join(format!("ws{tier}"));
        arks(
            &root,
            &[
                "ws",
                "spawn",
                &format!("w{}", &tier[2..]),
                tier,
                "--dir",
                ws.to_str().unwrap(),
            ],
        );
        assert!(ws.join("d1/f.txt").is_file(), "{tier}");
        assert!(ws.join("d2/f.txt").is_file(), "{tier}");
        assert!(ws.join("root.txt").is_file(), "{tier}");
        assert!(!ws.join("d3").exists(), "{tier}: d3 written");
        assert!(!ws.join("d4").exists(), "{tier}: d4 written");
        assert_eq!(skip_worktree_count(&ws), 2, "{tier}");
        assert_eq!(git(&ws, &["config", "core.sparseCheckout"]).trim(), "true");
        assert_eq!(git(&ws, &["sparse-checkout", "list"]), "d1\nd2\n");
        assert_eq!(git(&ws, &["status", "--porcelain"]), "", "{tier}");
    }
    // The checkout it was spawned from is unchanged.
    assert_eq!(skip_worktree_count(&root), 2);
    assert_eq!(git(&root, &["status", "--porcelain"]), "");
}

#[test]
fn workspace_of_a_full_checkout_stays_full() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("full");
    repo(&root, false);
    let ws = dir.path().join("wsfull");
    arks(
        &root,
        &[
            "ws",
            "spawn",
            "wfull",
            "--cow",
            "--dir",
            ws.to_str().unwrap(),
        ],
    );
    for i in 1..=4 {
        assert!(ws.join(format!("d{i}/f.txt")).is_file());
    }
    assert_eq!(skip_worktree_count(&ws), 0);
    assert!(
        !run(&ws, &["config", "core.sparseCheckout"], "git")
            .status
            .success()
    );
}
