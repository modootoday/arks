//! End-to-end CLI tests for applying a stash onto a file that changed since
//! the stash was made (#1001): `stash pop` merges three-way, `--autostash`
//! restores the local edit, and `pull --rebase --autostash` honours the flag.
//!
//! Git behaviour: git-stash(1) <https://git-scm.com/docs/git-stash> ("pop":
//! applying can fail with conflicts, the entry is then kept), git-rebase(1)
//! and git-merge(1) `--autostash`, git-pull(1) `--autostash`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Stash Tester")
        .env("GIT_AUTHOR_EMAIL", "stash@example.com")
        .env("GIT_COMMITTER_NAME", "Stash Tester")
        .env("GIT_COMMITTER_EMAIL", "stash@example.com")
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

fn numbered(edit: Option<(usize, &str)>) -> String {
    (1..=20)
        .map(|n| match edit {
            Some((line, text)) if line == n => format!("{text}\n"),
            _ => format!("{n}\n"),
        })
        .collect()
}

/// Lines of `a` in the work tree, without the host's line-ending style.
fn lines(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("a"))
        .unwrap()
        .lines()
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect()
}

/// `main` adds `m`, `side` changes line 3 of `a`; the work tree on `main`
/// carries an uncommitted edit of `wip_line`.
fn repo(wip_line: usize) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), numbered(None)).unwrap();
    out(&root, &["add", "a"]);
    out(&root, &["commit", "-qm", "init"]);
    out(&root, &["switch", "-q", "-c", "side"]);
    fs::write(root.join("a"), numbered(Some((3, "side-3")))).unwrap();
    out(&root, &["commit", "-qam", "side"]);
    out(&root, &["switch", "-q", "main"]);
    fs::write(root.join("m"), "m\n").unwrap();
    out(&root, &["add", "m"]);
    out(&root, &["commit", "-qm", "main"]);
    let text = format!("wip-{wip_line}");
    fs::write(root.join("a"), numbered(Some((wip_line, text.as_str())))).unwrap();
    (dir, root)
}

fn stash_count(root: &Path) -> usize {
    out(root, &["stash", "list"]).lines().count()
}

#[test]
fn stash_pop_merges_an_edit_on_other_lines() {
    let (_dir, root) = repo(10);
    out(&root, &["stash"]);
    out(&root, &["merge", "-q", "side", "-m", "m"]);

    let pop = arks(&root, &["stash", "pop"]);
    assert!(
        pop.status.success(),
        "{}",
        String::from_utf8_lossy(&pop.stderr)
    );
    assert!(String::from_utf8_lossy(&pop.stdout).starts_with("Auto-merging a"));
    let a = lines(&root);
    assert_eq!((a[2].as_str(), a[9].as_str()), ("side-3", "wip-10"));
    assert_eq!(out(&root, &["status", "--porcelain"]), " M a\n");
    assert_eq!(stash_count(&root), 0);
}

#[test]
fn stash_pop_conflict_keeps_the_entry_and_records_stages() {
    let (_dir, root) = repo(3);
    out(&root, &["stash"]);
    out(&root, &["merge", "-q", "side", "-m", "m"]);

    let pop = arks(&root, &["stash", "pop"]);
    assert_eq!(pop.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&pop.stdout);
    assert!(
        stdout.contains("CONFLICT (content): Merge conflict in a"),
        "{stdout}"
    );
    assert!(
        String::from_utf8_lossy(&pop.stdout)
            .contains("The stash entry is kept in case you need it again.")
    );
    assert_eq!(
        lines(&root)[2..7],
        [
            "<<<<<<< Updated upstream",
            "side-3",
            "=======",
            "wip-3",
            ">>>>>>> Stashed changes"
        ]
    );
    assert_eq!(out(&root, &["status", "--porcelain"]), "UU a\n");
    let stages: Vec<String> = out(&root, &["ls-files", "-s", "a"])
        .lines()
        .map(|l| l.split_whitespace().nth(2).unwrap_or("").to_string())
        .collect();
    assert_eq!(stages, ["1", "2", "3"]);
    assert_eq!(stash_count(&root), 1);
}

#[test]
fn stash_pop_still_refuses_when_the_path_has_local_changes() {
    let (_dir, root) = repo(10);
    out(&root, &["stash"]);
    out(&root, &["merge", "-q", "side", "-m", "m"]);
    fs::write(root.join("a"), numbered(Some((15, "local-15")))).unwrap();

    let pop = arks(&root, &["stash", "pop"]);
    assert_eq!(pop.status.code(), Some(128));
    assert!(
        String::from_utf8_lossy(&pop.stderr).contains("would be overwritten by merge"),
        "{}",
        String::from_utf8_lossy(&pop.stderr)
    );
    assert_eq!(lines(&root)[14], "local-15");
    assert_eq!(stash_count(&root), 1);
}

#[test]
fn rebase_and_merge_autostash_restore_the_edit() {
    for args in [
        &["rebase", "--autostash", "side"][..],
        &["merge", "--autostash", "side", "-m", "m"][..],
        &["-c", "rebase.autoStash=true", "rebase", "side"][..],
    ] {
        let (_dir, root) = repo(10);
        let run = arks(&root, args);
        assert!(
            run.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            String::from_utf8_lossy(&run.stderr).contains("Applied autostash."),
            "{args:?}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        let a = lines(&root);
        assert_eq!(
            (a[2].as_str(), a[9].as_str()),
            ("side-3", "wip-10"),
            "{args:?}"
        );
        assert_eq!(out(&root, &["status", "--porcelain"]), " M a\n", "{args:?}");
        assert_eq!(stash_count(&root), 0, "{args:?}");
    }
}

#[test]
fn pull_rebase_autostash_honours_the_flag_and_the_config() {
    for args in [
        &["pull", "--rebase", "--autostash", ".", "side"][..],
        &[
            "-c",
            "rebase.autoStash=true",
            "pull",
            "--rebase",
            ".",
            "side",
        ][..],
    ] {
        let (_dir, root) = repo(10);
        let run = arks(&root, args);
        assert!(
            run.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        let a = lines(&root);
        assert_eq!(
            (a[2].as_str(), a[9].as_str()),
            ("side-3", "wip-10"),
            "{args:?}"
        );
        assert_eq!(out(&root, &["status", "--porcelain"]), " M a\n", "{args:?}");
        assert_eq!(
            out(&root, &["log", "--format=%s"]),
            "main\nside\ninit\n",
            "{args:?}"
        );
        assert_eq!(stash_count(&root), 0, "{args:?}");
    }

    // Without the flag a dirty tree is still refused before anything moves.
    let (_dir, root) = repo(10);
    let run = arks(&root, &["pull", "--rebase", ".", "side"]);
    assert!(!run.status.success());
    assert_eq!(lines(&root)[9], "wip-10");
    assert_eq!(out(&root, &["log", "--format=%s"]), "main\ninit\n");
}
