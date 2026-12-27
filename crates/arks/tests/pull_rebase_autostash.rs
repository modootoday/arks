//! `pull --rebase` with uncommitted edits: `--autostash` and
//! `rebase.autoStash` stash them around the rebase and restore them.
//!
//! Git behaviour: git-pull(1) `--autostash`, git-config(1) `rebase.autoStash`.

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

/// `main` adds `m`, `side` adds `n`, `edits-a` changes line 3 of `a`; the work
/// tree on `main` carries an uncommitted edit of line 10 of `a`.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), numbered(None)).unwrap();
    out(&root, &["add", "a"]);
    out(&root, &["commit", "-qm", "init"]);
    out(&root, &["switch", "-q", "-c", "side"]);
    fs::write(root.join("n"), "n\n").unwrap();
    out(&root, &["add", "n"]);
    out(&root, &["commit", "-qm", "side"]);
    out(&root, &["switch", "-q", "-c", "edits-a", "main"]);
    fs::write(root.join("a"), numbered(Some((3, "side-3")))).unwrap();
    out(&root, &["commit", "-qam", "edits-a"]);
    out(&root, &["switch", "-q", "main"]);
    fs::write(root.join("m"), "m\n").unwrap();
    out(&root, &["add", "m"]);
    out(&root, &["commit", "-qm", "main"]);
    fs::write(root.join("a"), numbered(Some((10, "wip-10")))).unwrap();
    (dir, root)
}

fn stash_count(root: &Path) -> usize {
    out(root, &["stash", "list"]).lines().count()
}

fn assert_edit_restored(root: &Path, log: &str, ctx: &str) {
    assert_eq!(lines(root)[9], "wip-10", "{ctx}");
    assert_eq!(out(root, &["status", "--porcelain"]), " M a\n", "{ctx}");
    assert_eq!(out(root, &["log", "--format=%s"]), log, "{ctx}");
    assert_eq!(stash_count(root), 0, "{ctx}");
}

const FLAG: &[&str] = &["pull", "--rebase", "--autostash", "."];
const CONFIG: &[&str] = &["-c", "rebase.autoStash=true", "pull", "--rebase", "."];

/// No local commit, upstream adds another file, one tracked file is edited.
#[test]
fn a_fast_forward_keeps_an_edit_in_another_file() {
    for args in [FLAG, CONFIG] {
        let (_dir, root) = repo();
        out(&root, &["switch", "-q", "-c", "behind", "HEAD~1"]);
        out(&root, &[args, &["main"]].concat());
        assert!(root.join("m").is_file());
        assert_edit_restored(&root, "main\ninit\n", &args.join(" "));
    }
}

#[test]
fn a_rebase_keeps_an_edit_in_another_file() {
    for args in [FLAG, CONFIG] {
        let (_dir, root) = repo();
        out(&root, &[args, &["side"]].concat());
        assert_edit_restored(&root, "main\nside\ninit\n", &args.join(" "));
    }
}

/// Upstream changed the edited file as well: the edit is never lost, it is in
/// the work tree or in the stash entry.
#[test]
fn an_edit_that_does_not_apply_again_stays_in_the_stash() {
    let (_dir, root) = repo();
    out(&root, &["switch", "-q", "-c", "behind", "HEAD~1"]);
    out(&root, &[FLAG, &["edits-a"]].concat());
    assert_eq!(lines(&root)[2], "side-3");
    if stash_count(&root) == 1 {
        assert!(out(&root, &["stash", "show", "-p"]).contains("+wip-10"));
    } else {
        assert_eq!(lines(&root)[9], "wip-10");
    }
}

#[test]
fn a_dirty_tree_is_refused_without_autostash() {
    let (_dir, root) = repo();
    for args in [
        &["pull", "--rebase", ".", "side"][..],
        &[
            "-c",
            "rebase.autoStash=true",
            "pull",
            "--rebase",
            "--no-autostash",
            ".",
            "side",
        ],
    ] {
        let run = arks(&root, args);
        assert_eq!(run.status.code(), Some(128), "{args:?}");
        assert_eq!(lines(&root)[9], "wip-10");
        assert_eq!(out(&root, &["log", "--format=%s"]), "main\ninit\n");
    }
}

/// An untracked file at a path that upstream adds is not written over, with
/// or without a local commit, and a refused rebase gives the edit back.
#[test]
fn an_untracked_file_in_the_way_is_refused_and_the_edit_restored() {
    for local_commit in [false, true] {
        let (_dir, root) = repo();
        if !local_commit {
            out(&root, &["switch", "-q", "-c", "behind", "HEAD~1"]);
        }
        let log = out(&root, &["log", "--format=%s"]);
        fs::write(root.join("n"), "mine\n").unwrap();

        let run = arks(&root, &[FLAG, &["side"]].concat());

        assert!(!run.status.success(), "local commit: {local_commit}");
        assert_eq!(fs::read_to_string(root.join("n")).unwrap(), "mine\n");
        assert_eq!(lines(&root)[9], "wip-10");
        assert_eq!(
            out(&root, &["status", "--porcelain"]),
            " M a\n?? n\n",
            "local commit: {local_commit}"
        );
        assert_eq!(out(&root, &["log", "--format=%s"]), log);
        assert_eq!(stash_count(&root), 0);

        // The same with a clean tree and without `--autostash`.
        out(&root, &["checkout", "-q", "--", "a"]);
        let run = arks(&root, &["pull", "--rebase", ".", "side"]);
        assert!(!run.status.success(), "local commit: {local_commit}");
        assert_eq!(fs::read_to_string(root.join("n")).unwrap(), "mine\n");
        assert_eq!(out(&root, &["log", "--format=%s"]), log);
    }
}

/// Files checked out with CRLF are not taken for changes.
#[test]
fn a_rebase_works_with_autocrlf() {
    let (_dir, root) = repo();
    out(&root, &["config", "core.autocrlf", "true"]);
    for f in ["a", "m"] {
        fs::remove_file(root.join(f)).unwrap();
        out(&root, &["checkout", "-q", "--", f]);
    }
    assert!(fs::read_to_string(root.join("a")).unwrap().contains("\r\n"));
    out(&root, &["pull", "--rebase", ".", "side"]);
    assert_eq!(out(&root, &["log", "--format=%s"]), "main\nside\ninit\n");
}

#[cfg(unix)]
#[test]
fn a_staged_mode_change_is_kept() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, root) = repo();
    out(&root, &["checkout", "-q", "--", "a"]);
    fs::set_permissions(root.join("m"), fs::Permissions::from_mode(0o755)).unwrap();
    out(&root, &["add", "m"]);

    let refused = arks(&root, &["pull", "--rebase", ".", "side"]);
    assert_eq!(refused.status.code(), Some(128));

    out(&root, &[FLAG, &["side"]].concat());
    let mode = fs::metadata(root.join("m")).unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0o111);
    assert_eq!(stash_count(&root), 0);
}

/// Upstream adds `n/x` while `n` is an untracked file.
#[test]
fn an_untracked_file_where_upstream_adds_a_directory_is_refused() {
    for behind in ["HEAD~1", "main"] {
        let (_dir, root) = repo();
        out(&root, &["checkout", "-q", "--", "a"]);
        out(&root, &["switch", "-q", "-c", "nested", "HEAD~1"]);
        fs::create_dir(root.join("n")).unwrap();
        fs::write(root.join("n/x"), "x\n").unwrap();
        out(&root, &["add", "n/x"]);
        out(&root, &["commit", "-qm", "nested"]);
        out(&root, &["switch", "-q", "main"]);
        out(&root, &["switch", "-q", "-c", "here", behind]);
        let log = out(&root, &["log", "--format=%s"]);
        fs::write(root.join("n"), "mine\n").unwrap();

        let run = arks(&root, &["pull", "--rebase", ".", "nested"]);

        assert!(!run.status.success(), "{behind}");
        assert!(
            String::from_utf8_lossy(&run.stderr).contains("'n'"),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(fs::read_to_string(root.join("n")).unwrap(), "mine\n");
        assert_eq!(out(&root, &["log", "--format=%s"]), log, "{behind}");
        assert_eq!(out(&root, &["status", "--porcelain"]), "?? n\n");
    }
}

/// Upstream replaces a tracked link by a directory with the same file names.
#[cfg(unix)]
#[test]
fn a_tracked_link_in_the_way_is_replaced() {
    let (_dir, root) = repo();
    out(&root, &["checkout", "-q", "--", "a"]);
    fs::create_dir(root.join("real")).unwrap();
    fs::write(root.join("real/x"), "real\n").unwrap();
    std::os::unix::fs::symlink("real", root.join("link")).unwrap();
    out(&root, &["add", "real/x", "link"]);
    out(&root, &["commit", "-qm", "link"]);
    out(&root, &["branch", "behind"]);
    fs::remove_file(root.join("link")).unwrap();
    out(&root, &["rm", "-q", "--cached", "link"]);
    fs::create_dir(root.join("link")).unwrap();
    fs::write(root.join("link/x"), "new\n").unwrap();
    out(&root, &["add", "link/x"]);
    out(&root, &["commit", "-qm", "directory"]);
    out(&root, &["branch", "up"]);
    out(&root, &["reset", "-q", "--hard", "behind"]);
    assert!(root.join("link").is_symlink());

    out(&root, &["pull", "--rebase", ".", "up"]);

    assert_eq!(fs::read_to_string(root.join("link/x")).unwrap(), "new\n");
    assert_eq!(fs::read_to_string(root.join("real/x")).unwrap(), "real\n");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}

/// Upstream adds a submodule where a directory exists.
#[test]
fn a_directory_in_the_place_of_a_submodule_is_accepted() {
    let (_dir, root) = repo();
    out(&root, &["checkout", "-q", "--", "a"]);
    out(&root, &["branch", "behind"]);
    let info = format!("160000,{},sub", "1".repeat(40));
    out(&root, &["update-index", "--add", "--cacheinfo", &info]);
    out(&root, &["commit", "-qm", "sub"]);
    out(&root, &["branch", "with-sub"]);
    out(&root, &["rm", "-q", "--cached", "sub"]);
    out(&root, &["commit", "-qm", "no sub"]);
    out(&root, &["switch", "-q", "behind"]);
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("sub/mine"), "mine\n").unwrap();

    out(&root, &["pull", "--rebase", ".", "with-sub"]);

    assert_eq!(out(&root, &["log", "-1", "--format=%s"]), "sub\n");
    assert_eq!(fs::read_to_string(root.join("sub/mine")).unwrap(), "mine\n");
}

/// A rename in case only: free on a file system that keeps both names, the
/// same tracked file on one that does not.
#[test]
fn a_rename_in_case_only_goes_through() {
    let (_dir, root) = repo();
    out(&root, &["checkout", "-q", "--", "a"]);
    out(&root, &["branch", "behind"]);
    out(&root, &["mv", "m", "M"]);
    out(&root, &["commit", "-qm", "case"]);
    out(&root, &["switch", "-q", "behind"]);
    out(&root, &["pull", "--rebase", ".", "main"]);
    assert_eq!(out(&root, &["ls-files"]), "M\na\n");
    assert_eq!(fs::read_to_string(root.join("M")).unwrap().trim(), "m");
}

/// As in Git, an ignored file gives way to what upstream adds, at the path
/// itself and in the place of a directory.
#[test]
fn an_ignored_file_in_the_way_is_replaced() {
    for upstream_path in ["build", "build/x"] {
        for behind in ["HEAD~1", "main"] {
            let (_dir, root) = repo();
            out(&root, &["checkout", "-q", "--", "a"]);
            out(&root, &["switch", "-q", "-c", "adds", "HEAD~1"]);
            fs::create_dir_all(root.join(upstream_path).parent().unwrap()).unwrap();
            fs::write(root.join(upstream_path), "theirs\n").unwrap();
            out(&root, &["add", upstream_path]);
            out(&root, &["commit", "-qm", "adds"]);
            out(&root, &["switch", "-q", "main"]);
            out(&root, &["switch", "-q", "-c", "here", behind]);
            fs::write(root.join(".git/info/exclude"), "build\n").unwrap();
            let _ = fs::remove_dir(root.join("build"));
            fs::write(root.join("build"), "ignored\n").unwrap();

            out(&root, &["pull", "--rebase", ".", "adds"]);

            assert_eq!(
                fs::read_to_string(root.join(upstream_path)).unwrap().trim(),
                "theirs",
                "{upstream_path} {behind}"
            );
            assert_eq!(out(&root, &["status", "--porcelain"]), "");
        }
    }
}

/// A submodule in the repository does not keep the edit from being stashed.
#[test]
fn a_fast_forward_keeps_an_edit_beside_a_submodule() {
    for args in [FLAG, CONFIG] {
        let (_dir, root) = repo();
        out(&root, &["checkout", "-q", "--", "a"]);
        let info = format!("160000,{},sub", "1".repeat(40));
        out(&root, &["update-index", "--add", "--cacheinfo", &info]);
        out(&root, &["commit", "-qm", "sub"]);
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(root.join("sub/file"), "in the submodule\n").unwrap();
        out(&root, &["branch", "behind"]);
        fs::write(root.join("later"), "later\n").unwrap();
        out(&root, &["add", "later"]);
        out(&root, &["commit", "-qm", "later"]);
        out(&root, &["branch", "up"]);
        out(&root, &["reset", "-q", "--hard", "behind"]);
        fs::write(root.join("a"), numbered(Some((10, "wip-10")))).unwrap();

        out(&root, &[args, &["up"]].concat());

        assert!(root.join("later").is_file());
        assert_eq!(lines(&root)[9], "wip-10");
        assert_eq!(stash_count(&root), 0);
        assert!(root.join("sub/file").is_file());
    }
}

/// As in git: the edits are set aside before the pull looks what is to be done, so staged ones
/// come back unstaged, and a locked index ends the command.
#[test]
fn a_branch_that_is_up_to_date_gets_its_edits_back() {
    for configured in [false, true] {
        let (_dir, root) = repo();
        out(&root, &["branch", "old", "main~1"]);
        let mut pull = vec!["pull", "--rebase", ".", "old"];
        if configured {
            out(&root, &["config", "rebase.autoStash", "true"]);
            out(&root, &["config", "pull.rebase", "true"]);
            pull.remove(1);
        } else {
            pull.insert(2, "--autostash");
        }
        out(&root, &["add", "a"]);
        let lock = root.join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        let o = arks(&root, &pull);
        assert_eq!(o.status.code(), Some(128), "{pull:?}");
        let said = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(said.contains("fatal: Cannot autostash"), "{said}");
        fs::remove_file(&lock).unwrap();
        assert_eq!(out(&root, &["status", "--porcelain"]), "M  a\n");

        let o = arks(&root, &pull);
        let said = String::from_utf8_lossy(&o.stdout).into_owned();
        assert_eq!(o.status.code(), Some(0), "{said}");
        assert!(said.contains("Created autostash: "), "{said}");
        assert!(
            said.ends_with("Current branch main is up to date.\n"),
            "{said}"
        );
        assert_edit_restored(&root, "main\ninit\n", "up to date");

        // Nothing is set aside where nothing is edited.
        out(&root, &["checkout", "-q", "a"]);
        fs::write(&lock, "").unwrap();
        let o = arks(&root, &pull);
        assert_eq!(o.status.code(), Some(0), "{pull:?}");
        fs::remove_file(&lock).unwrap();
    }
}
