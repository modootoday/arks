//! `status`, `diff` and `describe --dirty` write the stat data of files they had to read into the
//! index, as stock git does, so that the next command need not read them; and they do so only as
//! an offer (git-status(1), "BACKGROUND REFRESH"). Commands that hold the lock of the index do it
//! under that.
//!
//! Every case runs with git and with arks on the same repository. Skipped when
//! `git` is not on PATH.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const MTIME: u64 = 1_700_000_000;

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run(program: &str, dir: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(dir);
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OPTIONAL_LOCKS",
        "ARKS_PROFILE",
    ] {
        cmd.env_remove(name);
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("XDG_CONFIG_HOME", dir.join("no-such-dir"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Index Tester")
        .env("GIT_AUTHOR_EMAIL", "index@example.com")
        .env("GIT_COMMITTER_NAME", "Index Tester")
        .env("GIT_COMMITTER_EMAIL", "index@example.com")
        .envs(env.iter().copied())
        .output()
        .expect("spawn")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, &[], args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

fn set_time(path: &Path, secs: u64) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(at(secs))
        .unwrap();
}

/// `touched` has another time than its entry, `edited` other content as well,
/// `same` is as recorded.
fn repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "."]);
    for name in ["edited", "same", "touched"] {
        fs::write(root.join(name), format!("{name}\n")).unwrap();
        set_time(&root.join(name), MTIME);
    }
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "one"]);
    fs::write(root.join("edited"), "EDITED\n").unwrap();
    for name in ["edited", "touched"] {
        set_time(&root.join(name), MTIME + 7);
    }
    set_time(&root.join(".git/index"), MTIME + 9);
    dir
}

fn index_time(root: &Path) -> SystemTime {
    fs::metadata(root.join(".git/index"))
        .unwrap()
        .modified()
        .unwrap()
}

fn written(root: &Path) -> bool {
    index_time(root) != at(MTIME + 9)
}

/// The times git shows for the entries.
fn times(root: &Path) -> Vec<u64> {
    git(root, &["ls-files", "--debug"])
        .lines()
        .filter_map(|l| l.trim().strip_prefix("mtime: "))
        .map(|t| t.split(':').next().unwrap().parse().unwrap())
        .collect()
}

const EDITED: &str = " M edited\n";

#[test]
fn a_touched_file_gets_its_new_time_and_an_edited_one_does_not() {
    if !git_available() {
        return;
    }
    for program in ["git", ARKS] {
        let dir = repo();
        let root = dir.path();
        let tree = git(root, &["write-tree"]);
        set_time(&root.join(".git/index"), MTIME + 9);
        let out = run(program, root, &[], &["status", "--porcelain"]);
        assert_eq!(String::from_utf8_lossy(&out.stdout), EDITED, "{program}");
        assert!(written(root), "{program}");
        assert_eq!(times(root), [MTIME, MTIME, MTIME + 7], "{program}");
        assert_eq!(git(root, &["write-tree"]), tree, "{program}");
        // Nothing is left to renew.
        let before = index_time(root);
        let out = run(program, root, &[], &["status", "--porcelain"]);
        assert_eq!(String::from_utf8_lossy(&out.stdout), EDITED, "{program}");
        assert_eq!(index_time(root), before, "{program}");
    }
}

/// Entries as young as the index are read once, not at every `status`, and
/// an edit among them stays visible.
#[test]
fn young_entries_are_settled_by_one_status() {
    if !git_available() {
        return;
    }
    for program in ["git", ARKS] {
        let dir = repo();
        let root = dir.path();
        git(root, &["reset", "-q", "--hard"]);
        for name in ["edited", "same", "touched"] {
            set_time(&root.join(name), MTIME);
        }
        git(root, &["update-index", "-q", "--refresh"]);
        fs::write(root.join("edited"), "EDITED\n").unwrap();
        set_time(&root.join("edited"), MTIME);
        set_time(&root.join(".git/index"), MTIME);
        for _ in 0..2 {
            let out = run(program, root, &[], &["status", "--porcelain"]);
            assert_eq!(String::from_utf8_lossy(&out.stdout), EDITED, "{program}");
        }
        assert_ne!(index_time(root), at(MTIME), "{program}");
        assert_eq!(git(root, &["status", "--porcelain"]), EDITED, "{program}");
    }
}

#[test]
fn nothing_is_written_where_optional_locks_are_off() {
    if !git_available() {
        return;
    }
    type Off = (
        &'static [(&'static str, &'static str)],
        &'static [&'static str],
    );
    let as_git: [Off; 3] = [
        (&[], &["--no-optional-locks", "status"]),
        (&[("GIT_OPTIONAL_LOCKS", "0")], &["status"]),
        (&[("GIT_OPTIONAL_LOCKS", "false")], &["status"]),
    ];
    let only_arks: [Off; 2] = [
        (&[("ARKS_PROFILE", "agent")], &["status"]),
        (&[], &["status", "--no-optional-locks"]),
    ];
    let check = |program: &str, (env, args): Off| {
        let dir = repo();
        let out = run(program, dir.path(), env, args);
        assert!(out.status.success(), "{program} {env:?} {args:?}");
        assert!(!written(dir.path()), "{program} {env:?} {args:?}");
    };
    for off in as_git {
        check("git", off);
        check(ARKS, off);
    }
    for off in only_arks {
        check(ARKS, off);
    }
}

/// `status` neither waits for the lock nor mentions it, and leaves it alone.
#[test]
fn a_held_lock_ends_it_silently() {
    if !git_available() {
        return;
    }
    for program in ["git", ARKS] {
        let dir = repo();
        let lock = dir.path().join(".git/index.lock");
        fs::write(&lock, "held").unwrap();
        let out = run(program, dir.path(), &[], &["status", "--porcelain"]);
        assert!(out.status.success(), "{program}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), EDITED, "{program}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{program}");
        assert_eq!(fs::read_to_string(&lock).unwrap(), "held", "{program}");
        assert!(!written(dir.path()), "{program}");
    }
}

#[cfg(unix)]
#[test]
fn a_repository_that_cannot_be_written_is_shown_all_the_same() {
    use std::os::unix::fs::PermissionsExt;
    if !git_available() {
        return;
    }
    for program in ["git", ARKS] {
        let dir = repo();
        let git_dir = dir.path().join(".git");
        fs::set_permissions(&git_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let out = run(program, dir.path(), &[], &["status", "--porcelain"]);
        fs::set_permissions(&git_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(out.status.success(), "{program}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), EDITED, "{program}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{program}");
    }
}

#[test]
fn diff_and_describe_renew_it_as_well() {
    if !git_available() {
        return;
    }
    let commands: [&[&str]; 5] = [
        &["diff", "--name-only"],
        &["diff", "--name-only", "HEAD"],
        &["diff", "--name-only", "touched"],
        // The switches of `status` do not stop them.
        &["--no-optional-locks", "diff", "--name-only"],
        &["describe", "--always", "--dirty"],
    ];
    for program in ["git", ARKS] {
        for args in commands {
            let dir = repo();
            let root = dir.path();
            assert!(run(program, root, &[], args).status.success(), "{args:?}");
            assert_eq!(times(root)[2], MTIME + 7, "{program} {args:?}");
        }
        for args in [&["diff", "--cached"][..], &["diff", "HEAD", "HEAD"]] {
            let dir = repo();
            assert!(run(program, dir.path(), &[], args).status.success());
            assert!(!written(dir.path()), "{program} {args:?}");
        }
        let dir = repo();
        let root = dir.path();
        git(root, &["config", "diff.autoRefreshIndex", "false"]);
        assert!(run(program, root, &[], &["diff"]).status.success());
        assert!(!written(root), "{program}");
    }
    let dir = repo();
    let agent = [("ARKS_PROFILE", "agent")];
    for args in [&["diff"][..], &["describe", "--always", "--dirty"]] {
        assert!(run(ARKS, dir.path(), &agent, args).status.success());
        assert!(!written(dir.path()), "{args:?}");
    }
}

/// They have the lock of the index anyway. The switch of `status` does not keep them from it.
#[test]
fn commands_that_hold_the_lock_renew_it_too() {
    if !git_available() {
        return;
    }
    let commands = [
        "commit -q --allow-empty -m two",
        "commit -q --amend -m two",
        "commit -m two",
        "commit --dry-run",
        "reset -q",
        "reset",
        "reset -q HEAD~1",
        "reset -q -- same",
        "checkout -q other",
        "checkout -q -b new",
        "checkout -q --detach",
        "switch -q other",
        "stash -q",
        "stash create",
        "rebase -q other",
        "cherry-pick -n HEAD",
        "revert --no-edit HEAD",
    ];
    // These leave the index as it is.
    let others = [
        "switch -q -c new",
        "reset -q --no-refresh",
        "reset -q --soft HEAD~1",
    ];
    let time_after = |program: &str, command: &str| {
        let dir = repo();
        let root = dir.path();
        git(root, &["branch", "other"]);
        fs::write(root.join("new"), "new\n").unwrap();
        git(root, &["add", "new"]);
        git(root, &["commit", "-q", "-m", "new"]);
        // An edit stops the rebase only.
        fs::write(root.join("edited"), "edited\n").unwrap();
        set_time(&root.join("edited"), MTIME);
        set_time(&root.join(".git/index"), MTIME + 9);
        let args: Vec<&str> = command.split(' ').collect();
        let out = run(program, root, &[("GIT_OPTIONAL_LOCKS", "0")], &args);
        (out.status.code(), times(root).last().copied())
    };
    for command in commands {
        let renewed = time_after("git", command);
        assert_eq!(renewed.1, Some(MTIME + 7), "git {command}");
        assert_eq!(time_after(ARKS, command), renewed, "{command}");
    }
    for command in others {
        assert_eq!(
            time_after(ARKS, command),
            time_after("git", command),
            "{command}"
        );
    }
}

/// An index that is a symbolic link is one afterwards, and no lock stays.
#[cfg(unix)]
#[test]
fn an_index_that_is_a_link_stays_one() {
    if !git_available() {
        return;
    }
    let commands = [
        "status --porcelain",
        "diff --name-only",
        "describe --always --dirty",
        "commit -q --allow-empty -m two",
        "checkout -q -b new",
        "checkout -q --detach",
    ];
    for command in commands {
        for program in ["git", ARKS] {
            let dir = repo();
            let index = dir.path().join(".git/index");
            let target = dir.path().join(".git/elsewhere");
            fs::rename(&index, &target).unwrap();
            std::os::unix::fs::symlink("elsewhere", &index).unwrap();
            let args: Vec<&str> = command.split(' ').collect();
            let out = run(program, dir.path(), &[], &args);
            assert!(out.status.success(), "{program} {command}");
            assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{command}");
            let to = fs::read_link(&index).ok();
            assert_eq!(to.as_deref(), Some(Path::new("elsewhere")), "{command}");
            for name in ["index.lock", "elsewhere.lock"] {
                let lock = dir.path().join(".git").join(name);
                assert!(!lock.exists(), "{program} {command}: {name}");
            }
            let shown = git(dir.path(), &["status", "--porcelain"]);
            assert_eq!(shown, EDITED, "{program} {command}");
        }
    }
}

/// Only the change time of the file is new, as after a `chmod` there and back.
#[cfg(unix)]
#[test]
fn a_branch_change_renews_the_change_time() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if !git_available() {
        return;
    }
    let commands = [
        "checkout -q other",
        "checkout -q here",
        "checkout -q -b new",
        "checkout -q --detach other",
        "switch -q other",
        "switch -q -c new other",
    ];
    let runs: Vec<_> = commands
        .iter()
        .flat_map(|command| ["git", ARKS].map(|program| (program, command, repo())))
        .collect();
    for (_, _, dir) in &runs {
        let root = dir.path();
        git(root, &["update-index", "-q", "--refresh"]);
        git(root, &["branch", "other"]);
        git(root, &["checkout", "-q", "-b", "here"]);
        fs::write(root.join("new"), "new\n").unwrap();
        git(root, &["add", "new"]);
        git(root, &["commit", "-q", "-m", "new"]);
    }
    // Another second than the one in the index.
    std::thread::sleep(Duration::from_millis(1100));
    for (program, command, dir) in &runs {
        let root = dir.path();
        for mode in [0o600, 0o644] {
            let mode = fs::Permissions::from_mode(mode);
            fs::set_permissions(root.join("same"), mode).unwrap();
        }
        let args: Vec<&str> = command.split(' ').collect();
        assert!(run(program, root, &[], &args).status.success(), "{command}");
        let shown = git(root, &["ls-files", "--debug", "same"]);
        let changed = fs::metadata(root.join("same")).unwrap().ctime();
        let is_new = shown.contains(&format!("ctime: {changed}:"));
        assert!(is_new, "{program} {command}: {changed}\n{shown}");
    }
}

#[test]
fn a_switch_that_is_no_boolean_stops_status_only() {
    if !git_available() {
        return;
    }
    let env = [("GIT_OPTIONAL_LOCKS", "maybe")];
    for program in ["git", ARKS] {
        let dir = repo();
        let out = run(program, dir.path(), &env, &["status"]);
        assert_eq!(out.status.code(), Some(128), "{program}");
        assert!(!written(dir.path()), "{program}");
        let out = run(program, dir.path(), &env, &["diff", "--quiet"]);
        assert_eq!(out.status.code(), Some(1), "{program}");
    }
}

/// A file from the second in which the index is written can be edited again without another time or
/// size: the next command has to see that.
#[test]
fn an_edit_right_after_the_write_stays_visible() {
    if !git_available() {
        return;
    }
    for first in [
        &["status"][..],
        &["diff"],
        &["reset", "-q"],
        &["commit", "-q", "--allow-empty", "-m", "two"],
    ] {
        let dir = repo();
        let root = dir.path();
        git(root, &["reset", "-q", "--hard"]);
        let touched = root.join("touched");
        fs::write(&touched, "touched\n").unwrap();
        let time = fs::metadata(&touched).unwrap().modified().unwrap();
        assert!(run(ARKS, root, &[], first).status.success());
        fs::write(&touched, "TOUCHED\n").unwrap();
        let file = fs::File::options().write(true).open(&touched).unwrap();
        file.set_modified(time).unwrap();
        for program in [ARKS, "git"] {
            let out = run(program, root, &[], &["status", "--porcelain"]);
            let out = String::from_utf8_lossy(&out.stdout).into_owned();
            assert_eq!(out, " M touched\n", "{program} after {first:?}");
        }
    }
}

/// With `core.autocrlf` a file with other line ends has the content of its entry. Its size says
/// that it was edited, so its record stays and it stays listed.
#[test]
fn a_file_with_other_line_ends_keeps_its_record() {
    if !git_available() {
        return;
    }
    for program in ["git", ARKS] {
        for command in [
            &["status"][..],
            &["diff"],
            &["reset", "-q"],
            &["reset", "-q", "HEAD"],
            &["commit", "-q", "--allow-empty", "-m", "two"],
        ] {
            let dir = repo();
            let root = dir.path();
            git(root, &["reset", "-q", "--hard"]);
            git(root, &["config", "core.autocrlf", "input"]);
            fs::write(root.join("same"), "same\r\n").unwrap();
            set_time(&root.join("same"), MTIME + 7);
            assert!(run(program, root, &[], command).status.success());
            for shown_by in ["git", ARKS] {
                let out = run(shown_by, root, &[], &["status", "--porcelain"]);
                let out = String::from_utf8_lossy(&out.stdout).into_owned();
                assert_eq!(out, " M same\n", "{shown_by} after {program} {command:?}");
            }
        }
    }
}
