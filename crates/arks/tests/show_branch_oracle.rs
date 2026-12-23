//! `show-branch` against stock git: which branches become columns, the order and the names of
//! the commits, where the list ends, reflog entries and errors. Skipped when `git` is not on
//! PATH.

use std::path::Path;
use std::process::{Command, Output};

/// Commands for the repository of [`history`], the arguments of one between two bars.
const COMMANDS: &str = "|-a|-r|-r main|-a old|--current|--current topic/b|--current -r|\
    main topic/b|topic/a main|topic/b|HEAD main|main main|refs/heads/main main|\
    topic/*|heads/topic/*|*|v*|no*|nope|main nope|main --list|HEAD:|main:|@|\
    --sparse|--sparse main topic/b|--topics|--topics --more=2 main topic/b|--topics main v1|\
    --more|--more=3|--more=9 topic/b|--more=-1|--more=x|--more --no-more|--list|--list topic/b~1^2|\
    --list --more=1|--topo-order|--date-order|--topo-order --date-order|--no-name|--sha1-name|\
    --sha1-name --no-name|--independent|--independent main old|--independent main main|\
    --merge-base|--merge-base main topic/b|--merge-base main lone|--merge-base --independent|\
    --merge-base --list|--independent --more=1|--color|--color=always topic/a main|--color=never|\
    --color=x|--no-color|main lone|main lone topic/b|--bogus|-x|--sparse=1|\
    -g|-g main|-g HEAD|-g topic/b|-g lone|-g nope|-g v2|-g main old|-g --list|-g --topics|-g -a|\
    -g --more=1|-g --current|-g --independent|--reflog=2,1|--reflog=2,99|--reflog=0|--reflog=27|\
    --reflog=x|--reflog=,1|--reflog=2,2018-01-01|--reflog=2,2001-01-01";

fn run(program: &str, dir: &Path, time: usize, args: &[&str]) -> Output {
    // Nearly a year between two steps, so that every reflog entry has another age.
    let date = format!("{} +0000", 1_400_000_000 + time * 30_000_000);
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "a")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "c")
        .env("GIT_COMMITTER_EMAIL", "c@example.com")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap()
}

/// `topic/a` leaves `main` early, `topic/b` later and merges `topic/a`; `old` stands where
/// `topic/a` began, and `lone` shares nothing with the others.
fn history(dir: &Path) {
    let git = |time: usize, args: &[&str]| {
        let out = run("git", dir, time, args);
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let commit = |time: usize, message: &str| {
        git(time, &["commit", "-q", "--allow-empty", "-m", message]);
    };
    git(0, &["init", "-q", "-b", "main"]);
    commit(0, "c0");
    commit(1, "c1\nand more\n\nbody");
    git(1, &["branch", "old"]);
    git(1, &["checkout", "-qb", "topic/a"]);
    commit(2, "a1");
    commit(3, "a2");
    git(3, &["checkout", "-q", "main"]);
    commit(4, "c2");
    git(4, &["checkout", "-qb", "topic/b"]);
    commit(5, "[PATCH] b1");
    git(
        5,
        &["merge", "-q", "--no-ff", "-m", "b merges a", "topic/a"],
    );
    commit(6, "b2");
    let lone = git(6, &["commit-tree", "-m", "l0", "HEAD^{tree}"]);
    git(6, &["branch", "lone", &lone]);
    git(6, &["checkout", "-q", "main"]);
    commit(7, "c3");
    git(7, &["tag", "v1"]);
    git(7, &["tag", "-am", "t", "v2", "old"]);
    git(7, &["update-ref", "refs/remotes/origin/main", "main~1"]);
    git(7, &["update-ref", "refs/remotes/origin/x", "topic/a"]);
    git(
        7,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
}

fn compare(dir: &Path, args: &[&str]) {
    let git = run("git", dir, 7, args);
    let arks = run(env!("CARGO_BIN_EXE_arks"), dir, 7, args);
    let seen = |out: &Output| {
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).trim_end().to_string(),
        )
    };
    // Git 2.43.0 ends with a signal for a ref that has no reflog.
    if git.status.code().is_some() {
        assert_eq!(seen(&arks), seen(&git), "{args:?}");
    }
}

fn git_is_missing() -> bool {
    Command::new("git").arg("--version").output().is_err()
}

/// Later versions than 2.43 differ in a few answers. What 2.43.0 says to those commands stands
/// in [`FIXED`] and is asked with every version.
fn git_is_2_43() -> bool {
    let out = Command::new("git").arg("--version").output().unwrap();
    out.stdout.starts_with(b"git version 2.43.")
}

const FOUR_ENTRIES: &str = "\
! [refs/heads/main@{0}] (AGE) commit: c3
 ! [refs/heads/main@{1}] (AGE) commit: c3
  ! [refs/heads/main@{2}] (AGE) commit: c2
   ! [refs/heads/main@{3}] (AGE) commit: c1
----
+    [refs/heads/main@{0}] c3
++   [refs/heads/main@{1}] c2
+++  [refs/heads/main@{2}] c1 and more
++++ [refs/heads/main@{3}] c0
";
const WITH_OTHERS: &str = "fatal: options '--reflog' and \
    '--all/--remotes/--independent/--merge-base' cannot be used together\n";

/// Commands with the status and the words of git 2.43.0. `AGE` stands for the age of an entry,
/// which is another one every year.
const FIXED: &[(&str, i32, &str)] = &[
    ("-g", 0, FOUR_ENTRIES),
    ("--reflog=0", 0, FOUR_ENTRIES),
    (
        "--reflog=2,1",
        0,
        "\
! [refs/heads/main@{1}] (AGE) commit: c3
 ! [refs/heads/main@{2}] (AGE) commit: c2
--
+  [refs/heads/main@{1}] c2
++ [refs/heads/main@{2}] c1 and more
",
    ),
    (
        "--reflog=2,2018-01-01",
        0,
        "\
! [refs/heads/main@{2}] (AGE) commit: c2
 ! [refs/heads/main@{3}] (AGE) commit: c1
--
+  [refs/heads/main@{2}] c1 and more
++ [refs/heads/main@{3}] c0
",
    ),
    ("--reflog=2,99", 0, "No revs to be shown.\n"),
    ("--reflog=2,2001-01-01", 0, "No revs to be shown.\n"),
    (
        "--reflog=27",
        128,
        "fatal: only 26 entries can be shown at one time.\n",
    ),
    ("--reflog=x", 129, "error: unrecognized reflog param 'x'\n"),
    ("-g -a", 128, WITH_OTHERS),
    ("-g --more=1", 128, WITH_OTHERS),
    (
        "-g --current",
        128,
        "fatal: options '--reflog' and '--current' cannot be used together\n",
    ),
    (
        "-g main old",
        128,
        "fatal: --reflog option needs one branch name\n",
    ),
    ("-g nope", 128, "fatal: no such ref nope\n"),
    (
        "--more=x",
        129,
        "error: option `more' expects a numerical value\n",
    ),
];

/// Status and words of arks, the ages of reflog entries taken out.
fn answer(dir: &Path, command: &str) -> (Option<i32>, String) {
    let mut args = vec!["show-branch"];
    args.extend(command.split_whitespace());
    let out = run(env!("CARGO_BIN_EXE_arks"), dir, 7, &args);
    let mut text = String::new();
    for line in String::from_utf8(out.stdout).unwrap().lines() {
        match (line.find("] ("), line.find(" ago) ")) {
            (Some(from), Some(to)) => {
                text.push_str(&format!("{}(AGE) {}\n", &line[..from + 2], &line[to + 6..]));
            }
            _ => text.push_str(&format!("{line}\n")),
        }
    }
    text.push_str(&String::from_utf8(out.stderr).unwrap());
    (out.status.code(), text)
}

#[test]
fn reflog_entries_and_refusals_are_those_of_git_2_43() {
    if git_is_missing() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    history(tmp.path());
    for (command, status, text) in FIXED {
        let expected = (Some(*status), text.to_string());
        assert_eq!(answer(tmp.path(), command), expected, "{command}");
    }
}

/// Reflogs and the words about a wrong number.
fn is_new_in_later_versions(command: &str) -> bool {
    command.starts_with("-g") || command.starts_with("--reflog") || command == "--more=x"
}

#[test]
fn branches_stand_side_by_side_as_in_git() {
    if git_is_missing() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    history(tmp.path());
    let all = git_is_2_43();
    for command in COMMANDS.split('|') {
        if !all && is_new_in_later_versions(command) {
            continue;
        }
        let mut args = vec!["show-branch"];
        args.extend(command.split_whitespace());
        compare(tmp.path(), &args);
    }
}

#[test]
fn a_detached_head_is_the_current_column() {
    if git_is_missing() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    history(tmp.path());
    assert!(
        run("git", tmp.path(), 7, &["checkout", "-q", "topic/b~1"])
            .status
            .success()
    );
    for args in [
        &["show-branch"][..],
        &["show-branch", "--current"],
        &["show-branch", "--current", "main"],
        &["show-branch", "HEAD", "main"],
    ] {
        compare(tmp.path(), args);
    }
    if git_is_2_43() {
        compare(tmp.path(), &["show-branch", "-g"]);
    }
}

#[test]
fn settings_choose_branches_and_colours() {
    if git_is_missing() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    history(tmp.path());
    for settings in [
        &["showBranch.default=main", "showBranch.default=old"][..],
        &["showBranch.default=--more=1", "showBranch.default=topic/*"],
        &["color.showBranch=always"],
        &["color.ui=always"],
        &["color.ui=always", "color.showBranch=false"],
        &["color.showBranch=bogus"],
    ] {
        for rest in [&[][..], &["main"], &["--no-color", "main", "old"]] {
            let mut args = Vec::new();
            for setting in settings {
                args.extend(["-c", setting]);
            }
            args.push("show-branch");
            args.extend(rest);
            compare(tmp.path(), &args);
        }
    }
}

#[test]
fn no_more_than_twenty_six_columns() {
    if git_is_missing() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    history(tmp.path());
    for n in 0..27 {
        let name = format!("many/{n:02}");
        assert!(
            run("git", tmp.path(), 7, &["branch", &name, "old"])
                .status
                .success()
        );
    }
    // The words of git 2.43.0; later versions have room for one more.
    let mut expected = String::new();
    for n in 0..26 {
        expected.push_str(&format!("{:n$}! [many/{n:02}] c1 and more\n", ""));
    }
    expected.push_str(&format!("{}\n", "-".repeat(26)));
    expected.push_str(&format!("{} [many/00] c1 and more\n", "+".repeat(26)));
    expected.push_str("warning: ignoring many/26; cannot handle more than 26 refs\n");
    assert_eq!(answer(tmp.path(), "many/*"), (Some(0), expected));
    if !git_is_2_43() {
        return;
    }
    for args in [
        &["show-branch"][..],
        &["show-branch", "--list"],
        &["show-branch", "--color=always", "many/*"],
    ] {
        compare(tmp.path(), args);
    }
}
