//! `reflog expire` and `gc` when refs cannot be read, are locked, or change meanwhile (#1348).
//!
//! A log must not lose an entry because it could not be found out what refs still reach.
//! Git behaviour: git-reflog(1) <https://git-scm.com/docs/git-reflog>, "packed-refs" in
//! gitrepository-layout(5) and `core.filesRefLockTimeout` in git-config(1).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

const DAY: u64 = 86_400;

fn command(root: &Path, days_ago: u64, args: &[&str]) -> Command {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .args(args)
        .current_dir(root)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_AUTHOR_NAME", "a")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "a")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env(
            "GIT_COMMITTER_DATE",
            format!("{} +0000", now.as_secs() - days_ago * DAY),
        );
    command
}

fn arks(root: &Path, days_ago: u64, args: &[&str]) -> Output {
    command(root, days_ago, args).output().unwrap()
}

fn ok(root: &Path, days_ago: u64, args: &[&str]) {
    let out = arks(root, days_ago, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
}

/// `main` with three commits, the last one of them reset away, 50 days ago, and `other` on
/// the first one. A healthy `HEAD` loses one entry by age limit for unreachable ones.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir(&root).unwrap();
    ok(&root, 0, &["init", "-q", "-b", "main"]);
    for name in ["one", "two", "three"] {
        ok(&root, 50, &["commit", "-q", "--allow-empty", "-m", name]);
    }
    ok(&root, 50, &["branch", "other", "HEAD~2"]);
    ok(&root, 50, &["reset", "-q", "--hard", "HEAD~1"]);
    (dir, root)
}

fn entries(root: &Path, log: &str) -> usize {
    let log = fs::read(root.join(".git/logs").join(log)).unwrap();
    log.iter().filter(|&&b| b == b'\n').count()
}

fn logs(root: &Path) -> [usize; 3] {
    ["HEAD", "refs/heads/main", "refs/heads/other"].map(|log| entries(root, log))
}

const COMMANDS: [&[&str]; 2] = [&["reflog", "expire", "--all"], &["gc", "-q"]];

#[test]
fn a_ref_that_cannot_be_read_does_not_empty_a_log() {
    let (_dir, root) = repo();
    ok(&root, 0, COMMANDS[0]);
    let healthy = logs(&root);
    assert!(healthy[0] < 4 && healthy[0] > 0, "{healthy:?}");
    for (path, text) in [
        ("refs/heads/main", ""),
        ("refs/heads/main", "garbage\n"),
        ("refs/heads/zz", "garbage\n"),
        ("refs/heads/zz", ""),
        (
            "refs/heads/zz",
            "7777777777777777777777777777777777777777\n",
        ),
    ] {
        for command in COMMANDS {
            let (_dir, root) = repo();
            let before = logs(&root);
            fs::write(root.join(".git").join(path), text).unwrap();
            let out = arks(&root, 0, command);
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(
                logs(&root)[0],
                before[0],
                "{command:?} {path} {text:?} {err}"
            );
            assert!(err.contains("error: "), "{err}");
            if path.ends_with("main") {
                assert_eq!(logs(&root), before, "{command:?} {path} {text:?}");
                assert!(err.contains("error: bad ref for .git/logs/refs/heads/main"));
            }
        }
    }
}

/// The commit that was reset away has a branch whose name, or that of its directory, is not
/// UTF-8. Its entries in the log of `HEAD` stay, also when the file has no id in it.
#[cfg(target_os = "linux")]
#[test]
fn a_loose_ref_with_a_name_in_another_encoding_counts() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    for path in [&b"caf\xe9"[..], b"caf\xe9/x"] {
        for garbage in [false, true] {
            for command in COMMANDS {
                let (_dir, root) = repo();
                let before = logs(&root);
                let file = root.join(".git/refs/heads").join(OsStr::from_bytes(path));
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                let id = arks(&root, 0, &["rev-parse", "HEAD@{1}"]).stdout;
                let text = if garbage { b"garbage\n" } else { &id[..] };
                fs::write(&file, text).unwrap();
                arks(&root, 0, command);
                assert_eq!(logs(&root)[0], before[0], "{command:?} {garbage}");
            }
        }
    }
}

/// A symbolic ref to a branch that does not exist is no error.
#[test]
fn a_dangling_symbolic_ref_changes_nothing() {
    let (_dir, root) = repo();
    ok(&root, 0, COMMANDS[0]);
    let healthy = logs(&root);
    let (_dir, root) = repo();
    fs::write(root.join(".git/refs/heads/s"), "ref: refs/heads/none\n").unwrap();
    ok(&root, 0, COMMANDS[0]);
    assert_eq!(logs(&root), healthy);
}

#[test]
fn a_broken_packed_refs_stops_before_any_log() {
    for line in ["junk\n", "123 refs/heads/q\n", "\n", "# x\n", "cut off"] {
        for command in COMMANDS {
            let (_dir, root) = repo();
            let before = logs(&root);
            ok(&root, 0, &["pack-refs", "--all"]);
            let path = root.join(".git/packed-refs");
            let text = fs::read_to_string(&path).unwrap();
            fs::write(&path, text + line).unwrap();
            let out = arks(&root, 0, command);
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(128), "{command:?} {line:?} {err}");
            assert!(err.contains(" line in .git/packed-refs: "), "{err}");
            assert_eq!(logs(&root), before, "{command:?} {line:?}");
        }
    }
}

#[test]
fn a_locked_ref_keeps_its_log_and_the_others_go_on() {
    let (_dir, root) = repo();
    let before = logs(&root);
    let lock = root.join(".git/refs/heads/main.lock");
    fs::write(&lock, "").unwrap();
    let out = arks(&root, 0, &["reflog", "expire", "--expire=now", "--all"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(255), "{err}");
    assert!(err.contains("cannot lock ref 'refs/heads/main'"), "{err}");
    assert_eq!(logs(&root), [0, before[1], 0]);
    assert!(lock.is_file());
}

/// `core.filesRefLockTimeout` counts for a log as for a ref.
#[test]
fn a_commit_waits_for_a_log_that_is_locked() {
    let (_dir, root) = repo();
    let lock = root.join(".git/logs/HEAD.lock");
    fs::write(&lock, "").unwrap();
    let out = arks(&root, 0, &["commit", "-q", "--allow-empty", "-m", "x"]);
    assert!(!out.status.success());
    ok(&root, 0, &["config", "core.filesRefLockTimeout", "20000"]);
    let mut commit = command(&root, 0, &["commit", "-q", "--allow-empty", "-m", "x"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    fs::remove_file(&lock).unwrap();
    assert!(commit.wait().unwrap().success());
    assert_eq!(entries(&root, "HEAD"), 5);
}

/// One process expires again and again while another commits: every commit is recorded.
#[test]
fn entries_that_come_meanwhile_stay() {
    let (_dir, root) = repo();
    let stop = root.join("stop");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let began = Instant::now();
            while !stop.exists() && began.elapsed() < Duration::from_secs(60) {
                let expire = ["reflog", "expire", "--expire=10.days.ago", "--all"];
                let mut expire = command(&root, 0, &expire);
                expire.stderr(Stdio::null()).status().unwrap();
            }
        });
        for i in 0..15 {
            // An entry that the next expiry drops, so that it has a log to write.
            ok(
                &root,
                20,
                &["update-ref", "-m", "old", "refs/heads/other", "HEAD"],
            );
            ok(
                &root,
                20,
                &["update-ref", "-m", "old", "refs/heads/other", "HEAD~1"],
            );
            let message = format!("new {i}");
            ok(&root, 0, &["commit", "-q", "--allow-empty", "-m", &message]);
        }
        fs::write(&stop, "").unwrap();
    });
    for log in ["HEAD", "refs/heads/main"] {
        let text = fs::read_to_string(root.join(".git/logs").join(log)).unwrap();
        for i in 0..15 {
            let entry = format!("commit: new {i}\n");
            assert_eq!(text.matches(&entry).count(), 1, "{log} {i}\n{text}");
        }
    }
}

/// Git writes the entry of a commit first and moves the branch after, both under the locks of
/// `HEAD` and of the branch. An expiry that chose its entries between the two keeps the new one.
#[test]
fn an_entry_that_is_there_before_its_ref_moves_stays() {
    for name in ["HEAD", "refs/heads/main"] {
        let (_dir, root) = repo();
        ok(&root, 0, &["config", "core.filesRefLockTimeout", "60000"]);
        let git_dir = root.join(".git");
        let branch = git_dir.join("refs/heads/main");
        let old = fs::read(&branch).unwrap();
        ok(&root, 0, &["commit", "-q", "--allow-empty", "-m", "new"]);
        let new = fs::read(&branch).unwrap();
        fs::write(&branch, old).unwrap();
        let lock = git_dir.join(format!("{name}.lock"));
        fs::write(&lock, "").unwrap();
        let expire = ["reflog", "expire", "--expire-unreachable=now", name];
        let mut expire = command(&root, 0, &expire).spawn().unwrap();
        // The new log is there: the entries are chosen, and the ref is waited for.
        let draft = git_dir.join(format!("reflog-{}.tmp", expire.id()));
        while !draft.exists() {
            assert!(expire.try_wait().unwrap().is_none(), "{name}: no new log");
            std::thread::sleep(Duration::from_millis(5));
        }
        fs::write(&branch, new).unwrap();
        fs::remove_file(&lock).unwrap();
        assert!(expire.wait().unwrap().success(), "{name}");
        let log = fs::read_to_string(git_dir.join("logs").join(name)).unwrap();
        assert!(log.ends_with("commit: new\n"), "{name}\n{log}");
        // `three`, and the way back from it, are unreachable all the same.
        assert!(!log.contains("commit: three\n"), "{name}\n{log}");
    }
}

/// An option that git's usage names and git does not take, and one that nothing knows.
#[test]
fn options_that_are_not_known() {
    let (_dir, root) = repo();
    for args in [
        ["reflog", "expire", "-n"],
        ["reflog", "delete", "-n"],
        ["reflog", "delete", "--foo"],
    ] {
        let out = arks(&root, 0, &args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(129), "{args:?} {err}");
        assert!(err.starts_with("error: unknown "), "{err}");
    }
}
