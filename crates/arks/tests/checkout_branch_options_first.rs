//! `checkout` with an option for branches takes no paths: git-checkout(1). A file that is named
//! all the same keeps its change. Each case has fixed values, and is compared with stock git
//! where that is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Branch Tester")
        .env("GIT_AUTHOR_EMAIL", "branch@example.com")
        .env("GIT_COMMITTER_NAME", "Branch Tester")
        .env("GIT_COMMITTER_EMAIL", "branch@example.com")
        .output()
        .expect("spawn")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// The programs that a case runs with: arks, and git where it is installed.
fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    let mut programs = vec![ARKS];
    programs.extend(git.is_ok_and(|out| out.status.success()).then_some("git"));
    programs
}

/// `a` and `b` in one commit and on two branches. `a` has a staged change and one that is not
/// staged, `list` names it.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a"), "one\n").unwrap();
    fs::write(root.join("b"), "one\n").unwrap();
    ok(root, &["add", "a", "b"]);
    ok(root, &["commit", "-qm", "one"]);
    ok(root, &["branch", "side"]);
    ok(root, &["update-ref", "refs/remotes/origin/far", "HEAD"]);
    fs::write(root.join("a"), "staged\n").unwrap();
    ok(root, &["add", "a"]);
    fs::write(root.join("a"), "edited\n").unwrap();
    fs::write(root.join("list"), "a\n").unwrap();
    dir
}

/// What a refused command leaves alone.
fn state(root: &Path) -> (String, String, String, String) {
    (
        fs::read_to_string(root.join("a")).unwrap(),
        ok(root, &["ls-files", "--stage"]),
        ok(root, &["for-each-ref"]),
        fs::read_to_string(root.join(".git/HEAD")).unwrap(),
    )
}

/// Each `(arguments of checkout, git's message)` ends with 128 and changes nothing.
fn refused(cases: &[(&[&str], &str)]) {
    for program in programs() {
        let dir = repository();
        let root = dir.path();
        let before = state(root);
        for (args, message) in cases {
            let out = run(program, root, &[&["checkout"], *args].concat());
            let said = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(128), "{program} {args:?}: {said}");
            assert_eq!(
                said.trim_end(),
                format!("fatal: {message}"),
                "{program} {args:?}"
            );
            assert_eq!(state(root), before, "{program} {args:?}");
        }
    }
}

#[test]
fn a_new_branch_takes_no_paths() {
    let not_a_commit = "'a' is not a commit and a branch 'n' cannot be created from it";
    let both = "Cannot update paths and switch to branch 'n' at the same time.";
    refused(&[
        (&["-b", "n", "--", "a"], not_a_commit),
        (&["-B", "n", "--", "a"], not_a_commit),
        (&["--orphan", "n", "--", "a"], not_a_commit),
        (&["-q", "-f", "-b", "n", "--", "a"], not_a_commit),
        (&["-m", "-b", "n", "--", "a"], not_a_commit),
        (&["-b", "n", "--ours", "a"], not_a_commit),
        (&["-b", "n", "--no-overlay", "--", "a"], not_a_commit),
        (&["-b", "n", "a"], not_a_commit),
        (&["-b", "n", "HEAD", "--", "a"], both),
        (&["-B", "side", "-p"], &both.replace("'n'", "'side'")),
        (&["--orphan", "n", "HEAD", "a"], both),
        (&["-b", "n", "--ours", "--", "a", "b"], both),
        (&["-b", "n", "--pathspec-from-file=list"], both),
        (&["-b", "n", "-p"], both),
        (&["-b", "n", "-p", "HEAD"], both),
        (
            &["-b", "side", "HEAD", "--", "a"],
            "a branch named 'side' already exists",
        ),
        (
            &["-b", "n", "-B", "m", "--", "a"],
            "options '-b', '-B', and '--orphan' cannot be used together",
        ),
    ]);
}

#[test]
fn detach_and_track_take_no_paths() {
    let detach = "git checkout: --detach does not take a path argument 'a'";
    let no_name = "--track needs a branch name";
    let track = "'--track' cannot be used with updating paths";
    let log = "'-l' cannot be used with updating paths";
    refused(&[
        (&["--detach", "--", "a"], detach),
        (&["--detach", "HEAD", "--", "a"], detach),
        (&["--detach", "HEAD", "a"], detach),
        (&["--detach", "--ours", "a"], detach),
        (&["--detach", "-p", "a"], detach),
        (
            &["--detach", "-p"],
            "'--detach' cannot be used with updating paths",
        ),
        (
            &["--detach", "--pathspec-from-file=list"],
            "options '--pathspec-from-file' and '--detach' cannot be used together",
        ),
        (&["--track", "--", "a"], no_name),
        (&["--no-track", "--", "a"], no_name),
        (&["--no-track", "a"], "missing branch name; try -b"),
        (&["--track", "origin/far", "--", "a"], track),
        (&["--track", "origin/far", "a"], track),
        (&["-b", "n", "--track", "side", "--", "a"], track),
        (&["-l", "--", "a"], log),
        (&["-l", "a"], log),
        (&["-l", "side", "--", "a"], log),
    ]);
}

#[test]
fn options_for_files_do_not_go_with_a_new_branch() {
    let sides = "'--ours/--theirs' cannot be used with switching branches";
    let overlay = "'--[no]-overlay' cannot be used with switching branches";
    refused(&[
        (&["-b", "n", "--ours"], sides),
        (&["--detach", "--theirs"], sides),
        (&["--orphan", "n", "--no-overlay"], overlay),
        (&["--detach", "--overlay"], overlay),
        (
            &["-b", "n", "--detach"],
            "'--detach' cannot be used with '-b/-B/--orphan'",
        ),
        (
            &["--orphan", "n", "--track"],
            "'--orphan' cannot be used with '-t'",
        ),
        (
            &["--orphan", "n", "HEAD^{tree}"],
            "Cannot switch branch to a non-commit 'HEAD^{tree}'",
        ),
    ]);
}

#[test]
fn two_dashes_without_a_path_change_nothing() {
    let cases: [(&[&str], &str); 6] = [
        (&["-b", "n", "--"], "refs/heads/n"),
        (&["-b", "n", "HEAD", "--"], "refs/heads/n"),
        (&["-B", "side", "side", "--"], "refs/heads/side"),
        (&["--orphan", "n", "--"], "refs/heads/n"),
        (&["--detach", "--"], ""),
        (&["--detach", "side", "--"], ""),
    ];
    for program in programs() {
        for (args, branch) in cases {
            let dir = repository();
            let root = dir.path();
            let before = state(root);
            let out = run(program, root, &[&["checkout"], args].concat());
            let said = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(0), "{program} {args:?}: {said}");
            assert_eq!(out.stdout, b"M\ta\n", "{program} {args:?}");
            let head = run(ARKS, root, &["symbolic-ref", "-q", "HEAD"]).stdout;
            assert_eq!(
                String::from_utf8_lossy(&head).trim_end(),
                branch,
                "{program} {args:?}"
            );
            let after = state(root);
            assert_eq!(
                (after.0, after.1),
                (before.0, before.1),
                "{program} {args:?}"
            );
        }
    }
}

#[test]
fn orphan_before_the_first_commit() {
    for program in programs() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        ok(root, &["init", "-q", "-b", "main"]);
        fs::write(root.join("a"), "one\n").unwrap();
        ok(root, &["add", "a"]);
        let index = ok(root, &["ls-files", "--stage"]);
        let out = run(program, root, &["checkout", "--orphan", "n"]);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{program}: {said}");
        assert_eq!(said, "Switched to a new branch 'n'\n", "{program}");
        assert_eq!(ok(root, &["symbolic-ref", "HEAD"]), "refs/heads/n");
        assert_eq!(ok(root, &["ls-files", "--stage"]), index, "{program}");
        assert_eq!(fs::read_to_string(root.join("a")).unwrap(), "one\n");
    }
}

#[test]
fn an_open_merge_stays() {
    let cases: [(&[&str], i32, &str); 5] = [
        (
            &["-b", "n", "--", "b"],
            128,
            "fatal: 'b' is not a commit and a branch 'n' cannot be created from it\n",
        ),
        (
            &["--detach", "--", "a"],
            128,
            "fatal: git checkout: --detach does not take a path argument 'a'\n",
        ),
        (
            &["-b", "n", "--"],
            1,
            "error: you need to resolve your current index first\n",
        ),
        (
            &["--detach", "--"],
            1,
            "error: you need to resolve your current index first\n",
        ),
        (
            &["--orphan", "n", "--"],
            1,
            "error: you need to resolve your current index first\n",
        ),
    ];
    for program in programs() {
        let dir = repository();
        let root = dir.path();
        ok(root, &["reset", "-q", "--hard"]);
        for (branch, text) in [("side", "side\n"), ("main", "main\n")] {
            ok(root, &["switch", "-q", branch]);
            fs::write(root.join("a"), text).unwrap();
            ok(root, &["commit", "-qam", branch]);
        }
        assert_eq!(run(ARKS, root, &["merge", "side"]).status.code(), Some(1));
        fs::write(root.join("b"), "edited\n").unwrap();
        let before = state(root);
        for (args, code, message) in cases {
            let out = run(program, root, &[&["checkout"], args].concat());
            let said = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(code), "{program} {args:?}: {said}");
            assert!(said.ends_with(message), "{program} {args:?}: {said}");
            assert_eq!(state(root), before, "{program} {args:?}");
            assert_eq!(fs::read_to_string(root.join("b")).unwrap(), "edited\n");
            assert!(root.join(".git/MERGE_HEAD").exists(), "{program} {args:?}");
        }
    }
}

/// What is in front of `--` is one branch or commit, and no path.
#[test]
fn a_name_in_front_of_two_dashes_is_no_path() {
    let nul = "fatal: the option '--pathspec-file-nul' requires '--pathspec-from-file'\n";
    let side = "fatal: '--ours/--theirs' cannot be used with switching branches\n";
    let overlay = "fatal: '--[no]-overlay' cannot be used with switching branches\n";
    let two = "fatal: only one reference expected, 2 given.\n";
    let refused: [(&[&str], &str); 26] = [
        (&["side", "a", "--"], two),
        (&["a", "b", "--"], two),
        (&["a", "--"], "fatal: invalid reference: a\n"),
        (&["no", "--"], "fatal: invalid reference: no\n"),
        (&["-", "--"], "fatal: invalid reference: @{-1}\n"),
        (&["--ours", "side", "--"], side),
        (&["--ours", "side"], side),
        (&["-f", "--theirs", "side"], side),
        (&["--overlay", "side"], overlay),
        (&["--no-overlay", "side", "--"], overlay),
        (&["--overlay"], overlay),
        (&["--ours", "--overlay"], overlay),
        (&["--no-overlay", "HEAD"], overlay),
        (&["--ours", "HEAD"], side),
        (&["side", "a", "--", "a"], two),
        (&["-f", "side", "a", "--", "b"], two),
        (&["--no-overlay", "side", "a", "--", "a"], two),
        (&["a", "b", "--", "a"], two),
        (&["-p", "side", "a", "--", "a"], two),
        (&["a", "--", "a"], "fatal: invalid reference: a\n"),
        (&["no", "--", "a"], "fatal: invalid reference: no\n"),
        (&["-", "--", "a"], "fatal: invalid reference: @{-1}\n"),
        (&["--ours", "a", "--", "a"], "fatal: invalid reference: a\n"),
        (&["--pathspec-file-nul", "a"], nul),
        (&["--pathspec-file-nul", "side"], nul),
        (&["--pathspec-file-nul", "-b", "n"], nul),
    ];
    for program in programs() {
        let dir = repository();
        let root = dir.path();
        let before = state(root);
        for (args, message) in refused {
            let out = run(program, root, &[&["checkout"], args].concat());
            let said = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(128), "{program} {args:?}: {said}");
            assert_eq!(said, message, "{program} {args:?}");
            assert_eq!(state(root), before, "{program} {args:?}");
        }
        // The last branch, by its name and by `-`.
        for (args, head) in [
            (&["side", "--"], "refs/heads/side"),
            (&["-", "--"], "refs/heads/main"),
            (&["-q", "side", "--"], "refs/heads/side"),
        ] as [(&[&str], &str); 3]
        {
            let out = run(program, root, &[&["checkout"], args].concat());
            assert_eq!(out.status.code(), Some(0), "{program} {args:?}");
            assert_eq!(ok(root, &["symbolic-ref", "HEAD"]), head, "{program}");
            assert_eq!(state(root).0, before.0, "{program} {args:?}");
            assert_eq!(state(root).1, before.1, "{program} {args:?}");
        }
        // Without a name the files stay, and `-f` puts them back.
        let out = run(program, root, &["checkout", "--"]);
        assert_eq!(out.status.code(), Some(0), "{program}");
        assert_eq!(state(root).0, before.0, "{program}");
        let out = run(program, root, &["checkout", "-f", "main", "--"]);
        assert_eq!(out.status.code(), Some(0), "{program}");
        assert_eq!(state(root).0, "one\n", "{program}");
    }
}
