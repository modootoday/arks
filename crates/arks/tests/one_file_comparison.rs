//! Whether a file is the one of its entry: size, second of the change, number and owner, as
//! `core.trustCtime` and `core.checkStat` say, and the content where these do not tell.
//!
//! <https://git-scm.com/docs/git-config#Documentation/git-config.txt-coretrustctime>
//! <https://git-scm.com/docs/racy-git>
#![cfg(unix)]

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

const OLD: u64 = 1_600_000_000;

fn git(dir: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code().unwrap_or(-1), text)
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let (code, text) = git(dir, args);
    assert_eq!(code, 0, "{args:?}");
    text
}

fn set_time(path: &Path, seconds: u64, nanos: u32) {
    let time = SystemTime::UNIX_EPOCH + Duration::new(seconds, nanos);
    let file = std::fs::File::options().write(true).open(path);
    file.unwrap().set_modified(time).unwrap();
}

fn text(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

/// `f` and `other` of an old second. `side` has another `f`, `ahead` one more file.
fn repository(dir: &Path, settings: &[&str]) {
    ok(dir, &["init", "-q", "-b", "main"]);
    for setting in settings {
        let (key, value) = setting.split_once('=').unwrap();
        ok(dir, &["config", key, value]);
    }
    std::fs::write(dir.join("f"), "one\n2\n3\n4\n5\n6\n").unwrap();
    std::fs::write(dir.join("other"), "o\n").unwrap();
    ok(dir, &["add", "f", "other"]);
    ok(dir, &["commit", "-qm", "base"]);
    ok(dir, &["checkout", "-q", "-b", "side"]);
    std::fs::write(dir.join("f"), "one\n2\n3\n4\n5\nside\n").unwrap();
    ok(dir, &["commit", "-qam", "side"]);
    ok(dir, &["checkout", "-q", "-b", "ahead", "main"]);
    std::fs::write(dir.join("a"), "a\n").unwrap();
    ok(dir, &["add", "a"]);
    ok(dir, &["commit", "-qm", "ahead"]);
    ok(dir, &["checkout", "-q", "main"]);
    set_time(&dir.join("f"), OLD, 0);
    set_time(&dir.join("other"), OLD, 0);
    ok(dir, &["update-index", "-q", "--refresh"]);
}

/// Change `path` until its ctime is in a later second than `before`. A wait of fixed length is
/// not enough: a clock that is set back meanwhile leaves the ctime in the same second.
fn change_later(path: &Path, before: i64, change: impl Fn()) {
    loop {
        change();
        if ctime(path) > before {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn ctime(path: &Path) -> i64 {
    std::fs::metadata(path).unwrap().ctime()
}

/// Edit `f` a second later, with the same size and the old time. Only the time that the system
/// keeps shows it.
fn hide_an_edit(dir: &Path) {
    let f = dir.join("f");
    change_later(&f, ctime(&f), || {
        std::fs::write(&f, "two\n2\n3\n4\n5\n6\n").unwrap();
        set_time(&f, OLD, 0);
    });
}

/// Every command sees the edit by the time that the system keeps, and none writes over it.
#[test]
fn an_edit_with_its_old_time_is_seen() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir, &[]);
    hide_an_edit(dir);
    assert_eq!(ok(dir, &["status", "--porcelain"]), " M f\n");
    assert_eq!(ok(dir, &["diff", "--name-only"]), "f\n");
    assert_eq!(ok(dir, &["ls-files", "-m"]), "f\n");
    assert_eq!(ok(dir, &["diff-files", "--name-only"]), "f\n");
    for (args, code) in [
        (&["merge", "-q", "side"][..], 1),
        (&["cherry-pick", "side"], 128),
        (&["checkout", "-q", "side"], 1),
        (&["reset", "-q", "--keep", "side"], 128),
        (&["rebase", "-q", "side"], 1),
        (&["pull", "-q", ".", "side"], 1),
        (&["rm", "-q", "f"], 1),
    ] {
        assert_eq!(git(dir, args).0, code, "{args:?}");
        assert!(text(dir, "f").starts_with("two\n"), "{args:?}");
    }
    ok(dir, &["checkout", "-q", "ahead"]);
    assert!(text(dir, "f").starts_with("two\n"), "checkout");
    ok(dir, &["commit", "-qam", "edit"]);
    assert!(ok(dir, &["show", "HEAD:f"]).starts_with("two\n"));
}

/// `git add` and `git stash push` take the edit too.
#[test]
fn an_edit_with_its_old_time_is_staged_and_stashed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir, &[]);
    hide_an_edit(dir);
    ok(dir, &["stash", "push", "-q"]);
    assert!(text(dir, "f").starts_with("one\n"));
    ok(dir, &["stash", "pop", "-q"]);
    assert!(text(dir, "f").starts_with("two\n"));
    ok(dir, &["add", "f"]);
    assert!(ok(dir, &["show", ":f"]).starts_with("two\n"));
}

/// Where that time does not count, git takes the file as unchanged.
#[test]
fn the_settings_say_what_counts() {
    for setting in ["core.trustCtime=false", "core.checkStat=minimal"] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        repository(dir, &[setting]);
        hide_an_edit(dir);
        assert_eq!(ok(dir, &["status", "--porcelain"]), "", "{setting}");
        assert_eq!(ok(dir, &["diff", "--name-only"]), "", "{setting}");
        assert_eq!(ok(dir, &["ls-files", "-m"]), "", "{setting}");
    }
}

/// Another file with the size and the time of the old one: its number shows it. With
/// `core.checkStat=minimal` the number does not count.
#[test]
fn another_file_in_its_place() {
    for (setting, shown) in [
        ("core.trustCtime=false", " M f\n"),
        ("core.checkStat=minimal", ""),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        repository(dir, &[setting]);
        let (f, new) = (dir.join("f"), dir.join("new"));
        std::fs::write(&new, "two\n2\n3\n4\n5\n6\n").unwrap();
        change_later(&new, ctime(&f), || set_time(&new, OLD, 0));
        std::fs::rename(&new, &f).unwrap();
        assert_eq!(ok(dir, &["status", "--porcelain"]), shown, "{setting}");
    }
}

/// Only whole seconds are compared, and the content of a file from the second of the index is.
#[test]
fn an_edit_from_the_second_of_the_index_is_compared_by_its_content() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir, &["core.trustCtime=false"]);
    std::fs::write(dir.join("f"), "two\n2\n3\n4\n5\n6\n").unwrap();
    set_time(&dir.join("f"), OLD, 500);
    set_time(&dir.join(".git/index"), OLD, 900);
    assert_eq!(ok(dir, &["status", "--porcelain"]), " M f\n");
    assert_eq!(ok(dir, &["diff", "--name-only"]), "f\n");
}

/// The same second and no edit: nothing is named.
#[test]
fn an_unchanged_file_from_the_second_of_the_index_is_not_named() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir, &[]);
    set_time(&dir.join(".git/index"), OLD, 0);
    assert_eq!(ok(dir, &["diff-files", "--name-only"]), "");
    assert_eq!(ok(dir, &["ls-files", "-m"]), "");
    assert_eq!(ok(dir, &["diff", "--name-only"]), "");
}

/// A file with other line ends than its blob is the same one after the conversion.
#[test]
fn a_file_is_compared_as_it_would_be_stored() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir, &["core.autocrlf=true"]);
    std::fs::write(dir.join("f"), "one\r\n2\r\n3\r\n4\r\n5\r\n6\r\n").unwrap();
    assert_eq!(ok(dir, &["ls-files", "-m"]), "");
    assert_eq!(ok(dir, &["update-index", "--refresh"]), "");
    assert_eq!(ok(dir, &["diff-files", "--name-only"]), "");
    assert_eq!(ok(dir, &["checkout", "-q", "side"]), "");
}

/// The index has no size for a file that was edited in its second. A file that is emptied then
/// has the size 0 too, and is no unchanged file.
#[test]
fn an_emptied_file_is_not_an_entry_without_size() {
    const LATER: u64 = 2_000_000_000;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir, &["core.trustCtime=false"]);
    let write = |content: &str| {
        std::fs::write(dir.join("f"), content).unwrap();
        set_time(&dir.join("f"), LATER, 0);
    };
    write("abc\n");
    ok(dir, &["add", "f"]);
    write("two\n");
    std::fs::write(dir.join("other"), "other\n").unwrap();
    ok(dir, &["add", "other"]);
    write("");
    set_time(&dir.join(".git/index"), LATER + 10, 0);
    assert_eq!(ok(dir, &["diff-files", "--name-only"]), "f\n");
    assert_eq!(ok(dir, &["ls-files", "-m"]), "f\n");
    assert_eq!(ok(dir, &["diff", "--name-only"]), "f\n");
    assert_eq!(ok(dir, &["status", "--porcelain"]), "MM f\nM  other\n");
    assert_ne!(git(dir, &["checkout", "-q", "side"]).0, 0);
    assert_eq!(text(dir, "f"), "");
    ok(dir, &["commit", "-qam", "emptied"]);
    assert_eq!(ok(dir, &["show", "HEAD:f"]), "");
}

/// A file that cannot be read counts as changed, and stops neither `status` nor `ls-files`.
#[test]
fn a_file_that_cannot_be_read_is_named() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir, &[]);
    let mode = |mode| std::fs::Permissions::from_mode(mode);
    let f = dir.join("f");
    change_later(&f, ctime(&f), || {
        std::fs::set_permissions(&f, mode(0)).unwrap();
    });
    if std::fs::read(dir.join("f")).is_ok() {
        return; // This user may read every file.
    }
    assert_eq!(ok(dir, &["status", "--porcelain"]), " M f\n");
    assert_eq!(ok(dir, &["ls-files", "-m"]), "f\n");
    for command in ["diff-files", "diff"] {
        assert_eq!(ok(dir, &[command, "--name-only"]), "f\n");
        for form in ["-p", "--stat"] {
            // No patch that takes the lines of the file away.
            assert_eq!(git(dir, &[command, form]), (128, String::new()), "{form}");
        }
    }
    assert_eq!(git(dir, &["checkout", "-q", "side"]).0, 1);
    assert_ne!(git(dir, &["commit", "-qam", "x"]).0, 0);
    std::fs::set_permissions(dir.join("f"), mode(0o644)).unwrap();
    assert!(text(dir, "f").starts_with("one\n"));
}
