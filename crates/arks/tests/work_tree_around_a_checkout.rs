//! What `checkout`, `merge`, `cherry-pick` and `rebase` do with things in the work tree and marks
//! in the index that are not part of the commits: git-checkout(1), "overwrite-ignore";
//! git-merge(1), "PRE-MERGE CHECKS"; git-update-index(1), "Using assume-unchanged bit",
//! "Skip-worktree bit". Each case runs with git and with arks and has to end the same.

use std::fs;
use std::path::Path;
use std::process::Command;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const COMMANDS: [&[&str]; 4] = [
    &["checkout", "-q", "up"],
    &["merge", "-q", "--no-edit", "up"],
    &["cherry-pick", "up"],
    &["rebase", "-q", "up"],
];

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(program)
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join(".git/none"))
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, out) = run("git", dir, args);
    assert_eq!(code, Some(0), "{args:?}");
    out
}

fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// `up` replaces the directory `p` by a file and adds `n/new`; `main` has a commit of its own.
fn history(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main", "."]);
    git(dir, &["config", "maintenance.auto", "false"]);
    for file in ["keep", "p/x"] {
        write(dir, file, "base\n");
        git(dir, &["add", file]);
    }
    git(dir, &["commit", "-qm", "base"]);
    git(dir, &["checkout", "-q", "-b", "up"]);
    git(dir, &["rm", "-q", "p/x"]);
    write(dir, "p", "file\n");
    write(dir, "n/new", "new\n");
    git(dir, &["add", "p", "n/new"]);
    git(dir, &["commit", "-qm", "up"]);
    git(dir, &["checkout", "-q", "main"]);
    write(dir, "own", "own\n");
    git(dir, &["add", "own"]);
    git(dir, &["commit", "-qm", "own"]);
}

fn files(root: &Path, dir: &Path, all: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(root).unwrap().display().to_string();
        if name == ".git" {
            continue;
        }
        if path.is_dir() {
            all.push(format!("{name} is a directory"));
            files(root, &path, all);
        } else {
            all.push(format!("{name}: {}", fs::read_to_string(&path).unwrap()));
        }
    }
}

fn state(dir: &Path) -> String {
    let mut all = Vec::new();
    files(dir, dir, &mut all);
    all.sort();
    all.push(git(dir, &["ls-files", "-s", "-v"]));
    all.push(git(
        dir,
        &["status", "--porcelain", "--untracked-files=all"],
    ));
    all.push(git(dir, &["log", "--format=%s"]));
    all.push(git(dir, &["branch", "--format=%(HEAD) %(refname:short)"]));
    all.join("\n")
}

/// Whether each command succeeds, and that it ends as with git.
fn compare(name: &str, setup: &dyn Fn(&Path)) -> Vec<bool> {
    let ends = COMMANDS.map(|command| {
        let [theirs, ours] = ["git", ARKS].map(|program| {
            let tmp = tempfile::tempdir().unwrap();
            history(tmp.path());
            setup(tmp.path());
            let (code, _) = run(program, tmp.path(), command);
            (code, state(tmp.path()))
        });
        assert_eq!(ours, theirs, "{name}: {command:?}");
        theirs.0 == Some(0)
    });
    ends.to_vec()
}

#[test]
fn an_untracked_file_in_a_directory_that_becomes_a_file_is_kept() {
    let ends = compare("untracked", &|dir| write(dir, "p/mine", "mine\n"));
    assert_eq!(ends, [false; 4]);
}

#[test]
fn an_ignored_file_in_a_directory_that_becomes_a_file_goes() {
    let ends = compare("ignored", &|dir| {
        write(dir, ".git/info/exclude", "mine\n");
        write(dir, "p/mine", "mine\n");
    });
    assert_eq!(ends, [true; 4]);
}

#[test]
fn what_stands_in_the_place_of_a_new_directory() {
    let ends = compare("untracked", &|dir| write(dir, "n", "mine\n"));
    assert_eq!(ends, [false; 4]);
    let ends = compare("ignored", &|dir| {
        write(dir, ".git/info/exclude", "n\n");
        write(dir, "n", "mine\n");
    });
    assert_eq!(ends, [true; 4]);
}

#[test]
fn an_empty_directory_in_the_place_of_a_new_file_gives_way() {
    let ends = compare("empty", &|dir| {
        fs::create_dir_all(dir.join("n/new/deep")).unwrap();
    });
    assert_eq!(ends, [true; 4]);
}

#[test]
fn a_file_that_the_commits_do_not_change_keeps_its_mark() {
    for mark in ["--skip-worktree", "--assume-unchanged"] {
        let setup = |dir: &Path| drop(git(dir, &["update-index", mark, "keep"]));
        assert_eq!(compare(mark, &setup), [true; 4]);
    }
}

#[test]
fn a_file_that_the_commits_change_keeps_skip_worktree() {
    let setup = |dir: &Path| {
        git(dir, &["checkout", "-q", "up"]);
        write(dir, "keep", "changed\n");
        git(dir, &["commit", "-qam", "up, too"]);
        git(dir, &["checkout", "-q", "main"]);
        git(dir, &["update-index", "--skip-worktree", "keep"]);
    };
    assert_eq!(compare("a marked file", &setup), [true; 4]);
}

/// A file is staged in the directory `p`, that `up` replaces by a file, and changed afterwards.
#[test]
fn a_staged_file_goes_only_when_the_work_tree_still_has_what_was_staged() {
    type Change = fn(&Path, &str);
    fn stage(dir: &Path, file: &str) {
        write(dir, file, "staged\n");
        git(dir, &["add", file]);
    }
    let edit: Change = |dir, file| {
        stage(dir, file);
        write(dir, file, "edited\n");
    };
    let longer: Change = |dir, file| {
        stage(dir, file);
        write(dir, file, "edited, and longer\n");
    };
    let intent: Change = |dir, file| {
        write(dir, file, "never staged\n");
        git(dir, &["add", "-N", file]);
    };
    let empty_intent: Change = |dir, file| {
        write(dir, file, "");
        git(dir, &["add", "-N", file]);
    };
    let gone: Change = |dir, file| {
        stage(dir, file);
        fs::remove_file(dir.join(file)).unwrap();
    };
    #[cfg_attr(windows, allow(unused_mut))]
    let mut cases = vec![
        ("unchanged", stage as Change, true),
        ("gone", gone, true),
        ("edited", edit, false),
        ("edited, another size", longer, false),
        ("add -N", intent, false),
        ("add -N of an empty file", empty_intent, false),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        cases.push((
            "another mode",
            |dir, file| {
                stage(dir, file);
                fs::set_permissions(dir.join(file), fs::Permissions::from_mode(0o755)).unwrap();
            },
            false,
        ));
        cases.push((
            "a link",
            |dir, file| {
                stage(dir, file);
                fs::remove_file(dir.join(file)).unwrap();
                symlink(dir.join("keep"), dir.join(file)).unwrap();
            },
            false,
        ));
    }
    let commands: [&[&str]; 4] = [
        &["checkout", "-q", "up"],
        &["switch", "-q", "up"],
        &["merge", "-q", "up"],
        &["pull", "-q", ".", "up"],
    ];
    for (name, change, goes_on) in cases {
        let files = ["p/y", "p/deep/y"];
        for file in &files[..if name == "edited" { 2 } else { 1 }] {
            for command in commands {
                let [theirs, ours] = ["git", ARKS].map(|program| {
                    let tmp = tempfile::tempdir().unwrap();
                    history(tmp.path());
                    git(tmp.path(), &["checkout", "-q", "-b", "old", "main~1"]);
                    change(tmp.path(), file);
                    let (code, _) = run(program, tmp.path(), command);
                    let there = fs::symlink_metadata(tmp.path().join(file)).is_ok();
                    (code, there, state(tmp.path()))
                });
                let row = format!("{name}: {file}, {command:?}");
                assert_eq!(theirs.0 == Some(0), goes_on, "{row}");
                assert_eq!(ours, theirs, "{row}");
            }
        }
    }
}

/// `up` has a new file or submodule where a file is staged below that is not in the work tree.
/// The staged one stays, but not with `reset --keep`.
#[test]
fn a_file_staged_below_a_new_one_stays() {
    let link = "160000,1111111111111111111111111111111111111111,n/new";
    let commands: [&[&str]; 4] = [
        &["checkout", "-q", "up"],
        &["switch", "-q", "up"],
        &["merge", "-q", "up"],
        &["reset", "-q", "--keep", "up"],
    ];
    for command in commands {
        for (is_link, is_old) in [(false, false), (true, false), (false, true)] {
            let [theirs, ours] = ["git", ARKS].map(|program| {
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path();
                history(dir);
                if is_link {
                    git(dir, &["checkout", "-q", "up"]);
                    let entry = ["update-index", "--add", "--cacheinfo", link];
                    git(dir, &entry);
                    git(dir, &["commit", "-qm", "link"]);
                }
                let start = if is_old { "up" } else { "main~1" };
                git(dir, &["checkout", "-q", "-f", "-b", "old", start]);
                if is_old {
                    git(dir, &["checkout", "-q", "up"]);
                    write(dir, "keep", "later\n");
                    git(dir, &["commit", "-qam", "later"]);
                    git(dir, &["checkout", "-q", "old"]);
                    git(dir, &["rm", "-q", "n/new"]);
                }
                // The file in the place of the submodule stays.
                let _ = fs::remove_file(dir.join("n/new"));
                write(dir, "n/new/y", "staged\n");
                git(dir, &["add", "n/new/y"]);
                fs::remove_dir_all(dir.join("n")).unwrap();
                let (code, _) = run(program, dir, command);
                (code, state(dir))
            });
            let row = format!("{command:?}, submodule {is_link}, in both commits {is_old}");
            assert_eq!(theirs.0, Some(0), "{row}");
            assert_eq!(ours, theirs, "{row}");
            let is_staged = theirs.1.contains("n/new/y");
            assert_eq!(is_staged, command[0] != "reset", "{row}");
        }
    }
}

/// `up` has a new submodule at `n/new`. An untracked file there, or in the place of `n`, stays and
/// ends the command. An ignored file gives way, but not to a submodule that is left out because of
/// what is staged below it.
#[test]
fn a_file_in_the_place_of_a_new_submodule() {
    let commands: [&[&str]; 4] = [
        &["checkout", "-q", "up"],
        &["switch", "-q", "up"],
        &["merge", "-q", "up"],
        &["reset", "-q", "--keep", "up"],
    ];
    let link = "160000,1111111111111111111111111111111111111111,n/new";
    for command in commands {
        for (place, is_ignored, is_staged) in [
            ("n/new", false, false),
            ("n/new", true, false),
            ("n/new", false, true),
            ("n/new", true, true),
            ("n", false, false),
            ("n", true, false),
            ("n/new/z", false, false),
        ] {
            let [theirs, ours] = ["git", ARKS].map(|program| {
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path();
                history(dir);
                git(dir, &["checkout", "-q", "up"]);
                write(dir, "keep", "later\n");
                git(dir, &["add", "keep"]);
                git(dir, &["update-index", "--add", "--cacheinfo", link]);
                git(dir, &["commit", "-qm", "link"]);
                git(dir, &["checkout", "-q", "-f", "-b", "old", "main~1"]);
                let _ = fs::remove_dir_all(dir.join("n"));
                if is_staged {
                    write(dir, "n/new/y", "staged\n");
                    git(dir, &["add", "n/new/y"]);
                    fs::remove_dir_all(dir.join("n")).unwrap();
                }
                write(dir, place, "mine\n");
                if is_ignored {
                    write(dir, ".git/info/exclude", &format!("/{place}\n"));
                }
                let (code, _) = run(program, dir, command);
                (code, state(dir))
            });
            let row = format!("{command:?}, {place}, ignored {is_ignored}, staged {is_staged}");
            let goes_on = is_ignored || place == "n/new/z";
            assert_eq!(theirs.0 == Some(0), goes_on, "{row}");
            assert_eq!(ours, theirs, "{row}");
            // What was staged stays, or the submodule has its entry.
            let has_entry = ["\tn/new/y\n", "\tn/new\n"].map(|name| ours.1.contains(name));
            assert_eq!(has_entry.contains(&true), is_staged || goes_on, "{row}");
        }
    }
}

/// A file in the index stands in the place of a new directory, in several forms.
#[test]
fn a_staged_file_above_a_new_one_is_not_left_beside_it() {
    type Change = fn(&Path);
    let edited: Change = |dir| write(dir, "n", "edited\n");
    let unchanged: Change = |_| ();
    let unstaged: Change = |dir| {
        git(dir, &["rm", "-q", "--cached", "n"]);
        git(dir, &["add", "-f", "-N", "n"]);
    };
    #[cfg_attr(windows, allow(unused_mut))]
    let mut changes = vec![
        ("edited", edited),
        ("unchanged", unchanged),
        ("add -N", unstaged),
    ];
    #[cfg(unix)]
    changes.push(("a link", |dir| {
        fs::remove_file(dir.join("n")).unwrap();
        std::os::unix::fs::symlink(dir.join("keep"), dir.join("n")).unwrap();
    }));
    let commands: [&[&str]; 3] = [
        &["checkout", "-q", "up"],
        &["merge", "-q", "up"],
        &["cherry-pick", "-n", "up"],
    ];
    for (name, change) in changes {
        for (rule, command) in ["n", "other"]
            .into_iter()
            .flat_map(|r| commands.map(|c| (r, c)))
        {
            let [theirs, ours] = ["git", ARKS].map(|program| {
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path();
                history(dir);
                // With `true`, as on macOS and Windows, git replaces an unchanged file in any case.
                git(dir, &["config", "core.ignorecase", "false"]);
                git(dir, &["checkout", "-q", "-b", "old", "main~1"]);
                write(dir, ".git/info/exclude", &format!("{rule}\n"));
                write(dir, "n", "staged\n");
                git(dir, &["add", "-f", "n"]);
                change(dir);
                let (code, _) = run(program, dir, command);
                let kept = fs::symlink_metadata(dir.join("n")).is_ok_and(|m| !m.is_dir());
                (code == Some(0), kept, state(dir))
            });
            let row = format!("{name}, ignored as {rule}: {command:?}");
            if command[0] == "cherry-pick" {
                // git goes on, or writes a conflict, where arks stops: the file is kept.
                assert!(ours.1, "{row}");
            } else {
                assert_eq!(theirs.0, rule == "n", "{row}");
                assert_eq!(ours, theirs, "{row}");
            }
        }
    }
}

/// The next commit, and the branch from before, have a file in the place of the directory `p`.
#[test]
fn a_rebase_that_cannot_go_back_or_on_changes_nothing() {
    type Change = fn(&Path);
    let untracked: Change = |dir| write(dir, "p/y", "mine\n");
    let edited: Change = |dir| {
        write(dir, "p/y", "mine\n");
        write(dir, "p/x", "edited\n");
    };
    let ignored: Change = |dir| {
        write(dir, ".git/info/exclude", "y\n");
        write(dir, "p/y", "mine\n");
    };
    let staged: Change = |dir| {
        write(dir, "p/y", "staged\n");
        git(dir, &["add", "p/y"]);
        write(dir, "p/y", "edited\n");
    };
    let cases = [
        ("untracked", untracked, false),
        ("untracked, and an edit", edited, false),
        ("ignored", ignored, true),
        ("staged", staged, true),
    ];
    for (name, change, goes_on) in cases {
        for end in ["--abort", "--skip"] {
            let [theirs, ours] = ["git", ARKS].map(|program| {
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path();
                history(dir);
                write(dir, "keep", "main\n");
                git(dir, &["commit", "-qam", "keep of main"]);
                git(dir, &["checkout", "-q", "-b", "topic", "main~2"]);
                write(dir, "keep", "topic\n");
                git(dir, &["commit", "-qam", "keep of topic"]);
                git(dir, &["cherry-pick", "up"]);
                assert_eq!(run(program, dir, &["rebase", "main"]).0, Some(1));
                change(dir);
                let (code, _) = run(program, dir, &["rebase", end]);
                (code, state(dir))
            });
            assert_eq!(theirs.0 == Some(0), goes_on, "{name}: {end}");
            assert_eq!(ours, theirs, "{name}: {end}");
        }
    }
}

/// What `--abort` and `--skip` are refused for is looked at before the first file is removed.
#[test]
fn a_refused_end_of_a_rebase_changes_nothing() {
    type Change = fn(&Path);
    let locked: Change = |dir| write(dir, ".git/index.lock", "");
    let marked: Change = |dir| {
        write(dir, "other", "staged\n");
        git(dir, &["add", "other"]);
        git(dir, &["update-index", "--skip-worktree", "other"]);
        write(dir, "other", "edited\n");
    };
    for (name, change) in [("locked", locked), ("marked", marked)] {
        for end in ["--abort", "--skip"] {
            for backend in ["--merge", "--apply"] {
                let [theirs, ours] = ["git", ARKS].map(|program| {
                    let tmp = tempfile::tempdir().unwrap();
                    let dir = tmp.path();
                    git(dir, &["init", "-q", "-b", "main", "."]);
                    write(dir, ".git/info/exclude", "*.ig\n");
                    for file in ["keep", "other", "p"] {
                        write(dir, file, "1\n");
                    }
                    git(dir, &["add", "."]);
                    git(dir, &["commit", "-q", "-m", "one"]);
                    git(dir, &["checkout", "-q", "-b", "topic"]);
                    write(dir, "keep", "topic\n");
                    write(dir, "other", "topic\n");
                    git(dir, &["commit", "-q", "-a", "-m", "topic"]);
                    git(dir, &["checkout", "-q", "main"]);
                    write(dir, "keep", "main\n");
                    git(dir, &["rm", "-q", "p"]);
                    write(dir, "p/x", "main\n");
                    git(dir, &["add", "."]);
                    git(dir, &["commit", "-q", "-a", "-m", "main"]);
                    git(dir, &["checkout", "-q", "topic"]);
                    assert_eq!(run(program, dir, &["rebase", backend, "main"]).0, Some(1));
                    write(dir, "p/x", "edited\n");
                    write(dir, "p/mine.ig", "ignored\n");
                    change(dir);
                    let (code, _) = run(program, dir, &["rebase", end]);
                    let _ = fs::remove_file(dir.join(".git/index.lock"));
                    let edits = ["p/x", "p/mine.ig", "other"];
                    let edits = edits.map(|file| fs::read_to_string(dir.join(file)).ok());
                    (code, edits, state(dir))
                });
                let row = format!("{name}: {backend} {end}");
                assert_eq!(theirs.0, Some(128), "{row}");
                assert_eq!(ours, theirs, "{row}");
            }
        }
    }
}

/// `checkout -f` gives edits up, but not while another command has the index.
#[test]
fn a_forced_checkout_changes_nothing_while_the_index_is_locked() {
    for command in [
        &["checkout", "-f", "up"][..],
        &["switch", "--discard-changes", "up"],
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        history(dir);
        git(dir, &["checkout", "-q", "-b", "old", "main~1"]);
        write(dir, "p/x", "edited\n");
        let before = state(dir);
        write(dir, ".git/index.lock", "");
        assert_ne!(run(ARKS, dir, command).0, Some(0), "{command:?}");
        fs::remove_file(dir.join(".git/index.lock")).unwrap();
        assert_eq!(state(dir), before, "{command:?}");
        assert_eq!(fs::read_to_string(dir.join("p/x")).unwrap(), "edited\n");
    }
}

/// `--no-overwrite-ignore`: an ignored file is in the way, with equal content too.
#[test]
fn an_ignored_file_stays_when_the_command_is_told_so() {
    let places = [
        ("other content", "n/new", "mine\n"),
        ("equal content", "n/new", "new\n"),
        ("a file where a directory comes", "n", "mine\n"),
        ("in a directory where a file comes", "p/y", "mine\n"),
    ];
    let keeps = "--no-overwrite-ignore";
    let commands: [(&[&str], bool); 7] = [
        (&["checkout", keeps, "up"], false),
        (
            &["checkout", "-b", "new", "--overwrite-ignore", keeps, "up"],
            false,
        ),
        (&["checkout", keeps, "--overwrite-ignore", "up"], true),
        (&["switch", keeps, "up"], false),
        (&["switch", "--detach", keeps, "up"], false),
        (&["merge", "--ff-only", keeps, "up"], false),
        (&["merge", "--no-ff", "--no-edit", keeps, "up"], true),
    ];
    for (name, file, text) in places {
        for (command, goes_on) in commands {
            let [theirs, ours] = ["git", ARKS].map(|program| {
                let tmp = tempfile::tempdir().unwrap();
                history(tmp.path());
                git(tmp.path(), &["checkout", "-q", "-b", "old", "main~1"]);
                write(tmp.path(), ".git/info/exclude", "n\ny\n");
                write(tmp.path(), file, text);
                let (code, _) = run(program, tmp.path(), command);
                (code, state(tmp.path()))
            });
            assert_eq!(theirs.0 == Some(0), goes_on, "{name}: {command:?}");
            assert_eq!(ours, theirs, "{name}: {command:?}");
        }
    }
}

#[test]
fn nothing_is_written_while_the_index_is_locked() {
    for command in COMMANDS {
        for program in ["git", ARKS] {
            let tmp = tempfile::tempdir().unwrap();
            history(tmp.path());
            let before = state(tmp.path());
            write(tmp.path(), ".git/index.lock", "");
            assert_ne!(run(program, tmp.path(), command).0, Some(0), "{command:?}");
            fs::remove_file(tmp.path().join(".git/index.lock")).unwrap();
            assert_eq!(state(tmp.path()), before, "{program} {command:?}");
        }
    }
}
