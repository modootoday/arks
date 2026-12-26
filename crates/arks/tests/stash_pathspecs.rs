//! What `stash push [--] <pathspec>...` stashes: git-stash(1) and gitglossary(7) "pathspec".
//! Each case runs in a new repository, and with stock git as well where it is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const VARIABLES: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// `args` can begin with variables, for example `GIT_LITERAL_PATHSPECS=1`.
fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in VARIABLES {
        cmd.env_remove(name);
    }
    let variables = args.iter().map_while(|arg| arg.split_once('='));
    let count = variables.clone().count();
    cmd.envs(variables)
        .args(&args[count..])
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Pathspec Tester")
        .env("GIT_AUTHOR_EMAIL", "pathspec@example.com")
        .env("GIT_COMMITTER_NAME", "Pathspec Tester")
        .env("GIT_COMMITTER_EMAIL", "pathspec@example.com")
        .output()
        .expect("spawn")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `a.txt`, `b.txt`, `d/a.txt` and `d/c` are edited, `k` is staged for deletion, and `u.txt`
/// and `n/w` are untracked.
fn repository(root: &Path) {
    fs::create_dir_all(root.join("d")).unwrap();
    fs::create_dir_all(root.join("n")).unwrap();
    ok(root, &["init", "-q", "-b", "main", "."]);
    for name in ["a.txt", "b.txt", "d/a.txt", "d/c", "k"] {
        fs::write(root.join(name), "one\n").unwrap();
    }
    ok(root, &["add", "."]);
    ok(root, &["commit", "-q", "-m", "one"]);
    for name in ["a.txt", "b.txt", "d/a.txt", "d/c"] {
        fs::write(root.join(name), "edited by hand\n").unwrap();
    }
    ok(root, &["rm", "-q", "k"]);
    fs::write(root.join("u.txt"), "new\n").unwrap();
    fs::write(root.join("n/w"), "new\n").unwrap();
}

/// What a run leaves: the changed paths that are gone from the work tree and the index, those
/// that the entry records, and the message of a refusal.
#[derive(Debug, PartialEq)]
struct Left {
    taken_out: String,
    recorded: String,
    message: String,
}

type Setup = fn(&Path);

fn push_by(program: &str, setup: Setup, dir: &str, args: &[&str]) -> Left {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    setup(&root);
    let changed = |root: &Path| -> Vec<String> {
        let text = ok(root, &["status", "--porcelain", "-uall"]);
        text.lines().map(|line| line[3..].to_string()).collect()
    };
    let before = changed(&root);
    let out = run(program, &root.join(dir), args);
    let after = changed(&root);
    let mut taken_out: Vec<String> = before.into_iter().filter(|p| !after.contains(p)).collect();
    let stashed = root.join(".git/refs/stash").exists();
    let mut recorded: Vec<String> = Vec::new();
    let mut staged = String::new();
    if stashed {
        staged = ok(&root, &["diff", "--name-only", "stash^", "stash^2"]);
        let text = ok(&root, &["diff", "--name-only", "stash^", "stash"]);
        recorded.extend(text.lines().map(str::to_string));
        let parents = ok(&root, &["rev-list", "--parents", "-n", "1", "stash"]);
        if parents.split_whitespace().count() == 4 {
            let text = ok(&root, &["ls-tree", "-r", "--name-only", "stash^3"]);
            recorded.extend(text.lines().map(str::to_string));
        }
    }
    recorded.sort();
    recorded.dedup();
    taken_out.sort();
    taken_out.dedup();
    let err = String::from_utf8_lossy(&out.stderr);
    let message = if out.status.success() {
        String::new()
    } else {
        // git 2.43.0 ends with 1 for some refusals, 2.56.1 with 128.
        let status = out.status.code();
        assert!(
            status == Some(128) || program != ARKS,
            "{args:?}: {status:?} {err}"
        );
        let top = root.canonicalize().unwrap().display().to_string();
        // Both write `C:/r` on Windows, where this is `\\?\C:\r`.
        let top = match top.strip_prefix(r"\\?\") {
            Some(top) => top.replace('\\', "/"),
            None => top,
        };
        let err = err.trim_end().replace(&top, "<top>");
        err.replace("prefix:", "").replace(":(,", ":(")
    };
    let literal = args
        .iter()
        .any(|arg| arg.to_lowercase().contains("literal"));
    if !literal || dir.is_empty() {
        let held = |path: &&String| recorded.contains(path) || staged.lines().any(|p| p == *path);
        let lost: Vec<_> = taken_out.iter().filter(|path| !held(path)).collect();
        assert!(
            lost.is_empty(),
            "{program} {args:?}: no entry holds {lost:?}"
        );
    }
    Left {
        taken_out: taken_out.join(" "),
        recorded: recorded.join(" "),
        message,
    }
}

fn push_in(dir: &str, args: &[&str]) -> Left {
    push_after(|_| {}, dir, args)
}

fn push_after(setup: Setup, dir: &str, args: &[&str]) -> Left {
    let arks = push_by(ARKS, setup, dir, args);
    if Command::new("git").arg("--version").output().is_ok() {
        assert_eq!(arks, push_by("git", setup, dir, args), "git: {args:?}");
    }
    arks
}

/// The paths are recorded and taken out, and the run ends with 0. An entry records the whole
/// index, so the staged deletion of `k` is in each one, also where `k` stays as it is.
fn takes(args: &[&str], paths: &str) {
    let left = push_in("", args);
    assert_eq!(left.message, "", "{args:?}");
    assert_eq!(left.taken_out, paths, "{args:?}");
    let mut recorded: Vec<&str> = left.recorded.split_whitespace().collect();
    assert_eq!(recorded.contains(&"k"), !paths.is_empty(), "{args:?}");
    recorded.retain(|path| *path != "k" || paths.split(' ').any(|p| p == "k"));
    assert_eq!(recorded.join(" "), paths, "{args:?}");
}

/// Nothing is recorded, and nothing changes.
fn refuses(dir: &str, args: &[&str], name: &str) {
    let message = format!(
        "error: pathspec '{name}' did not match any file(s) known to git\nDid you forget to 'git add'?"
    );
    let left = push_in(dir, args);
    assert_eq!(left.message, message, "{args:?}");
    assert_eq!(
        (left.taken_out, left.recorded),
        Default::default(),
        "{args:?}"
    );
}

#[test]
fn a_pattern_for_directories_takes_no_file() {
    refuses("", &["stash", "push", "--", "*/"], ":(0)*/");
    refuses("", &["stash", "push", "--", "a.txt/"], ":(0)a.txt/");
    refuses("", &["stash", "push", "--", "a.txt", "*/"], ":(0)*/");
    takes(&["stash", "push", "-u", "--", "*/"], "");
}

#[test]
fn an_argument_has_to_match_the_index() {
    refuses("", &["stash", "push", "--", "nope"], ":(0)nope");
    refuses("", &["stash", "push", "--", "a.txt", "nope"], ":(0)nope");
    refuses("", &["stash", "push", "--", "u.txt"], ":(0)u.txt");
    // It is staged for deletion, so the index does not have it.
    refuses("", &["stash", "push", "--", "k"], ":(0)k");
    refuses("d", &["stash", "push", "--", "b.txt"], ":(2)d/b.txt");
    refuses("d", &["stash", "push", "--", "../x"], ":(0)x");
    refuses("d", &["stash", "push", "--", ":/x"], ":(top,0)x");
    refuses("d", &["stash", "push", "--", ":(icase)x"], ":(icase,2)d/x");
}

#[test]
fn patterns_and_magic_select_as_in_git() {
    takes(&["stash", "push", "--", "a.txt"], "a.txt");
    takes(&["stash", "push", "--", "d"], "d/a.txt d/c");
    takes(&["stash", "push", "--", "d/"], "d/a.txt d/c");
    takes(&["stash", "push", "--", "*.txt"], "a.txt b.txt d/a.txt");
    takes(&["stash", "push", "--", ":(glob)*.txt"], "a.txt b.txt");
    takes(&["stash", "push", "--", ":(icase)B.TXT"], "b.txt");
    takes(&["stash", "push", "--", ".", ":!d"], "a.txt b.txt k");
    takes(&["stash", "push", "--", ":!*.txt"], "d/c k");
    takes(
        &["stash", "push", "-u", "--", "u.txt", "b.txt"],
        "b.txt u.txt",
    );
    takes(&["stash", "push", "-u", "--", "n"], "n/w");
}

#[test]
fn the_global_options_hold() {
    takes(
        &["--glob-pathspecs", "stash", "push", "--", "*.txt"],
        "a.txt b.txt",
    );
    takes(
        &["--icase-pathspecs", "stash", "push", "--", "B.TXT"],
        "b.txt",
    );
    let literal = ["--literal-pathspecs", "stash", "push", "--", "*.txt"];
    refuses("", &literal, "*.txt");
}

/// Below the top git records `d/a.txt`, and takes the edit of `a.txt` out of the work tree.
#[test]
fn a_literal_argument_is_read_again_at_the_top() {
    let push = |options: &[&str], path| {
        let mut args = vec!["--literal-pathspecs", "stash", "push"];
        args.extend(options);
        args.extend(["--", path]);
        let left = push_in("d", &args);
        (left.taken_out, left.recorded, left.message)
    };
    let row = |taken_out: &str, recorded: &str, message: &str| {
        (taken_out.into(), recorded.into(), message.into())
    };
    assert_eq!(push(&[], "a.txt"), row("a.txt", "d/a.txt k", ""));
    let refused = "fatal: pathspec 'c' did not match any files";
    assert_eq!(push(&[], "c"), row("", "d/c k", refused));
    let all = "a.txt b.txt d/a.txt d/c k";
    assert_eq!(push(&[], "."), row(all, "d/a.txt d/c k", ""));
    let all = "a.txt b.txt d/a.txt d/c k n/w u.txt";
    assert_eq!(push(&["-u"], "."), row(all, "d/a.txt d/c k", ""));
    push(&["-k"], "a.txt");
    let refused = push(&[], "../a.txt");
    assert_eq!((&*refused.0, &*refused.1), ("", "a.txt k"));
    assert!(refused.2.contains("outside repository"), "{}", refused.2);

    let variable = ["GIT_LITERAL_PATHSPECS=1", "stash", "push", "--", "a.txt"];
    let left = push_in("d", &variable);
    assert_eq!((&*left.taken_out, &*left.recorded), ("a.txt", "d/a.txt k"));
}

/// With `-u` the entry is recorded, and the work tree stays as it is.
#[test]
fn an_argument_without_a_path_leaves_the_work_tree_alone() {
    let left = push_in("", &["stash", "push", "-u", "--", "u.txt", "nope"]);
    let message = "fatal: pathspec ':(0)nope' did not match any files";
    assert_eq!(left.message, message);
    assert_eq!(left.taken_out, "");
    assert_eq!(left.recorded, "k u.txt");
}

#[test]
fn a_directory_without_a_path_is_accepted() {
    let empty: Setup = |root| fs::create_dir_all(root.join("e/f")).unwrap();
    for name in ["e", "e/", "e/f", ":/e"] {
        let args = ["stash", "push", "-u", "--", name, "a.txt"];
        let left = push_after(empty, "", &args);
        assert_eq!((&*left.taken_out, &*left.message), ("a.txt", ""), "{name}");
    }
    let args = ["stash", "push", "-u", "--", "e*", "a.txt"];
    let message = "fatal: pathspec ':(0)e*' did not match any files";
    assert_eq!(push_after(empty, "", &args).message, message);
}

#[test]
fn exclusions_alone_select_from_the_whole_work_tree() {
    let left = push_in("d", &["stash", "push", "--", ":!a.txt"]);
    assert_eq!(left.taken_out, "a.txt b.txt d/c k");
    let left = push_in("d", &["stash", "push", "-u", "--", ":!../d"]);
    assert_eq!(left.taken_out, "a.txt b.txt k n/w u.txt");
}

/// The entry is recorded in each case.
#[test]
fn a_step_that_is_refused_ends_the_command() {
    let put_back: Setup = |root| {
        fs::write(root.join("a.txt"), "two\n").unwrap();
        ok(root, &["add", "a.txt"]);
        fs::write(root.join("a.txt"), "one\n").unwrap();
    };
    let nothing = "error: No valid patches in input (allow with \"--allow-empty\")";
    for options in [&[][..], &["-u"], &["-k"]] {
        let args = [&["stash", "push"], options, &["--", "a.txt"]].concat();
        assert_eq!(push_after(put_back, "", &args).message, nothing);
    }
    let left = push_after(put_back, "", &["stash", "push", "--", "a.txt", "b.txt"]);
    assert_eq!((&*left.taken_out, &*left.message), ("a.txt b.txt", ""));

    let out_of_index: Setup = |root| {
        ok(root, &["rm", "-q", "--cached", "d/c"]);
    };
    let in_the_way = "error: d/c: already exists in working directory";
    let left = push_by(ARKS, out_of_index, "", &["stash", "push", "--", "."]);
    assert_eq!((&*left.taken_out, &*left.message), ("", in_the_way));
    let left = push_after(out_of_index, "", &["stash", "push", "-u", "--", "d/c"]);
    assert_eq!((&*left.taken_out, &*left.message), ("d/c", ""));
    assert!(left.recorded.contains("d/c"));

    let known =
        |name| format!("error: pathspec ':(0){name}' did not match any file(s) known to git");
    let left = push_in("", &["stash", "push", "-k", "-u", "--", "u.txt", "b.txt"]);
    assert_eq!(left.message, known("u.txt"));
    assert_eq!(left.taken_out, "b.txt u.txt");
    let left = push_in("", &["stash", "push", "-u", "--", "k"]);
    assert_eq!(
        left.message,
        "fatal: pathspec ':(0)k' did not match any files"
    );
    assert_eq!(left.taken_out, "");
}

#[test]
fn keep_index_brings_only_the_selected_files_back() {
    let staged: Setup = |root| {
        ok(root, &["add", "a.txt", "d/a.txt"]);
        fs::write(root.join("a.txt"), "more\n").unwrap();
        fs::write(root.join("d/a.txt"), "more\n").unwrap();
    };
    push_after(staged, "", &["stash", "push", "-k", "--", "a.txt"]);
    push_after(staged, "d", &["stash", "push", "-k", "--", "."]);
    push_after(staged, "", &["stash", "push", "-k"]);
}

/// Git does not look at a marked file. An edit of it is in no entry, so it has to stay.
#[test]
fn an_edit_of_a_marked_file_stays() {
    let push = |program, mark, staged, args: &[&str]| {
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        repository(root);
        let file = root.join("a.txt");
        fs::write(&file, if staged { "staged\n" } else { "one\n" }).unwrap();
        ok(root, &["add", "a.txt"]);
        ok(root, &["update-index", mark, "a.txt"]);
        // Not as long as before: within a second git tells an edit by the length alone.
        fs::write(&file, "edited later\n").unwrap();
        let status = run(program, root, args).status;
        let left = fs::read_to_string(&file).unwrap();
        (status.success(), left)
    };
    let keep = ["stash", "push", "-k", "--", "."];
    let rows = [
        ("--skip-worktree", true, &["stash", "push", "--", "."][..]),
        ("--skip-worktree", true, &["stash", "push", "--", "a.txt"]),
        ("--skip-worktree", true, &keep),
        ("--skip-worktree", false, &keep),
        (
            "--assume-unchanged",
            true,
            &["stash", "push", "--", "a.txt"],
        ),
        ("--assume-unchanged", true, &keep),
    ];
    for (mark, staged, args) in rows {
        let expected = (!staged, "edited later\n".to_string());
        for program in [ARKS, "git"] {
            if Command::new(program).arg("--version").output().is_ok() {
                let left = push(program, mark, staged, args);
                assert_eq!(left, expected, "{program} {mark} {staged} {args:?}");
            }
        }
    }
}

/// Git makes no entry beside a file that `add -N` announced, whether it is selected or not.
#[test]
fn a_file_added_with_intent_stops_the_command() {
    let later = |root: &Path| {
        fs::write(root.join("later"), "new\n").unwrap();
        ok(root, &["add", "-N", "later"]);
        fs::write(root.join("a.txt"), "edited\n").unwrap();
    };
    for args in [
        &["stash"][..],
        &["stash", "push", "-k"],
        &["stash", "push", "-u"],
        &["stash", "push", "--", "a.txt"],
        &["stash", "push", "-k", "-u", "--", "later"],
        &["stash", "create"],
    ] {
        for program in [ARKS, "git"] {
            if Command::new(program).arg("--version").output().is_err() {
                continue;
            }
            let tmp = TempDir::new().unwrap();
            let root = &tmp.path().join("r");
            repository(root);
            later(root);
            let before = ok(root, &["ls-files", "-s"]);
            let out = run(program, root, args);
            let what = format!("{program} {args:?}");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{what}");
            assert!(
                err.contains("error: Entry 'later' not uptodate. Cannot merge.\nCannot save"),
                "{what}: {err}"
            );
            let read = |name: &str| fs::read_to_string(root.join(name)).unwrap();
            assert_eq!((&*read("a.txt"), &*read("later")), ("edited\n", "new\n"));
            assert_eq!(ok(root, &["ls-files", "-s"]), before, "{what}");
            assert_eq!(ok(root, &["stash", "list"]), "", "{what}");
        }
    }
}

/// `--autostash` beside such a file: nothing is changed, and nothing is in progress.
#[test]
fn a_file_added_with_intent_stops_an_autostash() {
    for args in [
        &["rebase", "--autostash", "other"][..],
        &["rebase", "--autostash", "other", "topic"],
        &["merge", "--autostash", "other"],
        &["pull", "--rebase", "--autostash", ".", "other"],
    ] {
        for program in [ARKS, "git"] {
            if Command::new(program).arg("--version").output().is_err() {
                continue;
            }
            let tmp = TempDir::new().unwrap();
            let root = &tmp.path().join("r");
            repository(root);
            ok(root, &["branch", "topic"]);
            ok(root, &["checkout", "-q", "-b", "other"]);
            ok(root, &["commit", "-q", "--allow-empty", "-m", "theirs"]);
            ok(root, &["checkout", "-q", "-"]);
            fs::write(root.join("later"), "new\n").unwrap();
            ok(root, &["add", "-N", "later"]);
            fs::write(root.join("a.txt"), "edited\n").unwrap();
            let state = || {
                [
                    "rev-parse HEAD",
                    "symbolic-ref HEAD",
                    "ls-files -s",
                    "stash list",
                ]
                .map(|c| ok(root, &c.split(' ').collect::<Vec<_>>()))
            };
            let before = state();
            let out = run(program, root, args);
            let what = format!("{program} {args:?}");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{what}");
            assert!(
                err.contains("Cannot save the current worktree state\nfatal: Cannot autostash"),
                "{what}: {err}"
            );
            assert_eq!(state(), before, "{what}");
            let read = |name: &str| fs::read_to_string(root.join(name)).unwrap();
            assert_eq!((&*read("a.txt"), &*read("later")), ("edited\n", "new\n"));
            for left in ["rebase-merge", "rebase-apply", "MERGE_AUTOSTASH"] {
                assert!(!root.join(".git").join(left).exists(), "{what}: {left}");
            }
        }
    }
}

/// A file that became a directory, and a directory that became a file, both staged.
#[test]
fn a_staged_swap_of_a_file_and_a_directory_is_taken_and_kept() {
    let to_directory: Setup = |root| {
        fs::remove_file(root.join("b.txt")).unwrap();
        fs::create_dir_all(root.join("b.txt/e")).unwrap();
        fs::write(root.join("b.txt/e/in"), "new\n").unwrap();
        ok(root, &["add", "-A", "."]);
    };
    let to_file: Setup = |root| {
        fs::remove_dir_all(root.join("d")).unwrap();
        fs::write(root.join("d"), "new\n").unwrap();
        ok(root, &["add", "-A", "."]);
    };
    for setup in [to_directory, to_file] {
        for args in [
            &["stash"][..],
            &["stash", "push", "-k"],
            &["stash", "push", "-k", "-u"],
            &["stash", "push", "-k", "--", "."],
            &["stash", "push", "--", "."],
        ] {
            assert_eq!(push_after(setup, "", args).message, "", "{args:?}");
        }
    }
    let kept = |program: &str, setup: Setup, args: &[&str]| {
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        repository(root);
        setup(root);
        run(program, root, args);
        ok(root, &["status", "--porcelain", "-uall"])
    };
    for args in [&["stash", "push", "-k"][..], &["reset", "--hard"]] {
        for setup in [to_directory, to_file] {
            let arks = kept(ARKS, setup, args);
            assert_eq!(arks.is_empty(), args[0] == "reset", "{arks}");
            if Command::new("git").arg("--version").output().is_ok() {
                assert_eq!(arks, kept("git", setup, args), "{args:?}");
            }
        }
    }
}

/// `n` has only files that the entry takes away, and the command was started there.
#[test]
fn the_start_directory_may_go_away() {
    let left = push_in("n", &["stash", "push", "-u", "-k", "--", "."]);
    assert_eq!(left.recorded, "k n/w");
}

/// Measured with git 2.43.0 and 2.56.1; with the word `push`, 2.56.1 ends with 128.
#[test]
fn without_the_word_push_an_unknown_path_ends_with_1() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    for args in ["stash -- z", "stash -k -- z"] {
        let args: Vec<&str> = args.split(' ').collect();
        for program in ["git", ARKS] {
            assert_eq!(
                run(program, &root, &args).status.code(),
                Some(1),
                "{args:?}"
            );
        }
    }
    let out = run(ARKS, &root, &["stash", "push", "--", "z"]);
    assert_eq!(out.status.code(), Some(128));
}
