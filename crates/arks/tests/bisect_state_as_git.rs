//! The state of a bisect lies where git keeps it: each program goes on with a
//! bisect of the other.
//!
//! Git behaviour: git-bisect(1); the files, messages and exit codes were read
//! with git 2.43.0.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Bisect Tester")
        .env("GIT_AUTHOR_EMAIL", "bisect@example.com")
        .env("GIT_COMMITTER_NAME", "Bisect Tester")
        .env("GIT_COMMITTER_EMAIL", "bisect@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("spawn")
}

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn arks(root: &Path, args: &[&str]) -> Output {
    run(ARKS, root, args)
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(o.status.success(), "{args:?}: {o:?}");
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Exit code and standard error of a command that fails.
fn failure(root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let o = arks(root, args);
    let text = String::from_utf8_lossy(&o.stderr).trim_end().to_string();
    (o.status.code(), text)
}

/// `c1` to `c8` in one line; every commit changes `f`, even ones `d/g` too.
fn line() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    for n in 1..=8 {
        fs::write(root.join("f"), format!("{n}\n")).unwrap();
        fs::write(root.join("d/g"), format!("{}\n", n / 2)).unwrap();
        out(&root, &["add", "f", "d/g"]);
        out(&root, &["commit", "-qm", &format!("c{n}")]);
    }
    (dir, root)
}

fn id(root: &Path, rev: &str) -> String {
    out(root, &["rev-parse", rev]).trim().into()
}

fn subject(root: &Path, rev: &str) -> String {
    out(root, &["log", "-1", "--format=%s", rev]).trim().into()
}

fn file(root: &Path, name: &str) -> Option<String> {
    fs::read_to_string(root.join(".git").join(name)).ok()
}

/// The `BISECT_*` files that are there.
fn files(root: &Path) -> Vec<String> {
    let names = fs::read_dir(root.join(".git")).unwrap().flatten();
    let mut names: Vec<String> = names
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("BISECT_") || name.starts_with("arks-bisect"))
        .collect();
    names.sort();
    names
}

#[test]
fn a_bisect_is_kept_in_the_files_of_git() {
    let (_dir, root) = line();
    out(&root, &["bisect", "start"]);
    assert_eq!(files(&root), ["BISECT_LOG", "BISECT_NAMES", "BISECT_START"]);
    out(&root, &["bisect", "bad"]);
    out(&root, &["bisect", "good", "main~7"]);
    let (bad, good, middle) = (id(&root, "main"), id(&root, "main~7"), id(&root, "main~4"));
    assert_eq!(id(&root, "HEAD"), middle);
    let read = |name| file(&root, name).unwrap();
    assert_eq!(read("BISECT_START"), "main\n");
    assert_eq!(read("BISECT_NAMES"), "\n");
    assert_eq!(read("BISECT_TERMS"), "bad\ngood\n");
    assert_eq!(read("BISECT_EXPECTED_REV"), format!("{middle}\n"));
    assert_eq!(read("BISECT_ANCESTORS_OK"), "");
    let log = format!(
        "git bisect start
# status: waiting for both 'good' and 'bad' commits
# bad: [{bad}] c8
git bisect bad {bad}
# status: waiting for 'good' commit(s), 'bad' commit known
# good: [{good}] c1
git bisect good {good}
"
    );
    assert_eq!(read("BISECT_LOG"), log);
    assert_eq!(out(&root, &["bisect", "log"]), log);
    let moved = format!("checkout: moving from main to {middle}\n");
    assert!(file(&root, "logs/HEAD").unwrap().ends_with(&moved));
    out(&root, &["bisect", "reset"]);
    assert!(files(&root).is_empty());
}

/// The words of git 2.56; git 2.43 says good and bad whatever the terms are.
#[test]
fn the_status_names_the_terms() {
    let (_dir, root) = line();
    let start = ["bisect", "start", "--term-new=x", "--term-old=y"];
    let status = |args: &[&str]| out(&root, args);
    assert_eq!(
        status(&start),
        "status: waiting for both 'y' and 'x' commits\n"
    );
    for (rev, known) in [("main~7", "1 'y' commit"), ("main~6", "2 'y' commits")] {
        let text = format!("status: waiting for 'x' commit, {known} known\n");
        assert_eq!(status(&["bisect", "y", rev]), text);
    }
    let terms = "Your current terms are 'y' for the old state\nand 'x' for the new state.\n";
    assert_eq!(status(&["bisect", "terms"]), terms);
}

#[test]
fn a_start_with_everything_is_recorded() {
    let (_dir, root) = line();
    let start = [
        "bisect",
        "start",
        "--term-new=x",
        "--term-old",
        "y",
        "--first-parent",
        "--no-checkout",
        "main",
        "main~7",
        "--",
        "d",
        "it's",
    ];
    out(&root, &start);
    let (bad, good) = (id(&root, "main"), id(&root, "main~7"));
    let read = |name| file(&root, name).unwrap();
    assert_eq!(read("BISECT_NAMES"), " '--' 'd' 'it'\\''s'\n");
    assert_eq!(read("BISECT_FIRST_PARENT"), "\n");
    assert_eq!(read("BISECT_HEAD"), read("BISECT_EXPECTED_REV"));
    assert_eq!(read("BISECT_TERMS"), "x\ny\n");
    let log = format!(
        "# x: [{bad}] c8\n# y: [{good}] c1\ngit bisect start '--term-new=x' '--term-old' 'y' '--first-parent' '--no-checkout' 'main' 'main~7' '--' 'd' 'it'\\''s'\n"
    );
    assert_eq!(read("BISECT_LOG"), log);
    assert_eq!(subject(&root, "HEAD"), "c8");
}

/// Path words count from the top of the work tree, wherever the start was.
#[test]
fn paths_count_from_the_top() {
    let (_dir, root) = line();
    let below = root.join("d");
    let start = |path| out(&below, &["bisect", "start", "main", "main~7", "--", path]);
    assert!(start("d/g").starts_with("Bisecting: 1 revision left"));
    assert!(start(":/d").starts_with("Bisecting: 1 revision left"));
    assert!(start(".").starts_with("Bisecting: 3 revisions left"));
    let (code, text) = failure(&below, &["bisect", "start", "main", "main~7", "--", "../f"]);
    assert_eq!(code, Some(128));
    assert!(text.contains("'../f' is outside repository at"), "{text}");
}

#[test]
fn terms_are_checked_at_the_start() {
    let (_dir, root) = line();
    for (term, why) in [
        ("--term-new=a b", "'a b' is not a valid term"),
        ("--term-old=x..y", "'x..y' is not a valid term"),
        ("--term-new=x.lock", "'x.lock' is not a valid term"),
        ("--term-new=", "'' is not a valid term"),
        (
            "--term-new=log",
            "can't use the builtin command 'log' as a term",
        ),
        (
            "--term-new=old",
            "can't change the meaning of the term 'old'",
        ),
        ("--term-old=bad", "please use two different terms"),
    ] {
        let refused = (Some(1), format!("error: {why}"));
        assert_eq!(failure(&root, &["bisect", "start", term]), refused);
        assert_eq!(file(&root, "BISECT_TERMS"), None);
        out(&root, &["bisect", "reset"]);
    }
    let refused = (Some(1), "error: unrecognized option: '--bogus'".into());
    assert_eq!(failure(&root, &["bisect", "start", "--bogus"]), refused);
    assert!(files(&root).is_empty());
    out(&root, &["bisect", "start", "--term-new=a/b", "main"]);
    assert_eq!(id(&root, "refs/bisect/a/b"), id(&root, "main"));
}

#[test]
fn a_wrong_revision_leaves_the_bisect_as_it_is() {
    let (_dir, root) = line();
    out(&root, &["bisect", "start", "main", "main~7"]);
    let log = file(&root, "BISECT_LOG");
    let text = "fatal: 'nope' does not appear to be a valid revision";
    let refused = (Some(128), text.to_string());
    let start = ["bisect", "start", "nope", "--", "f"];
    assert_eq!(failure(&root, &start), refused);
    let refused = (Some(1), "error: Bad rev input: nope".to_string());
    assert_eq!(failure(&root, &["bisect", "good", "nope"]), refused);
    assert_eq!(file(&root, "BISECT_LOG"), log);
    assert_eq!(subject(&root, "HEAD"), "c4");
}

#[test]
fn a_log_is_replayed() {
    let (dir, root) = line();
    out(
        &root,
        &["bisect", "start", "--term-new=x", "main", "main~7"],
    );
    out(&root, &["bisect", "good"]);
    out(&root, &["bisect", "x"]);
    let log = out(&root, &["bisect", "log"]);
    let at = id(&root, "HEAD");
    let kept = dir.path().join("log");
    fs::write(&kept, &log).unwrap();
    let kept = kept.to_str().unwrap();
    out(&root, &["bisect", "start"]);
    out(&root, &["bisect", "replay", kept]);
    assert_eq!(id(&root, "HEAD"), at);
    assert_eq!(out(&root, &["bisect", "log"]), log);

    fs::write(kept, "git bisect start\ngit bisect frob main\n").unwrap();
    let (code, text) = failure(&root, &["bisect", "replay", kept]);
    assert_eq!(code, Some(1));
    assert!(text.ends_with("error: 'frob'?? what are you talking about?"));
    let missing = "error: cannot read file 'nope' for replaying".to_string();
    assert_eq!(
        failure(&root, &["bisect", "replay", "nope"]),
        (Some(1), missing)
    );
}

#[test]
fn visualize_lists_what_is_left() {
    let (_dir, root) = line();
    let show = ["bisect", "visualize", "--format=%s"];
    assert_eq!(failure(&root, &show), (Some(1), String::new()));
    out(&root, &["bisect", "start", "main", "main~7"]);
    out(&root, &["bisect", "good"]);
    assert_eq!(out(&root, &show), "c8\nc7\nc6\nc5\n");
}

#[test]
fn next_needs_only_a_bad_commit() {
    let (_dir, root) = line();
    out(&root, &["bisect", "start"]);
    assert_eq!(
        failure(&root, &["bisect", "next"]),
        (Some(1), String::new())
    );
    out(&root, &["bisect", "bad"]);
    let next = Command::new(ARKS)
        .args(["bisect", "next"])
        .current_dir(&root)
        .env("ARKS_PERSONALITY", "git")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(next.status.success(), "{next:?}");
    assert_eq!(subject(&root, "HEAD"), "c4");
}

#[test]
fn branch_names_the_bisect() {
    let (_dir, root) = line();
    out(&root, &["bisect", "start"]);
    assert_eq!(out(&root, &["branch"]), "* main\n");
    out(&root, &["bisect", "bad"]);
    out(&root, &["bisect", "good", "main~7"]);
    let at = id(&root, "HEAD")[..7].to_string();
    let branches = "* (no branch, bisect started on main)\n  main\n";
    assert_eq!(out(&root, &["branch"]), branches);
    out(&root, &["bisect", "reset", "HEAD"]);
    out(&root, &["bisect", "start"]);
    let branches = format!("* (no branch, bisect started on {at})\n  main\n");
    assert_eq!(out(&root, &["branch"]), branches);
}

/// The next commit after a skip depends on the marks only.
#[test]
fn a_skip_leads_to_the_same_commit_again() {
    let (_dir, root) = line();
    let skip = || {
        out(&root, &["bisect", "start", "main", "main~7"]);
        out(&root, &["bisect", "skip"]);
        subject(&root, "HEAD")
    };
    let next = skip();
    assert!(!["c1", "c4", "c8"].contains(&next.as_str()), "{next}");
    assert_eq!(skip(), next);
    out(&root, &["bisect", "next"]);
    assert_eq!(subject(&root, "HEAD"), next);
}

#[test]
fn a_bare_repository_is_bisected_without_a_checkout() {
    let (dir, root) = line();
    out(&root, &["clone", "-q", "--bare", ".", "../b.git"]);
    let bare = dir.path().join("b.git");
    for _ in 0..2 {
        out(&bare, &["bisect", "start", "main", "main~7"]);
        assert_eq!(subject(&bare, "BISECT_HEAD"), "c4");
    }
    out(&bare, &["bisect", "bad"]);
    assert_eq!(subject(&bare, "refs/bisect/bad"), "c4");
    out(&bare, &["bisect", "reset"]);
    assert!(!bare.join("BISECT_START").exists());
}

#[test]
fn only_a_skipped_bad_commit_is_left() {
    let (_dir, root) = line();
    out(&root, &["bisect", "start"]);
    out(&root, &["bisect", "skip", "main"]);
    assert_eq!(file(&root, "BISECT_TERMS"), None);
    out(&root, &["bisect", "bad", "main"]);
    let end = arks(&root, &["bisect", "good", "main~1"]);
    assert_eq!(end.status.code(), Some(2));
    let bad = id(&root, "main");
    let text = String::from_utf8_lossy(&end.stdout).into_owned();
    assert!(
        text.contains(&format!("could be any of:\n{bad}\nWe cannot")),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn a_command_that_fails_on_a_good_commit_ends_the_run() {
    let (_dir, root) = line();
    out(&root, &["bisect", "start", "main", "main~7"]);
    let script = "test $(cat f) = 1 && exit 200; exit 127";
    let (code, text) = failure(&root, &["bisect", "run", "sh", "-c", script]);
    assert_eq!(code, Some(1));
    assert!(text.contains("error: unable to verify 'sh' '-c'"), "{text}");
    assert_eq!(subject(&root, "HEAD"), "c4");
    assert_eq!(subject(&root, "refs/bisect/bad"), "c8");
}

/// Two work trees bisect side by side, also without a checkout.
#[test]
fn each_work_tree_has_its_own_bisect() {
    let (dir, root) = line();
    let other = dir.path().join("w");
    let path = other.to_str().unwrap();
    out(&root, &["worktree", "add", "-q", path, "-b", "other"]);
    out(
        &root,
        &["bisect", "start", "--no-checkout", "main", "main~7"],
    );
    out(
        &other,
        &["bisect", "start", "--no-checkout", "main~2", "main~4"],
    );
    assert_eq!(subject(&root, "BISECT_HEAD"), "c4");
    assert_eq!(subject(&other, "BISECT_HEAD"), "c5");
    out(&other, &["bisect", "reset"]);
    assert_eq!(subject(&root, "BISECT_HEAD"), "c4");
}

/// An older arks kept the state in a directory of its own.
#[test]
fn a_bisect_of_an_older_arks_can_be_ended() {
    for dir in [".git/arks-bisect", ".git/arks/state/bisect"] {
        let (_dir, root) = line();
        out(&root, &["update-ref", "refs/bisect/bad", "main"]);
        out(&root, &["checkout", "-q", "main~3"]);
        let state = root.join(dir);
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("start"), "refs/heads/main\n").unwrap();
        fs::write(state.join("terms"), "bad\ngood\n").unwrap();
        let (code, text) = failure(&root, &["bisect", "good"]);
        assert_eq!(code, Some(1));
        assert!(text.contains("arks bisect reset"), "{text}");
        out(&root, &["bisect", "reset"]);
        assert_eq!(id(&root, "HEAD"), id(&root, "main"));
        assert_eq!(out(&root, &["symbolic-ref", "HEAD"]), "refs/heads/main\n");
        assert!(!state.exists() && files(&root).is_empty());
        assert_eq!(out(&root, &["for-each-ref", "refs/bisect"]), "");
    }
}

/// The programs take turns in one bisect; the log is that of git alone.
#[test]
fn git_and_arks_take_turns() {
    let mut logs = Vec::new();
    for turn in [["git", ARKS], [ARKS, "git"], ["git", "git"]] {
        let (_dir, root) = line();
        let start = [
            "bisect",
            "start",
            "--term-old=fine",
            "main",
            "main~7",
            "--",
            "f",
        ];
        let steps: [&[&str]; 3] = [&start, &["bisect", "fine"], &["bisect", "bad"]];
        for (i, step) in steps.iter().enumerate() {
            let o = run(turn[i % 2], &root, step);
            assert!(o.status.success(), "{turn:?} {step:?}: {o:?}");
        }
        assert_eq!(subject(&root, "refs/bisect/bad"), "c6", "{turn:?}");
        logs.push(file(&root, "BISECT_LOG"));
        let o = run(turn[1], &root, &["bisect", "reset"]);
        assert!(o.status.success(), "{o:?}");
        assert!(files(&root).is_empty(), "{turn:?}");
        assert_eq!(out(&root, &["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    }
    assert_eq!(logs[0], logs[2]);
    assert_eq!(logs[1], logs[2]);
}
