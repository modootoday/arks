//! Files that Git does not look at, under `reset --hard` and `stash push`: git-update-index(1),
//! "Using assume-unchanged bit" and "Skip-worktree bit", and `sparse.expectFilesOutsideOfPatterns`
//! in git-config(1). Each case has fixed values, and is compared with stock git where that is
//! installed.

use std::fs::{self, File, FileTimes};
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("no-such-config"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Mark Tester")
        .env("GIT_AUTHOR_EMAIL", "mark@example.com")
        .env("GIT_COMMITTER_NAME", "Mark Tester")
        .env("GIT_COMMITTER_EMAIL", "mark@example.com")
        .output()
        .expect("spawn")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn write(root: &Path, name: &str, text: &str) {
    fs::write(root.join(name), format!("{text}\n")).unwrap();
}

fn read(root: &Path, name: &str) -> String {
    let text = fs::read_to_string(root.join(name)).unwrap_or_else(|_| "none".to_string());
    text.trim_end().to_string()
}

/// A commit with `x`, `y` and `d/x`, each with the content `one`.
fn repository(root: &Path) {
    fs::create_dir_all(root.join("d")).unwrap();
    ok(root, &["init", "-q", "-b", "main", "."]);
    for name in ["x", "y", "d/x"] {
        write(root, name, "one");
    }
    ok(root, &["add", "."]);
    ok(root, &["commit", "-q", "-m", "one"]);
}

/// The second of the last change of `path`: its ctime, or the clock where there is no ctime.
#[cfg(unix)]
fn changed(path: &Path) -> i64 {
    std::os::unix::fs::MetadataExt::ctime(&fs::metadata(path).unwrap())
}

#[cfg(not(unix))]
fn changed(_path: &Path) -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.unwrap().as_secs()
}

fn has_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

/// What `args` leave of `x`, which has the mark `mark` and is in the state `state`: the status,
/// `x` and `y` in the work tree, the mark, and `x` in the index.
fn left(program: &str, mark: &str, state: &str, args: &[&str]) -> String {
    let tmp = TempDir::new().unwrap();
    let root = &tmp.path().join("r");
    repository(root);
    let (staged, file) = state.split_once(' ').unwrap();
    if staged == "staged" {
        write(root, "x", "staged");
        ok(root, &["add", "x"]);
    }
    ok(root, &["update-index", mark, "x"]);
    match file {
        "edited" => write(root, "x", "edited by hand"),
        "gone" => fs::remove_file(root.join("x")).unwrap(),
        "touched" => {
            let file = File::options().write(true).open(root.join("x")).unwrap();
            let time = SystemTime::now() - Duration::from_secs(100_000);
            file.set_times(FileTimes::new().set_modified(time)).unwrap();
        }
        // As long as before and with the same time, but changed in a later second: a git that
        // compares seconds sees it. A clock that is set back can make a fixed wait too short.
        "same-size" => {
            let x = root.join("x");
            let time = fs::metadata(&x).unwrap().modified().unwrap();
            let before = changed(&x);
            loop {
                write(root, "x", "manual");
                let file = File::options().write(true).open(&x).unwrap();
                file.set_times(FileTimes::new().set_modified(time)).unwrap();
                if changed(&x) > before {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        #[cfg(unix)]
        "executable" => {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.join("x"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        _ => {}
    }
    write(root, "y", "edited by hand");
    let out = run(program, root, args);
    let mark = ok(root, &["ls-files", "-v", "x"]);
    format!(
        "{} x={} y={} {} {}",
        out.status.code().unwrap(),
        read(root, "x"),
        read(root, "y"),
        &mark[..1],
        ok(root, &["show", ":x"]),
    )
}

fn check(mark: &str, state: &str, args: &[&str], expected: &str) {
    let got = left(ARKS, mark, state, args);
    assert_eq!(got, expected, "{mark}, {state}, {args:?}");
    if has_git() {
        let git = left("git", mark, state, args);
        // A refused `stash push` ends with 1 in git 2.43.0 and with 128 in 2.56.1.
        let git = git
            .strip_prefix("1 ")
            .map_or(git.clone(), |rest| format!("128 {rest}"));
        assert_eq!(got, git, "{mark}, {state}, {args:?}: git");
    }
}

#[test]
fn an_edit_of_a_marked_file_stays_or_the_command_is_refused() {
    for args in [&["reset", "-q", "--hard"][..], &["stash", "push", "-q"]] {
        let skip = "--skip-worktree";
        check(
            skip,
            "as-in-head edited",
            args,
            "0 x=edited by hand y=one S one",
        );
        for mark in [skip, "--assume-unchanged"] {
            let bit = if mark == skip { 'S' } else { 'h' };
            for (file, content) in [("edited", "edited by hand"), ("touched", "staged")] {
                let expected = format!("128 x={content} y=edited by hand {bit} staged");
                check(mark, &format!("staged {file}"), args, &expected);
            }
        }
    }
}

/// With paths the file has to be as the index records it, also when only its time is new.
#[test]
fn stash_push_with_paths_is_refused_over_a_touched_file() {
    for (mark, bit) in [("--skip-worktree", 'S'), ("--assume-unchanged", 'h')] {
        for args in [
            &["stash", "push", "-q", "--", "."][..],
            &["stash", "push", "-q", "-k", "--", "."],
        ] {
            let expected = format!("128 x=staged y=edited by hand {bit} staged");
            check(mark, "staged touched", args, &expected);
        }
    }
}

/// The file is not written, so its mode stays, and it need not be readable.
#[cfg(unix)]
#[test]
fn a_marked_file_is_not_written_at_all() {
    use std::os::unix::fs::PermissionsExt;
    for args in [&["reset", "-q", "--hard"][..], &["stash", "push", "-q"]] {
        for mode in [0o755, 0o000] {
            for program in [ARKS, "git"] {
                if program != ARKS && !has_git() {
                    continue;
                }
                let tmp = TempDir::new().unwrap();
                let root = &tmp.path().join("r");
                repository(root);
                ok(root, &["update-index", "--skip-worktree", "x"]);
                for name in ["x", "y"] {
                    write(root, name, "edited by hand");
                }
                let x = root.join("x");
                fs::set_permissions(&x, fs::Permissions::from_mode(mode)).unwrap();
                let out = run(program, root, args);
                let what = format!("{program} {args:?} {mode:o}");
                let err = String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success(), "{what}: {err}");
                let now = fs::metadata(&x).unwrap().permissions();
                assert_eq!(now.mode() & 0o777, mode, "{what}");
                fs::set_permissions(&x, fs::Permissions::from_mode(0o644)).unwrap();
                assert_eq!(read(root, "x"), "edited by hand", "{what}");
                assert_eq!(read(root, "y"), "one", "{what}");
            }
        }
    }
}

/// The size and the time of the file are as recorded, and it is another file all the same.
#[cfg(unix)]
#[test]
fn a_change_that_size_and_time_do_not_show_is_a_change() {
    for args in [&["reset", "-q", "--hard"][..], &["stash", "push", "-q"]] {
        for (mark, bit) in [("--skip-worktree", 'S'), ("--assume-unchanged", 'h')] {
            for (file, content) in [("same-size", "manual"), ("executable", "staged")] {
                let expected = format!("128 x={content} y=edited by hand {bit} staged");
                check(mark, &format!("staged {file}"), args, &expected);
            }
        }
    }
}

/// Without the change time nothing tells such an edit, and the file is not written again.
#[test]
fn a_marked_file_that_seems_to_be_as_recorded_is_not_written() {
    let old = SystemTime::now() - Duration::from_secs(100_000);
    let set_time = |root: &Path| {
        let file = File::options().write(true).open(root.join("x")).unwrap();
        file.set_times(FileTimes::new().set_modified(old)).unwrap();
    };
    for args in [
        &["reset", "-q", "--hard"][..],
        &["stash", "push", "-q"],
        &["checkout", "-q", "-f"],
    ] {
        for program in [ARKS, "git"] {
            if program != ARKS && !has_git() {
                continue;
            }
            let tmp = TempDir::new().unwrap();
            let root = &tmp.path().join("r");
            repository(root);
            ok(root, &["config", "core.trustctime", "false"]);
            set_time(root);
            ok(root, &["update-index", "--refresh"]);
            ok(root, &["update-index", "--assume-unchanged", "x"]);
            write(root, "x", "two");
            set_time(root);
            write(root, "y", "edited by hand");
            let out = run(program, root, args);
            assert!(out.status.success(), "{program} {args:?}: {out:?}");
            assert_eq!(read(root, "x"), "two", "{program} {args:?}");
            assert_eq!(read(root, "y"), "one", "{program} {args:?}");
        }
    }
}

/// In the second in which the index was written the time does not tell, so the content does.
#[test]
fn an_edit_of_the_same_second_is_an_edit_without_the_change_time() {
    let commands = [&["reset", "-q", "--hard"][..], &["stash", "push", "-q"]];
    for (args, program) in commands.iter().flat_map(|c| [(c, ARKS), (c, "git")]) {
        if program != ARKS && !has_git() {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        repository(root);
        ok(root, &["config", "core.trustctime", "false"]);
        // A time to come: an index that the command writes in between is not newer.
        let time = SystemTime::now() + Duration::from_secs(3600);
        let set_time = |name: &str| {
            let file = File::options().write(true).open(root.join(name)).unwrap();
            file.set_times(FileTimes::new().set_modified(time)).unwrap();
        };
        write(root, "x", "staged");
        set_time("x");
        ok(root, &["add", "x"]);
        ok(root, &["update-index", "--assume-unchanged", "x"]);
        // The second of the index is that of the file.
        let since = time.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        let end = Duration::new(since.as_secs(), 999_999_000);
        let index = File::options().write(true).open(root.join(".git/index"));
        let end = SystemTime::UNIX_EPOCH + end;
        index
            .unwrap()
            .set_times(FileTimes::new().set_modified(end))
            .unwrap();
        write(root, "x", "manual");
        set_time("x");
        let out = run(program, root, args);
        assert!(!out.status.success(), "{program} {args:?}: {out:?}");
        assert_eq!(read(root, "x"), "manual", "{program} {args:?}");
    }
}

/// `x` is staged, marked and edited, `other` has another `x`. What the command leaves: the
/// status, `x` in the work tree, the mark, the branch, and the number of entries in the stash.
fn left_by(program: &str, args: &[&str]) -> String {
    let tmp = TempDir::new().unwrap();
    let root = &tmp.path().join("r");
    repository(root);
    ok(root, &["checkout", "-q", "-b", "other"]);
    write(root, "y", "other");
    ok(root, &["commit", "-q", "-a", "-m", "other"]);
    ok(root, &["checkout", "-q", "main"]);
    write(root, "x", "staged");
    ok(root, &["add", "x"]);
    ok(root, &["update-index", "--skip-worktree", "x"]);
    write(root, "x", "edited by hand");
    let out = run(program, root, args);
    format!(
        "{} x={} {} {} {}",
        out.status.code().unwrap(),
        read(root, "x"),
        &ok(root, &["ls-files", "-v", "x"])[..1],
        ok(root, &["symbolic-ref", "--short", "HEAD"]),
        ok(root, &["stash", "list"]).lines().count(),
    )
}

#[test]
fn the_other_commands_are_refused_before_they_change_anything() {
    for args in [
        &["checkout", "-q", "-f", "main"][..],
        &["checkout", "-q", "-f", "other"],
        &["switch", "-q", "--discard-changes", "other"],
        &["merge", "-q", "--autostash", "other"],
        &["rebase", "-q", "--autostash", "other"],
    ] {
        let expected = "128 x=edited by hand S main 0";
        assert_eq!(left_by(ARKS, args), expected, "{args:?}");
        if has_git() {
            assert_eq!(left_by("git", args), expected, "{args:?}: git");
        }
    }
}

/// The commit of `other` has nothing to do with `x`, and the autostash has nothing to do in it.
#[test]
fn the_autostash_leaves_an_edit_of_a_marked_file() {
    let commands = [
        &["merge", "-q", "--autostash", "other"][..],
        &["rebase", "-q", "--autostash", "other"],
        &["pull", "-q", "--rebase", "--autostash", ".", "other"],
    ];
    let marks = ["--assume-unchanged", "--skip-worktree"];
    let cases = commands.iter().flat_map(|c| marks.map(|mark| (c, mark)));
    for ((args, mark), program) in cases.flat_map(|c| [(c, ARKS), (c, "git")]) {
        if program != ARKS && !has_git() {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        repository(root);
        ok(root, &["checkout", "-q", "-b", "other"]);
        write(root, "new", "other");
        ok(root, &["add", "new"]);
        ok(root, &["commit", "-q", "-m", "other"]);
        ok(root, &["checkout", "-q", "main"]);
        ok(root, &["update-index", mark, "x"]);
        write(root, "x", "edited by hand");
        write(root, "y", "stashed");
        let out = run(program, root, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{program} {args:?}: {err}");
        assert_eq!(read(root, "x"), "edited by hand", "{program} {args:?}");
        assert_eq!(read(root, "y"), "stashed", "{program} {args:?}");
        assert_eq!(read(root, "new"), "other", "{program} {args:?}");
    }
}

/// A refused `rebase --abort` leaves the rebase stopped, so it can be called again.
#[test]
fn a_refused_abort_can_be_called_again() {
    for program in [ARKS, "git"] {
        if program != ARKS && !has_git() {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        repository(root);
        ok(root, &["checkout", "-q", "-b", "other"]);
        write(root, "y", "other");
        ok(root, &["commit", "-q", "-a", "-m", "other"]);
        ok(root, &["checkout", "-q", "main"]);
        write(root, "y", "main");
        ok(root, &["commit", "-q", "-a", "-m", "main"]);
        assert!(!run(program, root, &["rebase", "other"]).status.success());
        write(root, "x", "staged");
        ok(root, &["add", "x"]);
        ok(root, &["update-index", "--skip-worktree", "x"]);
        write(root, "x", "edited by hand");
        let refused = run(program, root, &["rebase", "--abort"]);
        assert_eq!(refused.status.code(), Some(128), "{program}");
        assert_eq!(read(root, "x"), "edited by hand", "{program}");
        ok(root, &["update-index", "--no-skip-worktree", "x"]);
        let again = run(program, root, &["rebase", "--abort"]);
        assert!(again.status.success(), "{program}");
        assert_eq!(ok(root, &["symbolic-ref", "--short", "HEAD"]), "main");
        assert_eq!(read(root, "x"), "one", "{program}");
        assert_eq!(read(root, "y"), "main", "{program}");
    }
}

/// What is staged is in the entry, or is given up by `reset --hard`, so there is nothing to keep.
#[test]
fn a_marked_file_as_it_was_staged_or_gone_is_no_reason_to_refuse() {
    for args in [&["reset", "-q", "--hard"][..], &["stash", "push", "-q"]] {
        for file in ["staged same", "staged gone"] {
            check("--skip-worktree", file, args, "0 x=one y=one S one");
            check("--assume-unchanged", file, args, "0 x=one y=one H one");
        }
        check(
            "--skip-worktree",
            "as-in-head gone",
            args,
            "0 x=none y=one S one",
        );
    }
}

/// `x` was written by a command, not by the user, and has the mark since then.
#[test]
fn a_file_that_a_command_wrote_is_no_reason_to_refuse() {
    let commands = [
        &["reset", "-q", "--hard", "HEAD~1"][..],
        &["checkout", "-q", "-f", "HEAD~1"],
    ];
    for (args, program) in commands.iter().flat_map(|c| [(c, ARKS), (c, "git")]) {
        if program != ARKS && !has_git() {
            continue;
        }
        for (mark, bit) in [("--skip-worktree", "S"), ("--assume-unchanged", "H")] {
            for file in ["as written", "edited"] {
                let tmp = TempDir::new().unwrap();
                let root = &tmp.path().join("r");
                repository(root);
                write(root, "x", "two");
                ok(root, &["commit", "-q", "-a", "-m", "two"]);
                for commit in ["HEAD~1", "HEAD@{1}"] {
                    let out = run(program, root, &["reset", "-q", "--hard", commit]);
                    assert!(out.status.success(), "{program} {commit}");
                }
                ok(root, &["update-index", mark, "x"]);
                let what = format!("{program} {args:?} {mark} {file}");
                if file == "edited" {
                    write(root, "x", "edited by hand");
                    let out = run(program, root, args);
                    assert_eq!(out.status.code(), Some(128), "{what}");
                    assert_eq!(read(root, "x"), "edited by hand", "{what}");
                    continue;
                }
                let out = run(program, root, args);
                let err = String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success(), "{what}: {err}");
                assert_eq!(read(root, "x"), "one", "{what}");
                assert_eq!(&ok(root, &["ls-files", "-v", "x"])[..1], bit, "{what}");
            }
        }
    }
}

/// `d` is outside the patterns, and `d/x` is there all the same, edited.
fn sparse(program: &str, expect_files: bool, args: &[&str]) -> (String, String) {
    let tmp = TempDir::new().unwrap();
    let root = &tmp.path().join("r");
    repository(root);
    ok(root, &["sparse-checkout", "set", "--no-cone", "/x", "/y"]);
    assert_eq!(read(root, "d/x"), "none");
    if expect_files {
        ok(
            root,
            &["config", "sparse.expectFilesOutsideOfPatterns", "true"],
        );
    }
    fs::create_dir_all(root.join("d")).unwrap();
    write(root, "d/x", "edited by hand");
    write(root, "y", "edited by hand");
    let out = run(program, root, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    (ok(root, &["show", "stash:d/x"]), read(root, "d/x"))
}

#[test]
fn an_edit_outside_the_sparse_patterns_is_in_the_entry() {
    for args in [
        &["stash", "push"][..],
        &["stash", "push", "-k"],
        &["stash", "push", "--", "."],
    ] {
        for program in [ARKS, "git"] {
            if program == ARKS || has_git() {
                let (entry, _) = sparse(program, false, args);
                assert_eq!(entry, "edited by hand", "{program} {args:?}");
            }
        }
    }
    for program in [ARKS, "git"] {
        if program == ARKS || has_git() {
            let (entry, file) = sparse(program, true, &["stash", "push"]);
            assert_eq!((&*entry, &*file), ("one", "edited by hand"), "{program}");
        }
    }
}

/// A file outside of a sparse checkout is not there, and `pull --rebase` goes on without it.
#[test]
fn a_pull_with_rebase_goes_on_in_a_sparse_checkout() {
    let pulled = |program: &str| {
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        repository(root);
        ok(root, &["checkout", "-q", "-b", "other"]);
        write(root, "new", "other");
        ok(root, &["add", "new"]);
        ok(root, &["commit", "-q", "-m", "other"]);
        ok(root, &["checkout", "-q", "main"]);
        write(root, "mine", "main");
        ok(root, &["add", "mine"]);
        ok(root, &["commit", "-q", "-m", "main"]);
        ok(root, &["sparse-checkout", "set", "--no-cone", "/*", "!/d/"]);
        write(root, "y", "edited by hand");
        let args = ["pull", "-q", "--rebase", "--autostash", ".", "other"];
        let status = run(program, root, &args).status.code().unwrap();
        let there = root.join("d/x").exists();
        let marked = ok(root, &["ls-files", "-v", "d/x"]);
        let (y, new) = (read(root, "y"), read(root, "new"));
        let stashes = ok(root, &["stash", "list"]);
        format!("{status} y={y} new={new} d/x={there} {marked} [{stashes}]")
    };
    let expected = "0 y=edited by hand new=other d/x=false S d/x []";
    assert_eq!(pulled(ARKS), expected);
    if has_git() {
        assert_eq!(pulled("git"), expected, "git");
    }
}

/// Upstream changes the marked file: an edit stays, and a file as the index records it is replaced.
#[test]
fn a_pull_with_rebase_is_refused_over_a_marked_file_that_upstream_changes() {
    let pulled = |program: &str, bit: &str, edit: bool, diverged: bool| {
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        repository(root);
        ok(root, &["checkout", "-q", "-b", "other"]);
        write(root, "x", "other");
        ok(root, &["commit", "-q", "-a", "-m", "other"]);
        ok(root, &["checkout", "-q", "main"]);
        if diverged {
            write(root, "mine", "main");
            ok(root, &["add", "mine"]);
            ok(root, &["commit", "-q", "-m", "main"]);
        }
        ok(root, &["update-index", bit, "x"]);
        if edit {
            write(root, "x", "edited by hand");
        }
        write(root, "y", "edited too");
        let args = ["pull", "-q", "--rebase", "--autostash", ".", "other"];
        let status = run(program, root, &args).status.code().unwrap();
        let head = ok(root, &["log", "--format=%s", "-2"]).replace('\n', ",");
        let marked = ok(root, &["ls-files", "-v", "x"]);
        let (x, y) = (read(root, "x"), read(root, "y"));
        let stashes = ok(root, &["stash", "list"]);
        format!("{status} x={x} y={y} {marked} {head} [{stashes}]")
    };
    for diverged in [false, true] {
        for (bit, edit, code) in [
            ("--assume-unchanged", true, "1 x=edited by hand"),
            ("--skip-worktree", true, "1 x=edited by hand"),
            ("--assume-unchanged", false, "0 x=other"),
            ("--skip-worktree", false, "0 x=other"),
        ] {
            let row = format!("{bit} edit={edit} diverged={diverged}");
            let mine = pulled(ARKS, bit, edit, diverged);
            assert!(mine.starts_with(code), "{row}: {mine}");
            if has_git() {
                assert_eq!(mine, pulled("git", bit, edit, diverged), "{row}");
            }
        }
    }
}

/// `topic` changes `x`, which is assumed to be unchanged and has another time than recorded: it
/// is not written over. As recorded it is.
#[test]
fn a_touched_file_is_in_the_way_of_another_version() {
    for (args, refused) in [
        (&["switch", "-q", "topic"][..], 1),
        (&["merge", "-q", "topic"], 1),
        (&["rebase", "-q", "topic"], 1),
        (&["cherry-pick", "topic"], 128),
        (&["reset", "-q", "--merge", "topic"], 128),
        (&["reset", "-q", "--keep", "topic"], 128),
    ] {
        for program in [ARKS, "git"] {
            if program != ARKS && !has_git() {
                continue;
            }
            for touched in [true, false] {
                let tmp = TempDir::new().unwrap();
                let root = &tmp.path().join("r");
                repository(root);
                ok(root, &["switch", "-q", "-c", "topic"]);
                write(root, "x", "two");
                ok(root, &["commit", "-q", "-a", "-m", "two"]);
                ok(root, &["switch", "-q", "main"]);
                ok(root, &["update-index", "--assume-unchanged", "x"]);
                if touched {
                    let file = File::options().write(true).open(root.join("x")).unwrap();
                    let time = SystemTime::now() - Duration::from_secs(100_000);
                    file.set_times(FileTimes::new().set_modified(time)).unwrap();
                }
                let status = run(program, root, args).status.code().unwrap();
                let mark = ok(root, &["ls-files", "-v", "x"]);
                let got = (status, read(root, "x"), &mark[..1]);
                let expected = match touched {
                    true => (refused, "one".to_string(), "h"),
                    false => (0, "two".to_string(), "H"),
                };
                assert_eq!(got, expected, "{program} {args:?} {touched}");
            }
        }
    }
}

/// A file that came back outside of the patterns is no longer written over by `reset --merge`.
#[test]
fn reset_merge_is_refused_over_a_file_outside() {
    for program in [ARKS, "git"] {
        if program != ARKS && !has_git() {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        repository(root);
        ok(root, &["switch", "-q", "-c", "topic"]);
        write(root, "d/x", "two");
        ok(root, &["commit", "-q", "-a", "-m", "two"]);
        ok(root, &["switch", "-q", "main"]);
        ok(root, &["sparse-checkout", "set", "--no-cone", "/x", "/y"]);
        fs::create_dir_all(root.join("d")).unwrap();
        write(root, "d/x", "one");
        // In the same second it could be the file of before to git: its inode number may come back.
        let file = File::options().write(true).open(root.join("d/x")).unwrap();
        let time = SystemTime::now() - Duration::from_secs(100_000);
        file.set_times(FileTimes::new().set_modified(time)).unwrap();
        let out = run(program, root, &["reset", "-q", "--merge", "topic"]);
        assert_eq!(out.status.code(), Some(128), "{program}");
        assert_eq!(read(root, "d/x"), "one", "{program}");
    }
}

/// `d/m`, a submodule outside of the patterns, has its directory and a mark. That is no change of
/// it when the target has another commit there, or nothing.
#[test]
fn the_directory_of_a_marked_submodule_is_not_in_the_way() {
    let ids = ["1".repeat(40), "2".repeat(40)];
    for mark in ["--skip-worktree", "--assume-unchanged"] {
        for (target, args) in ["other", "none"]
            .iter()
            .flat_map(|t| [(t, ["reset", "-q", "--hard"]), (t, ["switch", "-q", "-f"])])
        {
            let left = |program: &str| {
                let tmp = TempDir::new().unwrap();
                let root = &tmp.path().join("r");
                repository(root);
                ok(root, &["branch", "none"]);
                for (id, branch) in ids.iter().zip(["main", "other"]) {
                    ok(root, &["switch", "-q", "-C", branch]);
                    let entry = format!("160000,{id},d/m");
                    ok(root, &["update-index", "--add", "--cacheinfo", &entry]);
                    ok(root, &["commit", "-q", "-m", branch]);
                }
                ok(root, &["switch", "-q", "main"]);
                ok(root, &["sparse-checkout", "set", "--no-cone", "/x", "/y"]);
                fs::create_dir_all(root.join("d/m")).unwrap();
                write(root, "d/m/own", "mine");
                ok(root, &["update-index", mark, "d/m"]);
                let out = run(program, root, &[&args[..], &[*target]].concat());
                let index = ok(root, &["ls-files", "-s", "d/m"]);
                (out.status.code(), read(root, "d/m/own"), index)
            };
            let got = left(ARKS);
            let what = format!("{mark} {target} {args:?}");
            assert_eq!((got.0, got.1.as_str()), (Some(0), "mine"), "{what}");
            assert_eq!(got.2.contains(&ids[1]), *target == "other", "{what}");
            if has_git() {
                assert_eq!(got, left("git"), "{what}: git");
            }
        }
    }
}

/// The index has no record of a file that came back outside of the patterns.
#[test]
fn an_assumed_file_that_came_back_outside_is_in_the_way() {
    for args in [
        &["switch", "-q", "topic"][..],
        &["reset", "-q", "--hard", "topic"],
    ] {
        for program in [ARKS, "git"] {
            if program != ARKS && !has_git() {
                continue;
            }
            let tmp = TempDir::new().unwrap();
            let root = &tmp.path().join("r");
            repository(root);
            ok(root, &["switch", "-q", "-c", "topic"]);
            write(root, "d/x", "two");
            ok(root, &["commit", "-q", "-a", "-m", "two"]);
            ok(root, &["switch", "-q", "main"]);
            ok(root, &["sparse-checkout", "set", "--no-cone", "/x", "/y"]);
            ok(root, &["reset", "-q", "--hard"]);
            fs::create_dir_all(root.join("d")).unwrap();
            write(root, "d/x", "one");
            let entry = ok(root, &["rev-parse", ":d/x"]);
            ok(root, &["update-index", "--force-remove", "d/x"]);
            let entry = format!("100644,{entry},d/x");
            ok(root, &["update-index", "--add", "--cacheinfo", &entry]);
            ok(root, &["update-index", "--assume-unchanged", "d/x"]);
            let status = run(program, root, args).status.code();
            let refused = if args[0] == "switch" { 1 } else { 128 };
            assert_eq!(status, Some(refused), "{program} {args:?}");
            assert_eq!(read(root, "d/x"), "one", "{program} {args:?}");
        }
    }
}
