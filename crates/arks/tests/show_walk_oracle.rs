//! `show`, `log --no-walk` and `rev-list --no-walk` against stock git: which commits a limit,
//! a range, a filter or a path leaves. Skipped when `git` is not on PATH.

use std::path::Path;
use std::process::{Command, Output, Stdio};

const SHOW: &str = "-3 HEAD|-2 side|-0 HEAD|--max-count=-1 HEAD|-3 v1|v1 side|--no-walk -2 HEAD|\
    -2 --no-walk HEAD HEAD~1 side|--do-walk side|--skip=1 HEAD side|--skip=1 -2 HEAD|\
    main side main|main ^side|main --not side|HEAD^!|HEAD~1^!|HEAD~1^@|HEAD~1^-|HEAD~1^-2|\
    side..main|--merges HEAD HEAD~1|--no-merges HEAD~1|--grep=c1 HEAD HEAD~2|\
    --until=1500000350 HEAD side|--since=1500000450 HEAD HEAD~2|HEAD HEAD~2 -- f0|-2 HEAD -- f0|\
    --reverse -3 HEAD|--all|--branches|--tags|--exclude=side --branches|--default side|\
    --ignore-missing nope HEAD|--source HEAD side|--source HEAD~1^!|--source HEAD^! side|--name-only HEAD~1^! side HEAD~2 --no-walk -- f0|--stat -3 HEAD|\
    --oneline v1|--format=short v1|--format=full v1|--format=fuller v1|--format=raw v1|\
    --format=%s v1|--first-parent HEAD~1|-m --first-parent HEAD~1|--graph -3 HEAD|\
    --graph HEAD|HEAD:|-1 HEAD:|HEAD:f0 side";

/// What a walk leaves out.
const WALK: &str = "^HEAD~2|^HEAD ^side|--default side ^HEAD|--ignore-missing nope|\
    --not HEAD~3..side --not HEAD|--not HEAD~2...side --not HEAD|--not ..side --not HEAD|\
    ^HEAD~3..HEAD~1 HEAD|^HEAD~2...side HEAD|--branches --not HEAD~2|\
    --default nope|--default nope --no-walk|--ignore-missing --default nope|\
    --default nope --all|--default nope side|--default HEAD";

const PLAIN: &str = "HEAD HEAD~1 side|--merges HEAD HEAD~1|--grep=c1 HEAD HEAD~2 side|\
    --since=1500000450 HEAD side|--until=1500000350 HEAD HEAD~2|HEAD HEAD~2 -- f0|\
    --reverse HEAD side|-2 HEAD side|--default side|side..main";

/// Asked with `--no-walk` at the end.
const RANGES: &str = "HEAD~2..HEAD|HEAD~2..HEAD HEAD~3|HEAD~3 HEAD~2..HEAD|HEAD ^HEAD~1|\
    ^HEAD~1 HEAD|HEAD ^HEAD~1 HEAD~2 HEAD~3|HEAD ^HEAD~1 HEAD~3|HEAD~3 ^HEAD~1 HEAD|HEAD ^HEAD|\
    ^HEAD~1 HEAD~2 ^HEAD~2 HEAD~3|^HEAD~1 HEAD~3 ^HEAD~2|HEAD^!|HEAD~1^!|HEAD~2 HEAD^!|\
    HEAD~1 HEAD~2 HEAD^!|HEAD~1^! side|HEAD^-|HEAD~1^-2 HEAD~2|HEAD~2...side|side...HEAD~2 HEAD~3|HEAD~4 HEAD~3...HEAD~2|HEAD HEAD~2 ^HEAD~1 HEAD~3|\
    ^HEAD~1|^HEAD~1 ^side|--branches --not HEAD~1|--all ^HEAD~3|--not HEAD~3..HEAD~1 --not HEAD|\
    --not HEAD~2...side --not HEAD|^HEAD~3..HEAD~1 HEAD|^HEAD^! HEAD|v1 ^v1 side|^v1 HEAD side|\
    -1 HEAD~2..HEAD|-2 HEAD~2..HEAD side|-3 HEAD~2..HEAD side|--skip=1 HEAD ^HEAD~2 HEAD~1|\
    --reverse HEAD~2..HEAD|--reverse HEAD ^HEAD~2|--reverse HEAD~3 ^HEAD~2 HEAD|\
    --reverse --skip=2 HEAD HEAD~1 side|--reverse --merges HEAD side HEAD~1 HEAD~2|\
    --reverse -0 HEAD side|--ignore-missing nope|HEAD~2..HEAD side -- g|\
    HEAD~1 side HEAD^! HEAD~2 -- f0|HEAD~2 HEAD ^HEAD~3 -- g|HEAD ^side HEAD~3 -- g|\
    --reverse HEAD~2 HEAD ^HEAD~3 -- g";

/// The arguments and what standard input gives.
const INPUT: &[(&str, &str)] = &[
    ("", "side\n"),
    ("HEAD", "side\nHEAD~2\n"),
    ("", ""),
    ("", "\n"),
    ("", "HEAD\n\n^HEAD~2\n"),
    ("", "HEAD~2..HEAD\n"),
    ("", "^HEAD~2\nHEAD\n"),
    ("--no-walk", "HEAD~2..HEAD\n"),
    ("--not HEAD~2", "HEAD\n"),
    ("HEAD", "--not\nHEAD~2\n"),
    ("--not HEAD~2", "--not\nside\n--not\nHEAD\n"),
    ("", "HEAD\nHEAD~2\n--\nf0\n"),
    ("-- g", "HEAD\nside\n--\nf0\n"),
    ("", "HEAD\n--\n\n"),
    ("", "--branches\n"),
    ("", "--exclude=refs/heads/main\n--all\n"),
    ("HEAD~2", "--no-walk=unsorted\nside\nHEAD\n"),
    ("", "--do-walk\n"),
    ("", "--end-of-options\nHEAD\n"),
    ("", "--end-of-options\n--all\n"),
    ("", "--glob\n"),
    ("", "--no-walk=x\n"),
    ("", "-1\n"),
    ("", "--first-parent\n"),
    ("", "--stdin\n"),
    ("", "nope\n"),
    ("", "HEAD..nope\n"),
    ("", "nope\nside\n"),
    ("--ignore-missing", "side\n"),
    ("--stdin", "side\n"),
];

fn run(program: &str, dir: &Path, time: usize, args: &[&str]) -> Output {
    let input = dir.join(".git/input");
    let input = std::fs::File::open(input).map_or(Stdio::null(), Stdio::from);
    let date = format!("{} +0000", 1_500_000_000 + time * 100);
    Command::new(program)
        .args(args)
        .stdin(input)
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

/// Three commits, two on `side` beside them, their merge, one more commit and a tag.
fn history(dir: &Path) {
    let git = |time: usize, args: &[&str]| {
        let out = run("git", dir, time, args);
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(0, &["init", "-q", "-b", "main"]);
    let commit = |time: usize, file: &str, message: &str| {
        std::fs::write(dir.join(file), format!("{message}\n")).unwrap();
        git(time, &["add", file]);
        git(time, &["commit", "-qm", message]);
    };
    commit(0, "f0", "c0");
    commit(1, "f1", "c1");
    git(1, &["checkout", "-qb", "side"]);
    commit(2, "g", "s0");
    commit(3, "g", "s1");
    git(3, &["checkout", "-q", "main"]);
    commit(4, "f0", "c2");
    git(5, &["merge", "-q", "--no-ff", "-m", "merged", "side"]);
    commit(6, "f1", "top");
    git(7, &["tag", "-am", "a tag", "v1"]);
}

#[test]
fn the_same_commits_are_shown() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    history(dir);
    let mut questions: Vec<String> = SHOW.split('|').map(|args| format!("show {args}")).collect();
    for command in ["log --oneline", "rev-list"] {
        let ask = |args: &str| format!("{command} --no-walk {args}");
        questions.extend(PLAIN.split('|').map(ask));
    }
    for command in ["show -s --oneline", "log --oneline", "rev-list"] {
        questions.extend(WALK.split('|').map(|args| format!("{command} {args}")));
        questions.extend(RANGES.split('|').map(|args| match args.split_once(" -- ") {
            Some((args, paths)) => format!("{command} {args} --no-walk -- {paths}"),
            None => format!("{command} {args} --no-walk"),
        }));
    }
    let wrong = differences(dir, &questions);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn standard_input_gives_the_same_arguments() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    history(dir);
    let mut wrong = Vec::new();
    for (args, input) in INPUT {
        std::fs::write(dir.join(".git/input"), input).unwrap();
        let commands = ["show -s --oneline", "log --oneline", "rev-list"];
        let questions = commands.map(|command| format!("{command} --stdin {args}"));
        let found = differences(dir, &questions);
        wrong.extend(found.iter().map(|text| format!("{input:?} {text}")));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_default_that_is_not_there_is_an_error() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let made = run("git", dir, 0, &["init", "-q", "-b", "main"]);
    assert!(made.status.success(), "{made:?}");
    let mut questions = vec!["log".to_string()];
    for command in ["show", "log", "rev-list"] {
        for args in ["--default HEAD", "--default nope", "--default nope --all"] {
            questions.push(format!("{command} {args}"));
        }
    }
    let messages = |program: &str, question: &String| {
        let args: Vec<&str> = question.split_whitespace().collect();
        let out = run(program, dir, 0, &args);
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    for question in &questions {
        let [git, arks] = ["git", env!("CARGO_BIN_EXE_arks")].map(|p| messages(p, question));
        assert_eq!(git, arks, "{question}");
    }
}

/// The questions that git and arks answer differently, with both answers.
fn differences(dir: &Path, questions: &[String]) -> Vec<String> {
    let mut wrong = Vec::new();
    for question in questions {
        let args: Vec<&str> = question.split_whitespace().collect();
        let git = run("git", dir, 8, &args);
        let arks = run(env!("CARGO_BIN_EXE_arks"), dir, 8, &args);
        if (git.status.code(), &git.stdout) != (arks.status.code(), &arks.stdout) {
            wrong.push(format!("{question}\n git {git:?}\narks {arks:?}"));
        }
    }
    wrong
}
