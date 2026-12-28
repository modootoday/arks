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
    let text = text.split("When you have resolved this").next().unwrap();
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

/// The commands of `am` on the rebase. `--skip` and `--continue` make the commits that are left
/// and leave the end to `rebase`: no commit is missing from the branch, which has not moved.
#[test]
fn am_goes_on_with_the_rebase_as_git_does() {
    let Some(outer) = repository() else { return };
    let ways: [&[&str]; 14] = [
        &["am --abort"],
        &["am --quit"],
        &["am --show-current-patch"],
        &["am --show-current-patch=diff", "am --abort"],
        &["am --continue", "am --skip"],
        &["am --skip", "am --abort"],
        &["am --skip", "am --quit"],
        &["am --skip", "rebase --skip"],
        &["am --skip", "solve", "rebase --continue"],
        &["solve", "am --resolved", "am --skip", "rebase --abort"],
        &["solve", "am --continue", "am --skip", "am --abort"],
        &[
            "am --skip",
            "am --skip",
            "rebase --continue",
            "rebase --quit",
        ],
        &["solve", "edit", "am --continue", "am --skip"],
        &["edit", "am --skip", "rebase --abort"],
    ];
    for options in [&[][..], &["--autostash"], &["--quiet"]] {
        for way in ways {
            let answer = |first: &str, program: &str| {
                let dir = stopped(outer.path(), first, options);
                let mut answers = Vec::new();
                for step in way {
                    match *step {
                        "solve" => solve_as(&dir, &format!("solved {}\n", answers.len())),
                        "edit" => fs::write(dir.join("kept"), "not staged\n").unwrap(),
                        _ => {
                            let args: Vec<&str> = step.split(' ').collect();
                            let (code, text) = run(program, &dir, &args, "A");
                            let kept = fs::read_to_string(dir.join("kept")).unwrap();
                            let log = git(&dir, &["log", "-g", "--format=%gs", "HEAD"]);
                            answers.push((code, text, state(&dir), kept, log));
                        }
                    }
                }
                answers
            };
            let of_git = answer("git", "git");
            for (first, program) in [("git", ARKS), (ARKS, ARKS), (ARKS, "git")] {
                let what = format!("{options:?} {way:?}, stopped by {first}, then {program}");
                assert_eq!(answer(first, program), of_git, "{what}");
            }
        }
    }
}

/// A directory that lacks `next` or `last` is no session for `am`, and only `--abort` and
/// `--quit` take it away. A lock on the index changes nothing.
#[test]
fn am_on_a_damaged_or_locked_rebase() {
    let Some(outer) = repository() else { return };
    for damage in ["next", "last", "lock"] {
        for action in ["--continue", "--skip", "--abort", "--quit"] {
            let answer = |first: &str, program: &str| {
                let dir = stopped(outer.path(), first, &[]);
                match damage {
                    "lock" => fs::write(dir.join(".git/index.lock"), "").unwrap(),
                    name => fs::remove_file(dir.join(".git/rebase-apply").join(name)).unwrap(),
                }
                let (code, _) = run(program, &dir, &["am", action], "A");
                let _ = fs::remove_file(dir.join(".git/index.lock"));
                (code, state(&dir))
            };
            let of_git = answer("git", "git");
            for first in ["git", ARKS] {
                assert_eq!(answer(first, ARKS), of_git, "{damage} {action} {first}");
            }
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

/// Stopped at a commit of `rebase --apply`, or at a mail of `am`.
fn stopped_in(outer: &Path, is_rebase: bool) -> std::path::PathBuf {
    if is_rebase {
        return stopped(outer, "git", &[]);
    }
    let start = outer.join("start");
    let mail = |args: &[&str]| git(&start, &[&["format-patch", "--stdout"], args].concat());
    let mails = [mail(&["-1", "topic~4"]), mail(&["-2", "topic"])];
    fs::write(outer.join("mails"), mails.concat()).unwrap();
    let dir = outer.join("mail");
    let _ = fs::remove_dir_all(&dir);
    copy(&start, &dir);
    git(&dir, &["checkout", "-q", "main"]);
    assert_ne!(run("git", &dir, &["am", "../mails"], "A").0, Some(0));
    dir
}

/// Only the time of a file has changed, for example in a copy of the repository.
#[test]
fn a_file_with_another_time_is_not_an_edit() {
    let Some(outer) = repository() else { return };
    for is_rebase in [true, false] {
        for action in ["--abort", "--skip"] {
            let answer = |program: &str| {
                let dir = stopped_in(outer.path(), is_rebase);
                for name in ["one", "kept"] {
                    let file = fs::File::options().append(true).open(dir.join(name));
                    let age = std::time::Duration::from_secs(1_600_000_000);
                    let time = std::time::UNIX_EPOCH + age;
                    file.unwrap().set_modified(time).unwrap();
                }
                let (code, _) = run(program, &dir, &["am", action], "A");
                (code, state(&dir))
            };
            assert_eq!(answer(ARKS), answer("git"), "{is_rebase} {action}");
        }
    }
}

/// `--abort` is done when the files are back: a reflog that cannot be written does not stop it.
#[test]
fn am_abort_does_not_need_the_reflog() {
    let Some(outer) = repository() else { return };
    for is_rebase in [true, false] {
        let answer = |program: &str| {
            let dir = stopped_in(outer.path(), is_rebase);
            let log = dir.join(".git/logs/HEAD");
            fs::remove_file(&log).unwrap();
            fs::create_dir_all(log.join("in the way")).unwrap();
            let (code, _) = run(program, &dir, &["am", "--abort"], "A");
            (code, state(&dir))
        };
        assert_eq!(answer(ARKS), answer("git"), "{is_rebase}");
    }
}

/// Without a committer nothing changes: the conflict is not given up for a commit that cannot
/// be made.
#[test]
fn am_goes_on_only_with_a_committer() {
    let Some(outer) = repository() else { return };
    for action in ["--skip", "--continue"] {
        let dir = stopped_in(outer.path(), true);
        let before = state(&dir);
        let out = Command::new(ARKS)
            .args(["am", action])
            .current_dir(&dir)
            .env("ARKS_PERSONALITY", "git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", outer.path().join("none"))
            .env_remove("GIT_COMMITTER_NAME")
            .env_remove("GIT_COMMITTER_EMAIL")
            .env_remove("EMAIL")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(128), "{action}");
        assert_eq!(state(&dir), before, "{action}");
    }
}

/// Also when no branch is rebased, `--abort` writes a line for `HEAD`, unless it is there already.
#[test]
fn an_abort_on_a_detached_head_is_in_the_reflog() {
    let Some(outer) = repository() else { return };
    for backend in ["--apply", "--merge"] {
        for is_back in [false, true] {
            let answer = |program: &str| {
                let dir = outer.path().join("detached");
                let _ = fs::remove_dir_all(&dir);
                copy(&outer.path().join("start"), &dir);
                git(&dir, &["checkout", "-q", "--detach"]);
                let start = ["rebase", backend, "main"];
                assert_eq!(run(program, &dir, &start, "A").0, Some(1));
                if is_back {
                    git(&dir, &["reset", "-q", "--hard", "ORIG_HEAD"]);
                }
                assert_eq!(run(program, &dir, &["rebase", "--abort"], "A").0, Some(0));
                let log = git(&dir, &["log", "-g", "--format=%H %gs", "HEAD"]);
                log.lines().take(2).map(str::to_owned).collect::<Vec<_>>()
            };
            assert_eq!(answer(ARKS), answer("git"), "{backend} {is_back}");
        }
    }
}
