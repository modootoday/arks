//! End-to-end CLI tests for glob pathspecs and pathspec magic in `add`
//! (#1014 item 1, #1017 item 3).
//!
//! Git behaviour: gitglossary(7) "pathspec" (a glob `*` also matches `/`
//! unless `:(glob)` is given; `:/` / `:(top)`, `:(exclude)` / `:!` / `:^`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Pathspec Tester")
        .env("GIT_AUTHOR_EMAIL", "pathspec@example.com")
        .env("GIT_COMMITTER_NAME", "Pathspec Tester")
        .env("GIT_COMMITTER_EMAIL", "pathspec@example.com")
        .env("ARKS_PERSONALITY", "git")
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

/// Tracked: `a`, `run.sh`, `d/t.txt`, `.gitignore` (`*.log`). Then `a` and
/// `run.sh` are edited and `new.txt`, `d/q.txt`, `e/new`, `e/sub/deep.sh` and
/// the ignored `x.log` are created.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), "a\n").unwrap();
    fs::write(root.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::write(root.join("d/t.txt"), "h\n").unwrap();
    fs::write(root.join(".gitignore"), "*.log\n").unwrap();
    out(&root, &["add", "a", "run.sh", "d/t.txt", ".gitignore"]);
    out(&root, &["commit", "-m", "init"]);
    fs::create_dir_all(root.join("e/sub")).unwrap();
    fs::write(root.join("a"), "a\nz\n").unwrap();
    fs::write(root.join("run.sh"), "#!/bin/sh\nx\n").unwrap();
    fs::write(root.join("new.txt"), "n\n").unwrap();
    fs::write(root.join("d/q.txt"), "q\n").unwrap();
    fs::write(root.join("e/new"), "n\n").unwrap();
    fs::write(root.join("e/sub/deep.sh"), "s\n").unwrap();
    fs::write(root.join("x.log"), "l\n").unwrap();
    (dir, root)
}

/// Paths staged after `add <specs>` run in `cwd` (relative to `root`).
fn staged_after(cwd_rel: &str, specs: &[&str]) -> Vec<String> {
    let (_dir, root) = repo();
    let mut args = vec!["add", "--"];
    args.extend_from_slice(specs);
    out(&root.join(cwd_rel), &args);
    staged(&root)
}

fn staged(root: &Path) -> Vec<String> {
    out(root, &["diff", "--cached", "--name-only"])
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn a_glob_selects_tracked_and_untracked_paths_across_directories() {
    assert_eq!(staged_after("", &["e/*"]), ["e/new", "e/sub/deep.sh"]);
    assert_eq!(staged_after("", &["*.sh"]), ["e/sub/deep.sh", "run.sh"]);
    assert_eq!(staged_after("", &["*.txt"]), ["d/q.txt", "new.txt"]);
    // From a subdirectory the glob is relative to it.
    assert_eq!(staged_after("e", &["*.sh"]), ["e/sub/deep.sh"]);
}

#[test]
fn glob_magic_keeps_star_inside_one_directory() {
    assert_eq!(staged_after("", &[":(glob)*.txt"]), ["new.txt"]);
    assert_eq!(
        staged_after("", &[":(glob)**/*.txt"]),
        ["d/q.txt", "new.txt"]
    );
}

#[test]
fn top_magic_is_relative_to_the_top_of_the_work_tree() {
    assert_eq!(staged_after("d", &[":/a"]), ["a"]);
    assert_eq!(
        staged_after("d", &[":/"]),
        [
            "a",
            "d/q.txt",
            "e/new",
            "e/sub/deep.sh",
            "new.txt",
            "run.sh"
        ]
    );
}

#[test]
fn exclude_magic_removes_paths_from_the_selection() {
    assert_eq!(
        staged_after("", &[".", ":(exclude)new.txt"]),
        ["a", "d/q.txt", "e/new", "e/sub/deep.sh", "run.sh"]
    );
    assert_eq!(
        staged_after("", &[".", ":!e", ":^*.sh"]),
        ["a", "d/q.txt", "new.txt"]
    );
    // Only exclusions: they apply to the current directory.
    assert_eq!(
        staged_after("", &[":!new.txt"]),
        ["a", "d/q.txt", "e/new", "e/sub/deep.sh", "run.sh"]
    );
}

#[test]
fn a_glob_stages_deletions_and_respects_update_mode() {
    let (_dir, root) = repo();
    fs::remove_file(root.join("d/t.txt")).unwrap();
    out(&root, &["add", "d/*"]);
    assert_eq!(staged(&root), ["d/q.txt", "d/t.txt"]);

    // `-u` takes tracked paths only.
    let (_dir, root) = repo();
    out(&root, &["add", "-u", "*.sh"]);
    assert_eq!(staged(&root), ["run.sh"]);
}

#[test]
fn a_glob_without_a_match_fails_and_stages_nothing() {
    for spec in ["nomatch*", "*.log"] {
        let (_dir, root) = repo();
        let add = arks(&root, &["add", spec]);
        assert_eq!(add.status.code(), Some(128), "add {spec}");
        assert!(
            String::from_utf8_lossy(&add.stderr)
                .contains(&format!("pathspec '{spec}' did not match any files")),
            "{}",
            String::from_utf8_lossy(&add.stderr)
        );
        assert!(staged(&root).is_empty());
    }
}

#[test]
fn the_options_of_git_change_what_an_argument_means() {
    let refused: [&[&str]; 2] = [&["--literal-pathspecs", "add", "*.txt"], &["add", "*/"]];
    for args in refused {
        let (_dir, root) = repo();
        let o = arks(&root, args);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert_eq!(o.status.code(), Some(128), "{args:?}: {err}");
        let expected = format!(
            "fatal: pathspec '{}' did not match any files",
            args[args.len() - 1]
        );
        assert!(err.contains(&expected), "{args:?}: {err}");
        assert_eq!(staged(&root), [""; 0], "{args:?}");
    }
    let taken: [(&[&str], &[&str]); 4] = [
        (&["--glob-pathspecs", "add", "*.txt"], &["new.txt"]),
        (&["--noglob-pathspecs", "add", ":(glob)*.txt"], &["new.txt"]),
        (&["--icase-pathspecs", "add", "NEW.TXT"], &["new.txt"]),
        (&["add", ":(icase)RUN.*"], &["run.sh"]),
    ];
    for (args, expected) in taken {
        let (_dir, root) = repo();
        out(&root, args);
        assert_eq!(staged(&root), expected, "{args:?}");
    }
}

#[test]
fn a_file_with_the_name_of_a_pattern_does_not_hide_the_pattern() {
    let (_dir, root) = repo();
    for text in ["one\n", "two\n"] {
        fs::write(root.join("[x].c"), text).unwrap();
        fs::write(root.join("x.c"), text).unwrap();
        out(&root, &["add", "[x].c", "x.c"]);
        if text == "one\n" {
            out(&root, &["commit", "-m", "c"]);
        } else {
            out(&root, &["reset", "-q"]);
        }
    }
    out(&root, &["add", "[x].c"]);
    assert_eq!(staged(&root), ["[x].c", "x.c"]);
}

/// Exclusions alone are about the whole work tree, also in a directory; `:` is the directory.
#[test]
fn without_a_name_the_whole_work_tree_is_meant() {
    let rows: [(&str, &str, &[&str]); 3] = [
        (
            "d",
            ":!q.txt",
            &["a", "e/new", "e/sub/deep.sh", "new.txt", "run.sh"],
        ),
        ("d", ":", &["d/q.txt"]),
        (
            ".",
            ":",
            &[
                "a",
                "d/q.txt",
                "e/new",
                "e/sub/deep.sh",
                "new.txt",
                "run.sh",
            ],
        ),
    ];
    for (directory, spec, expected) in rows {
        let (_dir, root) = repo();
        out(&root.join(directory), &["add", spec]);
        assert_eq!(staged(&root), expected, "{spec} in {directory}");
    }
}

/// A name with magic is refused like the name alone when the file is ignored.
#[test]
fn an_ignored_file_is_named_with_magic() {
    for args in [&["add", ":/x.log"][..], &["add", ":/x.log", "*.txt"]] {
        let (_dir, root) = repo();
        let o = arks(&root, args);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert_eq!(o.status.code(), Some(1), "{args:?}: {err}");
        assert!(err.contains("x.log"), "{args:?}: {err}");
    }
}
