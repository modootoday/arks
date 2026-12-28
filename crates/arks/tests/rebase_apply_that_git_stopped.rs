//! `rebase --continue` and `--skip` on a `rebase --apply` that git has stopped, and git on one that
//! arks has stopped, compared with git alone: the commits that are left are made, or the rebase
//! waits (#1931).
//! Cite: <https://git-scm.com/docs/git-rebase>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Exit code and standard output. `author` is the author of what `git commit` makes.
fn run(program: &str, dir: &Path, args: &[&str], author: &str) -> (Option<i32>, String) {
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/stock-git.config");
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", author)
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 -0130")
        .env("GIT_COMMITTER_NAME", "C")
        .env("GIT_COMMITTER_EMAIL", "c@example.com")
        .env("GIT_COMMITTER_DATE", "1700000500 +0200")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    // git 2.56 has the hints elsewhere.
    let text = text.split("Resolve all conflicts manually").next().unwrap();
    (out.status.code(), text.to_owned())
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args, "A");
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

/// `topic` has five commits; the second and the fourth clash with `main`. `None` without git.
fn repository() -> Option<TempDir> {
    Command::new("git").arg("--version").output().ok()?;
    let outer = TempDir::new().unwrap();
    let dir = outer.path().join("start");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "core.autocrlf", "false"]);
    let commit = |file: &str, text: &str, message: &str, author: &str| {
        fs::write(dir.join(file), text).unwrap();
        git(&dir, &["add", file]);
        let args = ["commit", "-q", "--cleanup=verbatim", "-m", message];
        assert_eq!(run("git", &dir, &args, author).0, Some(0));
    };
    commit("kept", "kept\n", "first", "A");
    commit("f", "0\n", "base", "A");
    git(&dir, &["checkout", "-q", "-b", "topic"]);
    commit("one", "1\n", "one", "A");
    // A mail would cut this message short.
    let message = "two\n\nbody\n---\nmore\n\n\nFrom: X <x@example.com>  \n";
    commit("f", "two\n", message, "Zo\u{eb} O'B! x");
    commit("three", "3\n", "three\nin two lines", "Zo\u{eb} O'B");
    commit("f", "four\n", "four", "A");
    commit("five", "5\n", "five", "A");
    git(&dir, &["checkout", "-q", "main"]);
    commit("f", "main\n", "main", "A");
    git(&dir, &["checkout", "-q", "topic"]);
    Some(outer)
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copy(&entry.path(), &to),
            false => drop(fs::copy(entry.path(), to).unwrap()),
        }
    }
}

/// Branches and `HEAD` with their commits, the stash, the files, and whether the rebase waits.
fn state(dir: &Path) -> [String; 6] {
    let of_git = |args: &[&str]| run("git", dir, args, "A").1;
    let log = "--format=%H %an %ad %cd %B";
    let is_waiting = dir.join(".git/rebase-apply").exists();
    [
        of_git(&["symbolic-ref", "-q", "HEAD"]) + &of_git(&["log", "--date=raw", log, "HEAD"]),
        of_git(&["for-each-ref"]),
        of_git(&["stash", "list", "--format=%gs"]),
        of_git(&["status", "--porcelain"]),
        fs::read_to_string(dir.join("f")).unwrap(),
        format!("waiting: {is_waiting}"),
    ]
}

fn solve(dir: &Path) {
    solve_as(dir, "solved\n");
}

fn solve_as(dir: &Path, text: &str) {
    fs::write(dir.join("f"), text).unwrap();
    git(dir, &["add", "f"]);
}

fn put_aside(dir: &Path) {
    solve(dir);
    git(dir, &["reset", "-q", "--hard"]);
}

type Answer = (Option<i32>, String, [String; 6]);

/// `first` begins the rebase in a new copy and stops at the second commit.
fn stopped(outer: &Path, first: &str, options: &[&str]) -> std::path::PathBuf {
    let dir = outer.join("work");
    let _ = fs::remove_dir_all(&dir);
    copy(&outer.join("start"), &dir);
    if options.contains(&"--autostash") {
        fs::write(dir.join("kept"), "edited\n").unwrap();
    }
    let args = [&["rebase", "--apply"], options, &["main"]].concat();
    assert_eq!(run(first, &dir, &args, "A").0, Some(1), "{args:?}");
    dir
}

/// What the programs answer to these actions, each after the conflict is solved. Each solution
/// is another one: with the same again there would be nothing to commit.
fn answers(dir: &Path, actions: &[(&str, &str)]) -> Vec<Answer> {
    let answer = |(program, action): &(&str, &str)| {
        if dir.join(".git/rebase-apply").exists() {
            let before = fs::read_to_string(dir.join("f")).unwrap();
            solve_as(dir, &format!("solved\n{before}"));
        }
        let (code, text) = run(program, dir, &["rebase", action], "A");
        (code, text, state(dir))
    };
    actions.iter().map(answer).collect()
}

#[test]
fn the_commits_that_are_left_are_made() {
    let Some(outer) = repository() else { return };
    let all: [&[&str]; 4] = [&[], &["--autostash"], &["--signoff"], &["-q"]];
    for options in all {
        for [first, second] in [
            ["--skip", "--skip"],
            ["--skip", "--continue"],
            ["--continue", "--skip"],
            ["--continue", "--continue"],
            ["--continue", "--abort"],
        ] {
            let answer = |program| {
                let dir = stopped(outer.path(), "git", options);
                answers(&dir, &[(program, first), (program, second)])
            };
            let of_git = answer("git");
            assert_eq!(of_git[1].0, Some(0));
            assert_eq!(answer(ARKS), of_git, "{options:?} {first} {second}");
        }
    }
}

#[test]
fn without_a_solution_the_rebase_waits() {
    let Some(outer) = repository() else { return };
    let nothing: fn(&Path) = |_| {};
    let with_an_edit: fn(&Path) = |dir| {
        put_aside(dir);
        fs::write(dir.join("kept"), "edited\n").unwrap();
    };
    let with_a_new_file: fn(&Path) = |dir| {
        put_aside(dir);
        fs::write(dir.join("new"), "new\n").unwrap();
    };
    let committed: fn(&Path) = |dir| {
        solve(dir);
        git(dir, &["commit", "-qm", "own"]);
    };
    for (what, between) in [
        ("nothing", nothing),
        ("put aside", put_aside),
        ("an edit", with_an_edit),
        ("a new file", with_a_new_file),
        ("a commit", committed),
    ] {
        let answer = |program| {
            let dir = stopped(outer.path(), "git", &[]);
            between(&dir);
            let (code, text) = run(program, &dir, &["rebase", "--continue"], "A");
            (code, text, state(&dir))
        };
        let of_git = answer("git");
        assert_eq!(of_git.0, Some(1), "{what}");
        assert_eq!(answer(ARKS), of_git, "{what}");
        // git can still go on where arks has only refused.
        let dir = outer.path().join("work");
        git(&dir, &["reset", "-q", "--hard"]);
        assert_eq!(run("git", &dir, &["rebase", "--skip"], "A").0, Some(1));
        let log = git(&dir, &["log", "-1", "--format=%s"]);
        assert_eq!(log, "three in two lines\n", "{what}");
    }
}

/// Where git refuses arks refuses, and where git goes on arks goes on.
#[test]
fn a_damaged_state_is_answered_as_by_git() {
    let Some(outer) = repository() else { return };
    let gone = "From 1234567890123456789012345678901234567890 Mon Sep 17 00:00:00 2001\n";
    for (name, text) in [
        ("next", None),
        ("last", None),
        ("author-script", None),
        ("final-commit", None),
        ("0003", None),
        ("next", Some("5\n")),
        ("next", Some("9\n")),
        ("next", Some("x\n")),
        ("0003", Some("text\n")),
        ("0003", Some(gone)),
    ] {
        let is_no_mail = name == "0003" && text.is_some();
        for actions in [["--continue", "--skip"], ["--skip", "--continue"]] {
            let answer = |program| {
                let dir = stopped(outer.path(), "git", &[]);
                let file = dir.join(".git/rebase-apply").join(name);
                match text {
                    Some(text) => fs::write(file, text).unwrap(),
                    None => fs::remove_file(file).unwrap(),
                }
                solve(&dir);
                let mut answers = Vec::new();
                for action in actions {
                    // git crashes at a second `--skip` where it could not read a mail.
                    let is_crash = is_no_mail && answers.len() == 1 && action == "--skip";
                    if dir.join(".git/rebase-apply").exists() && !is_crash {
                        let (code, text) = run(program, &dir, &["rebase", action], "A");
                        answers.push((code, text, state(&dir)));
                    }
                }
                answers
            };
            assert_eq!(answer(ARKS), answer("git"), "{name} {text:?} {actions:?}");
        }
    }
}

/// Its mails are not those of an `am`, which would end the rebase without the commits.
#[test]
fn am_leaves_the_rebase_as_it_is() {
    let Some(outer) = repository() else { return };
    for first in ["git", ARKS] {
        let dir = stopped(outer.path(), first, &[]);
        let before = state(&dir);
        for action in ["--abort", "--quit", "--skip", "--continue"] {
            assert_eq!(run(ARKS, &dir, &["am", action], "A").0, Some(128));
            assert_eq!(state(&dir), before, "{first} {action}");
        }
        for (action, code) in [("--skip", 1), ("--abort", 0)] {
            assert_eq!(run(ARKS, &dir, &["rebase", action], "A").0, Some(code));
        }
    }
}

/// arks stops and git goes on, also when they take turns.
#[test]
fn git_goes_on_where_arks_has_stopped() {
    let Some(outer) = repository() else { return };
    let all: [&[&str]; 3] = [&[], &["--autostash"], &["--signoff"]];
    for options in all {
        for [first, second] in [
            ["--skip", "--continue"],
            ["--continue", "--skip"],
            ["--continue", "--abort"],
            ["--abort", "--abort"],
        ] {
            let answer = |[begins, next, last]: [&str; 3]| {
                let dir = stopped(outer.path(), begins, options);
                let status = git(&dir, &["status"]);
                let mut answers = answers(&dir, &[(next, first)]);
                if dir.join(".git/rebase-apply").exists() {
                    answers.extend(self::answers(&dir, &[(last, second)]));
                }
                (status, answers)
            };
            let of_git = answer(["git", "git", "git"]);
            for programs in [
                [ARKS, "git", "git"],
                [ARKS, "git", ARKS],
                [ARKS, ARKS, "git"],
                ["git", ARKS, "git"],
            ] {
                let what = format!("{options:?} {first} {second} {programs:?}");
                assert_eq!(answer(programs), of_git, "{what}");
            }
        }
    }
}

/// Stops at an empty commit and at a conflict, both left out: `post-rewrite` is told the same
/// whichever program stopped and went on.
#[cfg(unix)]
#[test]
fn both_take_turns_after_an_empty_commit() {
    use std::os::unix::fs::PermissionsExt;
    let Some(outer) = repository() else { return };
    let start = outer.path().join("start");
    git(&start, &["checkout", "-q", "-b", "empty", "topic~4"]);
    git(&start, &["commit", "-q", "--allow-empty", "-m", "empty"]);
    git(&start, &["cherry-pick", "topic~3", "topic"]);
    let hook = start.join(".git/hooks/post-rewrite");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\ncat >.git/told\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let answer = |[first, second, third]: [&str; 3]| {
        let dir = stopped(outer.path(), first, &[]);
        let at_empty = state(&dir);
        let codes = [second, third].map(|by| run(by, &dir, &["rebase", "--skip"], "A").0);
        let told = fs::read_to_string(dir.join(".git/told")).unwrap();
        (at_empty, codes, told, state(&dir))
    };
    let of_git = answer(["git"; 3]);
    assert_eq!(of_git.1, [Some(1), Some(0)]);
    for programs in [
        [ARKS, ARKS, ARKS],
        ["git", ARKS, ARKS],
        [ARKS, "git", ARKS],
        [ARKS, ARKS, "git"],
        ["git", "git", ARKS],
        [ARKS, "git", "git"],
    ] {
        assert_eq!(answer(programs), of_git, "{programs:?}");
    }
}

/// The releases before left only the list of arks.
#[test]
fn a_rebase_that_an_earlier_arks_has_stopped_is_finished() {
    let Some(outer) = repository() else { return };
    let actions = |program| [(program, "--continue"), (program, "--skip")];
    let of_git = answers(&stopped(outer.path(), "git", &[]), &actions("git"));
    let dir = stopped(outer.path(), ARKS, &[]);
    let state = dir.join(".git/rebase-apply");
    fs::rename(state.join("original-commit"), state.join("stopped-sha")).unwrap();
    let list = fs::read_to_string(state.join("git-rebase-todo")).unwrap();
    let list: String = list.split_inclusive('\n').skip(2).collect();
    fs::write(state.join("git-rebase-todo"), list).unwrap();
    for name in ["next", "last", "author-script", "final-commit", "0001"] {
        let _ = fs::remove_file(state.join(name));
    }
    assert_eq!(answers(&dir, &actions(ARKS)), of_git);
}

/// `git am` ends a rebase of the apply backend as well.
#[test]
fn git_am_ends_what_arks_has_stopped() {
    let Some(outer) = repository() else { return };
    for action in ["--continue", "--skip", "--abort", "--quit"] {
        let answer = |begins| {
            let dir = stopped(outer.path(), begins, &[]);
            solve(&dir);
            let (code, text) = run("git", &dir, &["am", action], "A");
            (code, text, state(&dir))
        };
        assert_eq!(answer(ARKS), answer("git"), "{action}");
    }
}

/// arks was killed after it had taken the next commit from its list, and before it made it.
#[test]
fn a_step_that_was_cut_off_is_made() {
    let Some(outer) = repository() else { return };
    let dir = stopped(outer.path(), "git", &[]);
    put_aside(&dir);
    let (code, text) = run("git", &dir, &["rebase", "--skip"], "A");
    let of_git = (code, text, state(&dir));

    let dir = stopped(outer.path(), ARKS, &[]);
    put_aside(&dir);
    let at = dir.join(".git/rebase-apply");
    let list = fs::read_to_string(at.join("git-rebase-todo")).unwrap();
    let steps: Vec<&str> = list.split_inclusive('\n').skip(2).collect();
    let done = fs::read_to_string(at.join("done")).unwrap();
    fs::write(at.join("done"), done + steps[0]).unwrap();
    fs::write(at.join("git-rebase-todo"), steps[1..].concat()).unwrap();
    for name in ["next", "author-script", "original-commit"] {
        let _ = fs::remove_file(at.join(name));
    }
    let (code, text) = run(ARKS, &dir, &["rebase", "--continue"], "A");
    assert_eq!((code, text, state(&dir)), of_git);
}
