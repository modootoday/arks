//! Commands take `.git/index.lock` before they read the index. Of two at the same time each one
//! takes effect or ends with an error, and beside a lock of another command nothing changes.
//! `reset` reads the index first and takes the lock then, as git does.
//!
//! Git behaviour: <https://git-scm.com/docs/api-lockfile>, and git 2.56.1.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn command(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid");
    command
}

fn run(dir: &Path, line: &str) -> Output {
    let args = line.split_whitespace();
    command(dir).args(args).output().unwrap()
}

fn ok(dir: &Path, line: &str) -> String {
    let out = run(dir, line);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{line}: {error}");
    String::from_utf8(out.stdout).unwrap()
}

fn write(dir: &Path, name: &str, text: &str) {
    fs::write(dir.join(name), text).unwrap();
}

/// What a command could change: `HEAD`, refs, the index, the files, and what a stop leaves.
fn state(dir: &Path) -> String {
    let mut text = String::new();
    for line in ["rev-parse HEAD", "for-each-ref", "ls-files -s", "status -s"] {
        text += &ok(dir, line);
    }
    text += &fs::read_to_string(dir.join(".git/HEAD")).unwrap();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        if entry.file_type().unwrap().is_file() {
            let bytes = fs::read(entry.path()).unwrap();
            text += &format!("{:?} {bytes:?}\n", entry.file_name());
        }
    }
    let mut left: Vec<String> = fs::read_dir(dir.join(".git"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("rebase") || name.contains("MERGE") || name == "sequencer")
        .collect();
    left.sort();
    text + &left.join(" ")
}

const EMPTY: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";

/// Commands and the status that they end with beside a lock of another command.
const ROWS: &[(&str, i32)] = &[
    ("add e", 128),
    ("add -n e", 128),
    ("add -A", 128),
    ("rm -q b", 128),
    ("rm -n b", 128),
    ("mv b c", 128),
    ("mv -n b c", 128),
    ("update-index e", 128),
    ("reset", 128),
    ("reset -q -- s", 128),
    ("reset --hard", 128),
    ("reset --keep HEAD~1", 128),
    ("reset --merge HEAD~1", 128),
    ("restore e", 128),
    ("restore --staged s", 128),
    ("checkout -- e", 128),
    ("checkout HEAD -- s", 128),
    ("checkout side", 128),
    ("checkout", 128),
    ("checkout -f", 128),
    ("checkout -b new side", 128),
    ("checkout -b new main", 128),
    ("checkout -q -b new", 128),
    ("checkout main", 128),
    ("checkout --detach", 128),
    ("checkout --orphan new", 128),
    ("switch side", 128),
    ("switch --orphan new", 128),
    ("apply --cached .git/patch", 128),
    ("apply --index .git/patch", 128),
    ("stash", 1),
    ("stash -- e", 1),
    ("stash push", 128),
    ("stash save", 128),
    ("stash push -- e", 128),
    ("stash create", 128),
    ("stash apply", 128),
    ("stash pop", 128),
    ("read-tree HEAD", 128),
    ("read-tree -m -u HEAD side", 128),
    ("write-tree", 128),
    ("checkout-index -u -a -f", 128),
    ("sparse-checkout set d", 128),
    ("sparse-checkout disable", 128),
    ("commit -m x", 128),
    ("commit -a -m x", 128),
    ("commit -m x -- e", 128),
    ("commit --amend --no-edit", 128),
];

/// The same from a tree without changes. git 2.43.0 ends some of them with 1.
const CLEAN_ROWS: &[(&str, i32)] = &[
    ("merge side", 128),
    ("merge --squash side", 128),
    ("merge ahead", 1),
    ("cherry-pick side", 128),
    ("cherry-pick -n side", 128),
    ("revert --no-edit HEAD", 128),
    ("rebase side", 1),
    ("pull -q --no-rebase . side", 128),
    ("stash branch new", 128),
    ("commit --allow-empty -m x", 128),
];

/// `main` with two commits; `side` left it at the first, `ahead` goes on from it.
fn branches(dir: &Path) {
    ok(dir, "init -q -b main .");
    for name in ["a", "b", "e", "s"] {
        write(dir, name, "1\n");
    }
    ok(dir, "add .");
    ok(dir, "commit -q -m one");
    ok(dir, "checkout -q -b side");
    write(dir, "b", "side\n");
    ok(dir, "commit -q -a -m side");
    ok(dir, "checkout -q main");
    write(dir, "a", "2\n");
    ok(dir, "commit -q -a -m two");
    ok(dir, "checkout -q -b ahead");
    write(dir, "b", "ahead\n");
    ok(dir, "commit -q -a -m ahead");
    ok(dir, "checkout -q main");
    write(dir, "e", "stashed\n");
    ok(dir, "stash -q");
    let patch = "--- a/b\n+++ b/b\n@@ -1 +1 @@\n-1\n+patched\n";
    write(dir, ".git/patch", patch);
}

#[test]
fn beside_a_lock_of_another_command_nothing_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    branches(dir);
    let lock = dir.join(".git/index.lock");
    let check = |rows: &[(&str, i32)]| {
        let before = state(dir);
        for (line, status) in rows {
            fs::write(&lock, "another").unwrap();
            let out = run(dir, line);
            let error = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(out.status.code(), Some(*status), "{line}: {error}");
            let words = "index.lock': File exists.\n\nAnother git process seems";
            assert!(error.contains(words), "{line}: {error}");
            assert!(!error.contains('\\'), "{line}, the path: {error}");
            assert_eq!(fs::read(&lock).unwrap(), b"another", "{line}");
            fs::remove_file(&lock).unwrap();
            assert_eq!(state(dir), before, "{line}");
        }
    };
    check(CLEAN_ROWS);
    write(dir, "e", "edited\n");
    write(dir, "s", "staged\n");
    ok(dir, "add s");
    check(ROWS);
    // These write no index, or only when they can.
    for line in [
        "status -s",
        "diff",
        "checkout -b name",
        "switch -q -c other",
        "switch -f -c forced",
        "switch --detach",
        "reset --soft HEAD",
        "update-index --no-split-index",
        "update-index --no-untracked-cache",
        "update-index --no-fsmonitor",
    ] {
        fs::write(&lock, "another").unwrap();
        ok(dir, line);
        fs::remove_file(&lock).unwrap();
    }
}

/// Which comes first shows with a broken index beside a lock: `reset` reads the index and names
/// that, the others take the lock and name that.
#[test]
fn reset_reads_the_index_before_it_takes_the_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    branches(dir);
    let (index, lock) = (dir.join(".git/index"), dir.join(".git/index.lock"));
    let whole = fs::read(&index).unwrap();
    let head = ok(dir, "rev-parse HEAD");
    let rows = [
        ("reset", true),
        ("reset HEAD~1", true),
        ("reset -N", true),
        ("reset -- a", true),
        ("reset HEAD~1 -- a", true),
        ("reset --hard", true),
        ("reset --hard HEAD~1", true),
        ("reset --keep HEAD~1", true),
        ("reset --merge HEAD~1", true),
        ("rm --cached a", false),
        ("add a", false),
    ];
    for (line, reads_first) in rows {
        fs::write(&index, "DIRC, and nothing that an index has").unwrap();
        fs::write(&lock, "another").unwrap();
        let out = run(dir, line);
        let error = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success(), "{line}");
        assert_eq!(
            !error.contains("index.lock"),
            reads_first,
            "{line}: {error}"
        );
        assert_eq!(fs::read(&lock).unwrap(), b"another", "{line}");
        fs::remove_file(&lock).unwrap();
        let left = fs::read(&index).unwrap();
        assert_eq!(left, b"DIRC, and nothing that an index has", "{line}");
        fs::write(&index, &whole).unwrap();
        assert_eq!(ok(dir, "rev-parse HEAD"), head, "{line}");
    }
}

/// What `update-index` says beside a lock, and with which status it ends. It reads on, and ends
/// with 128 when it would have to write.
#[test]
fn update_index_needs_the_lock_only_to_write() {
    let set_time = |path: &Path, seconds: u64| {
        let file = fs::File::options().write(true).open(path).unwrap();
        let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
        file.set_modified(time).unwrap();
    };
    // Long ago; another day of that time; and later than every index of this test.
    let (old, other, late) = (1_000_000_000, 1_000_086_400, 4_000_000_000);
    let lines = [
        "update-index --refresh",
        "update-index -q --refresh",
        "update-index --really-refresh",
        "update-index a",
        "update-index --show-index-version",
    ];
    let needs = "b: needs update\n";
    let none = (0, "");
    // The state of the files, and per line the status and the output.
    let rows = [
        ("nothing", [none, none, none, none]),
        ("time", [(128, ""), (128, ""), (128, ""), (128, "")]),
        ("edit", [(1, needs), none, (128, needs), none]),
        ("gone", [(1, needs), none, (1, needs), none]),
        ("both", [(128, needs), (128, ""), (128, needs), (128, "")]),
        ("young", [(128, ""), (128, ""), (128, ""), none]),
    ];
    for (name, expected) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        ok(dir, "init -q -b main .");
        for file in ["a", "b"] {
            write(dir, file, "1\n");
            let time = if name == "young" { late } else { old };
            set_time(&dir.join(file), time);
        }
        ok(dir, "add .");
        if name == "time" || name == "both" {
            set_time(&dir.join("a"), other);
        }
        if name == "edit" || name == "both" {
            write(dir, "b", "22\n");
        }
        if name == "gone" {
            fs::remove_file(dir.join("b")).unwrap();
        }
        let (index, lock) = (dir.join(".git/index"), dir.join(".git/index.lock"));
        let before = fs::read(&index).unwrap();
        fs::write(&lock, "another").unwrap();
        for (line, (status, text)) in lines.iter().zip(expected.into_iter().chain([(0, "2\n")])) {
            let out = run(dir, line);
            let error = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(status), "{name}, {line}: {error}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), text, "{name}, {line}");
            let speaks = status == 128 && !line.contains("-q");
            let words = "index.lock': File exists.";
            assert_eq!(error.contains(words), speaks, "{name}, {line}: {error}");
            assert_eq!(error.is_empty(), !speaks, "{name}, {line}: {error}");
        }
        assert_eq!(fs::read(&lock).unwrap(), b"another", "{name}");
        assert_eq!(fs::read(&index).unwrap(), before, "{name}");
        fs::remove_file(&lock).unwrap();
        // With the lock the new time is written, and then there is nothing left to write.
        if name == "time" {
            ok(dir, lines[0]);
            assert_ne!(fs::read(&index).unwrap(), before);
            fs::write(&lock, "another").unwrap();
            ok(dir, lines[0]);
        }
    }
}

#[test]
fn am_beside_a_lock_stops_at_its_first_patch() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    branches(dir);
    ok(dir, "format-patch -q -1 -o .git/patches side");
    let patch = fs::read_dir(dir.join(".git/patches")).unwrap().next();
    let line = format!(
        "am .git/patches/{}",
        patch.unwrap().unwrap().file_name().to_string_lossy()
    );
    let before = state(dir);
    let lock = dir.join(".git/index.lock");
    fs::write(&lock, "another").unwrap();
    assert_eq!(run(dir, &line).status.code(), Some(128));
    assert_eq!(fs::read(&lock).unwrap(), b"another");
    fs::remove_file(&lock).unwrap();
    // The patches wait, as with git; nothing of them is there.
    assert_eq!(state(dir), format!("{before}rebase-apply"));
    ok(dir, "am --abort");
    assert_eq!(state(dir), before);
}

/// The index of `dir` with an extension that arks does not write, as git leaves it.
fn add_extension(dir: &Path, signature: &str) {
    let path = dir.join(".git/index");
    let mut bytes = fs::read(&path).unwrap();
    bytes.truncate(bytes.len() - 20);
    let data = match signature {
        // An untracked cache without a directory: the name of the system, twice the times of a
        // file and the flags, two hashes, the name of the ignore files, and the count.
        "UNTR" => [&b"\x02x\0"[..], &[0; 76], &[0; 40], b".gitignore\0", b"\0"].concat(),
        // Version 2, a token, and a bitmap of no entries.
        _ => [
            &2u32.to_be_bytes()[..],
            b"t\0",
            &20u32.to_be_bytes(),
            &[0; 20],
        ]
        .concat(),
    };
    bytes.extend_from_slice(signature.as_bytes());
    bytes.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    bytes.extend_from_slice(&data);
    let sum = arks_hash::hash_container_bytes(arks_hash::ObjectFormat::Sha1, &bytes);
    bytes.extend_from_slice(sum.as_bytes());
    fs::write(&path, bytes).unwrap();
}

/// What `add -N` leaves is still to be staged, also when the file is empty.
#[test]
fn update_index_stages_a_file_that_was_only_announced() {
    for text in ["", "x\n"] {
        for seconds in [1_000_000_000, 4_000_000_000] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            ok(dir, "init -q -b main .");
            write(dir, "e", text);
            let file = fs::File::options().write(true).open(dir.join("e"));
            let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
            file.unwrap().set_modified(time).unwrap();
            ok(dir, "add -N e");
            let lock = dir.join(".git/index.lock");
            fs::write(&lock, "another").unwrap();
            assert_eq!(run(dir, "update-index e").status.code(), Some(128));
            fs::remove_file(&lock).unwrap();
            assert_eq!(ok(dir, "ls-files -s e").split(' ').nth(1), Some(EMPTY));
            ok(dir, "update-index e");
            let tree = ok(dir, "write-tree");
            let staged = ok(dir, &format!("ls-tree --name-only {tree}"));
            assert_eq!(staged, "e\n", "{text:?}, {seconds}");
            assert_eq!(ok(dir, "cat-file -p :e"), text);
        }
    }
}

/// `update-index` does not look at the file of a marked entry and needs no lock for it.
#[test]
fn update_index_leaves_a_marked_entry_alone() {
    let rows = [
        ("--assume-unchanged", "edited", "a", "h a\n"),
        ("--assume-unchanged", "same", "a", "h a\n"),
        ("--assume-unchanged", "edited", "--remove a", "h a\n"),
        ("--assume-unchanged", "gone", "--remove a", ""),
        ("--skip-worktree", "edited", "a", "S a\n"),
        ("--skip-worktree", "same", "a", "S a\n"),
        ("--skip-worktree", "gone", "a", "S a\n"),
        ("--skip-worktree", "edited", "--remove a", ""),
        ("--skip-worktree", "gone", "--remove a", ""),
        (
            "--skip-worktree",
            "gone",
            "--ignore-skip-worktree-entries --remove a",
            "S a\n",
        ),
    ];
    for (mark, file, args, left) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        ok(dir, "init -q -b main .");
        write(dir, "a", "1\n");
        ok(dir, "add a");
        ok(dir, &format!("update-index {mark} a"));
        match file {
            "edited" => write(dir, "a", "22\n"),
            "gone" => fs::remove_file(dir.join("a")).unwrap(),
            _ => {}
        }
        let blob = ok(dir, "ls-files -s");
        let lock = dir.join(".git/index.lock");
        fs::write(&lock, "another").unwrap();
        let line = format!("update-index {args}");
        let what = format!("{mark}, {file}, {line}");
        let status = if left.is_empty() { 128 } else { 0 };
        assert_eq!(run(dir, &line).status.code(), Some(status), "{what}");
        fs::remove_file(&lock).unwrap();
        ok(dir, &line);
        assert_eq!(ok(dir, "ls-files -v"), left, "{what}");
        if !left.is_empty() {
            assert_eq!(ok(dir, "ls-files -s"), blob, "{what}");
        }
    }
}

/// The other ways of `update-index` to a marked entry.
#[test]
fn update_index_sets_the_mode_of_a_marked_entry() {
    let skip = "--skip-worktree";
    let assume = "--assume-unchanged";
    let rows = [
        (skip, "edited", "--chmod=+x a", 0, "S a\n", "100755"),
        (skip, "gone", "--chmod=+x a", 0, "S a\n", "100755"),
        (assume, "edited", "--chmod=+x a", 0, "h a\n", "100755"),
        (skip, "edited", "--again", 0, "S a\n", "100644"),
        (assume, "edited", "--again", 0, "h a\n", "100644"),
        (skip, "edited", "--remove --again", 0, "", ""),
        (assume, "gone", "a", 128, "h a\n", "100644"),
    ];
    for (mark, file, args, status, left, mode) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        ok(dir, "init -q -b main .");
        write(dir, "a", "1\n");
        ok(dir, "add a");
        ok(dir, &format!("update-index {mark} a"));
        let staged = ok(dir, "ls-files -s");
        match file {
            "gone" => fs::remove_file(dir.join("a")).unwrap(),
            _ => write(dir, "a", "22\n"),
        }
        let what = format!("{mark}, {file}, update-index {args}");
        let out = run(dir, &format!("update-index {args}"));
        assert_eq!(out.status.code(), Some(status), "{what}");
        assert_eq!(ok(dir, "ls-files -v"), left, "{what}");
        if !left.is_empty() {
            let wanted = staged.replacen("100644", mode, 1);
            assert_eq!(ok(dir, "ls-files -s"), wanted, "{what}");
        }
    }
}

/// `--really-refresh` clears the mark of a file that was edited, and only that one.
#[test]
fn really_refresh_clears_a_wrong_mark() {
    let late = std::time::UNIX_EPOCH + Duration::from_secs(4_000_000_000);
    let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    // mark, time when staged, what happens to the file, status, status beside the lock, mark left
    let rows = [
        ("--assume-unchanged", old, "nothing", 0, 0, "h a\n"),
        ("--assume-unchanged", old, "touched", 0, 128, "h a\n"),
        ("--assume-unchanged", old, "edited", 1, 128, "H a\n"),
        ("--assume-unchanged", old, "gone", 1, 1, "h a\n"),
        ("--assume-unchanged", late, "nothing", 0, 128, "h a\n"),
        ("--assume-unchanged", late, "gone", 1, 128, "h a\n"),
        ("--skip-worktree", old, "edited", 0, 0, "S a\n"),
        ("--skip-worktree", late, "edited", 0, 128, "S a\n"),
    ];
    for (mark, time, file, status, beside, left) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        ok(dir, "init -q -b main .");
        write(dir, "a", "1\n");
        let set_time = |time| {
            let a = fs::File::options().write(true).open(dir.join("a"));
            a.unwrap().set_modified(time).unwrap();
        };
        set_time(time);
        ok(dir, "add a");
        ok(dir, &format!("update-index {mark} a"));
        match file {
            "touched" => set_time(time + Duration::from_secs(86_400)),
            "edited" => write(dir, "a", "22\n"),
            "gone" => fs::remove_file(dir.join("a")).unwrap(),
            _ => {}
        }
        let what = format!("{mark}, {file}, late: {}", time == late);
        let lock = dir.join(".git/index.lock");
        fs::write(&lock, "another").unwrap();
        let out = run(dir, "update-index --really-refresh");
        assert_eq!(out.status.code(), Some(beside), "beside a lock: {what}");
        fs::remove_file(&lock).unwrap();
        let out = run(dir, "update-index --really-refresh");
        assert_eq!(out.status.code(), Some(status), "{what}");
        assert_eq!(ok(dir, "ls-files -v"), left, "{what}");
    }
}

/// What `--refresh` says about entries that have no times of their own, with and without the lock.
#[test]
fn refresh_of_submodules_conflicts_and_announced_files() {
    // options, then the status without the lock, beside it, and whether a line is printed
    type Row = (&'static str, i32, i32, bool);
    let same: &[Row] = &[
        ("--refresh", 0, 0, false),
        ("--really-refresh", 0, 0, false),
        ("-q --refresh", 0, 0, false),
        ("--unmerged --refresh", 0, 0, false),
    ];
    let moved: &[Row] = &[
        ("--refresh", 1, 1, true),
        ("--refresh -q", 1, 1, true),
        ("-q --refresh", 0, 0, false),
        ("--really-refresh", 1, 128, true),
        ("--ignore-submodules --refresh", 0, 0, false),
        ("--ignore-missing --refresh", 1, 1, true),
    ];
    let moved_marked: &[Row] = &[
        ("--refresh", 0, 0, false),
        ("--really-refresh", 1, 128, true),
    ];
    let gone: &[Row] = &[
        ("--refresh", 1, 1, true),
        ("--really-refresh", 1, 1, true),
        ("--ignore-missing --really-refresh", 0, 0, false),
    ];
    let announced: &[Row] = &[
        ("--refresh", 1, 1, true),
        ("--unmerged --refresh", 1, 1, true),
        ("-q --refresh", 0, 0, false),
        ("--really-refresh", 1, 128, true),
        ("-q --really-refresh", 0, 128, false),
    ];
    let conflict: &[Row] = &[
        ("--refresh", 1, 1, true),
        ("-q --refresh", 1, 1, true),
        ("--really-refresh", 1, 1, true),
        ("--unmerged --refresh", 0, 0, false),
    ];
    let kinds = [
        ("submodule", "", same),
        ("submodule", "--assume-unchanged", same),
        ("submodule", "--skip-worktree", same),
        ("moved submodule", "", moved),
        ("moved submodule", "--assume-unchanged", moved_marked),
        ("moved submodule", "--skip-worktree", same),
        ("missing submodule", "", gone),
        ("empty submodule", "", same),
        ("announced", "", announced),
        ("conflict", "", conflict),
    ];
    for (kind, mark, rows) in kinds {
        for seconds in [1_000_000_000, 4_000_000_000] {
            for &(options, status, beside, says) in rows {
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path();
                refresh_state(dir, kind, mark, seconds);
                let what = format!("{kind} {mark} {seconds}, {options}");
                let line = format!("update-index {options}");
                let lock = dir.join(".git/index.lock");
                fs::write(&lock, "another").unwrap();
                let out = run(dir, &line);
                assert_eq!(out.status.code(), Some(beside), "beside a lock: {what}");
                assert_eq!(!out.stdout.is_empty(), says, "beside a lock: {what}");
                fs::remove_file(&lock).unwrap();
                let out = run(dir, &line);
                assert_eq!(out.status.code(), Some(status), "{what}");
                assert_eq!(!out.stdout.is_empty(), says, "{what}");
            }
        }
    }
}

/// A file that cannot be read is named, and the files after it are looked at.
#[cfg(unix)]
#[test]
fn refresh_goes_on_after_a_file_that_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok(dir, "init -q -b main .");
    for name in ["a", "z"] {
        write(dir, name, "1\n");
        ok(dir, &format!("add {name}"));
        write(dir, name, "22\n");
    }
    fs::set_permissions(dir.join("a"), fs::Permissions::from_mode(0o000)).unwrap();
    let out = run(dir, "update-index --refresh");
    assert_eq!(out.status.code(), Some(1));
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(said, "a: needs update\nz: needs update\n");
}

/// A repository with one entry of this kind, staged at this time.
fn refresh_state(dir: &Path, kind: &str, mark: &str, seconds: u64) {
    let set_seconds = |name: &str, seconds| {
        let path = dir.join(name);
        // Only Unix opens a directory in this way, and there it need not be open for writing.
        let is_dir = path.is_dir();
        if is_dir && !cfg!(unix) {
            return;
        }
        let file = fs::File::options().read(true).write(!is_dir).open(path);
        let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
        file.unwrap().set_modified(time).unwrap();
    };
    let set_time = |name| set_seconds(name, seconds);
    if kind == "conflict" {
        branches(dir);
        write(dir, "b", "main\n");
        ok(dir, "commit -q -a -m three");
        assert_eq!(run(dir, "merge side").status.code(), Some(1));
        // Only the file in conflict counts here.
        for name in ["a", "e", "s"] {
            set_seconds(name, 1_000_000_000);
        }
        set_time("b");
        ok(dir, "update-index --unmerged --refresh");
        return;
    }
    ok(dir, "init -q -b main .");
    if kind == "announced" {
        write(dir, "a", "1\n");
        set_time("a");
        ok(dir, "add -N a");
        return;
    }
    let sub = dir.join("s");
    fs::create_dir(&sub).unwrap();
    ok(&sub, "init -q -b main .");
    ok(&sub, "commit -q --allow-empty -m one");
    set_time("s");
    ok(dir, "add s");
    if !mark.is_empty() {
        ok(dir, &format!("update-index {mark} s"));
    }
    match kind {
        "moved submodule" => {
            ok(&sub, "commit -q --allow-empty -m two");
        }
        "missing submodule" => fs::remove_dir_all(&sub).unwrap(),
        "empty submodule" => {
            fs::remove_dir_all(&sub).unwrap();
            fs::create_dir(&sub).unwrap();
        }
        _ => {}
    }
}

/// `checkout -b` with `-q` or `-l` is a switch and needs an index without conflicts. The plain form
/// only gives a name, and before the first commit all of them do.
#[test]
fn a_quiet_new_branch_is_a_switch() {
    let lines = [
        ("checkout -b new", 0),
        ("checkout -q -b new", 1),
        ("checkout -l -b new", 1),
    ];
    for (line, status) in lines {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        ok(dir, "init -q -b main .");
        ok(dir, line);
        assert_eq!(ok(dir, "symbolic-ref HEAD"), "refs/heads/new\n", "{line}");
        ok(dir, "symbolic-ref HEAD refs/heads/main");
        branches(dir);
        write(dir, "b", "main\n");
        ok(dir, "commit -q -a -m three");
        assert_eq!(run(dir, "merge side").status.code(), Some(1));
        let out = run(dir, line);
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(status), "{line}: {error}");
        let words = "you need to resolve your current index first";
        assert_eq!(error.contains(words), status == 1, "{line}: {error}");
        let there = run(dir, "rev-parse -q --verify refs/heads/new");
        assert_eq!(there.status.success(), status == 0, "{line}");
    }
}

/// A cache of git in the index goes when it is turned off. That is a write; else there is none.
#[test]
fn to_turn_a_cache_off_is_a_write_when_it_is_there() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok(dir, "init -q -b main .");
    write(dir, "a", "1\n");
    ok(dir, "add .");
    let (index, lock) = (dir.join(".git/index"), dir.join(".git/index.lock"));
    let plain = fs::read(&index).unwrap();
    let options = ["untracked-cache", "fsmonitor", "split-index"];
    // The extension, whether `core.fsmonitor` is set, and for each option whether it is a write.
    let rows = [
        ("", false, [false, false, false]),
        ("UNTR", false, [true, false, false]),
        ("FSMN", true, [false, true, false]),
        ("FSMN", false, [true, true, true]),
    ];
    for (extension, is_set, writes) in rows {
        let key = if is_set {
            "core.fsmonitor .git/none"
        } else {
            "--unset-all core.fsmonitor"
        };
        run(dir, &format!("config {key}"));
        for (option, writes) in options.iter().zip(writes) {
            fs::write(&index, &plain).unwrap();
            if !extension.is_empty() {
                add_extension(dir, extension);
            }
            let before = fs::read(&index).unwrap();
            let line = format!("update-index --no-{option}");
            fs::write(&lock, "another").unwrap();
            let status = if writes { 128 } else { 0 };
            let what = format!("{line} with {extension:?}, {is_set}");
            assert_eq!(run(dir, &line).status.code(), Some(status), "{what}");
            assert_eq!(fs::read(&index).unwrap(), before, "{what}");
            fs::remove_file(&lock).unwrap();
            ok(dir, &line);
            let after = fs::read(&index).unwrap();
            assert_eq!(after != before, writes, "{what}");
            let there = after.windows(4).any(|w| w == extension.as_bytes());
            assert_eq!(there, !writes && !extension.is_empty(), "{what}");
        }
    }
}

/// These record the files that they have written: then `--refresh` has nothing to write.
#[cfg(unix)]
#[test]
fn a_checkout_leaves_nothing_to_refresh() {
    for line in [
        "checkout -q side",
        "reset -q --hard side",
        "merge -q --no-edit side",
        "clone -q . copy",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        branches(dir);
        // `stash` in there leaves other times in the index than its files have.
        ok(dir, "update-index --refresh");
        ok(dir, line);
        let copy = dir.join("copy");
        let dir = if copy.exists() { copy.as_path() } else { dir };
        // As if the files were from long before: no entry is as young as the index.
        let index = fs::File::options().write(true).open(dir.join(".git/index"));
        let late = std::time::UNIX_EPOCH + Duration::from_secs(4_000_000_000);
        index.unwrap().set_modified(late).unwrap();
        fs::write(dir.join(".git/index.lock"), "another").unwrap();
        let out = run(dir, "update-index --refresh");
        assert!(out.status.success(), "{line}: {out:?}");
    }
}

const WRITERS: usize = 6;
const ROUNDS: usize = 2;

#[test]
fn of_writers_at_the_same_time_each_takes_effect_or_ends_with_an_error() {
    // The command for the file `N`, how the files are before, and whether the index then has a
    // change of `N`.
    let rows = [
        ("add fN", "edited", true),
        ("update-index --add fN", "edited", true),
        ("rm -q --cached fN", "committed", true),
        ("mv fN gN", "committed", true),
        ("restore --staged fN", "staged", false),
        ("checkout -q HEAD -- fN", "staged", false),
        ("apply --cached pN", "committed", true),
    ];
    for (line, start, changes) in rows {
        for round in 0..ROUNDS {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            ok(dir, "init -q -b main .");
            let all = |text: &str| (0..WRITERS).for_each(|i| write(dir, &format!("f{i}"), text));
            all("1\n");
            ok(dir, "add .");
            ok(dir, "commit -q -m one");
            if start != "committed" {
                all("2\n");
            }
            if start == "staged" {
                ok(dir, "add .");
            }
            for i in 0..WRITERS {
                let patch = format!("--- a/f{i}\n+++ b/f{i}\n@@ -1 +1 @@\n-1\n+3\n");
                write(dir, &format!("p{i}"), &patch);
            }
            let start = |i: usize| {
                let line = line.replace('N', &i.to_string());
                command(dir).args(line.split(' ')).spawn().unwrap()
            };
            let running: Vec<Child> = (0..WRITERS).map(start).collect();
            let done = running.into_iter().map(|c| c.wait_with_output().unwrap());
            let done: Vec<Output> = done.collect();
            let changed = ok(dir, "diff --cached --name-only --no-renames");
            for (i, out) in done.iter().enumerate() {
                if out.status.success() {
                    let has = changed.lines().any(|name| name == format!("f{i}"));
                    assert_eq!(has, changes, "round {round}, {line} for {i}: {changed}");
                } else {
                    let error = String::from_utf8_lossy(&out.stderr);
                    assert_eq!(out.status.code(), Some(128), "{line}: {error}");
                }
            }
            let one = done.iter().any(|out| out.status.success());
            assert!(one, "{line}: the first one finds no lock");
            assert!(!dir.join(".git/index.lock").exists(), "{line}");
        }
    }
}

/// A commit beside commands that add other files: what ended with 0 is there.
#[test]
fn a_commit_keeps_what_others_add_meanwhile() {
    for line in ["commit -q -a -m x", "commit -q -m x -- f0"] {
        for round in 0..3 {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            ok(dir, "init -q -b main .");
            write(dir, "f0", "1\n");
            ok(dir, "add .");
            ok(dir, "commit -q -m one");
            let old = ok(dir, "rev-parse HEAD");
            write(dir, "f0", "2\n");
            let mut lines = vec![line.to_string()];
            for i in 1..WRITERS {
                write(dir, &format!("f{i}"), "new\n");
                lines.push(format!("add f{i}"));
            }
            let start = |line: &String| command(dir).args(line.split(' ')).spawn().unwrap();
            let running: Vec<Child> = lines.iter().map(start).collect();
            let done = running.into_iter().map(|c| c.wait_with_output().unwrap());
            let done: Vec<Output> = done.collect();
            let there = ok(dir, "ls-files");
            for (i, out) in done.iter().enumerate() {
                let error = String::from_utf8_lossy(&out.stderr);
                let what = format!("round {round}, {}: {error}", lines[i]);
                if !out.status.success() {
                    assert_eq!(out.status.code(), Some(128), "{what}");
                } else if i > 0 {
                    assert!(there.lines().any(|name| name == format!("f{i}")), "{what}");
                }
            }
            // The commit is there with its change, or there is none.
            let is_new = ok(dir, "rev-parse HEAD") != old;
            assert_eq!(is_new, done[0].status.success(), "{line}");
            let text = if is_new { "2\n" } else { "1\n" };
            assert_eq!(ok(dir, "show HEAD:f0"), text, "{line}");
            assert_eq!(
                ok(dir, "diff HEAD --name-only -- f0").is_empty(),
                is_new,
                "{line}"
            );
        }
    }
}

/// A commit that gets no lock leaves the index file as it is.
#[test]
fn a_commit_without_the_lock_does_not_touch_the_index() {
    for line in [
        "commit -q -a -m x",
        "commit -q -m x -- a",
        "commit -q -i -m x a",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        branches(dir);
        write(dir, "a", "edited\n");
        let head = ok(dir, "rev-parse HEAD");
        let mut held = holder(dir);
        let index = fs::read(dir.join(".git/index")).unwrap();
        assert_eq!(run(dir, line).status.code(), Some(128), "{line}");
        assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index, "{line}");
        drop(held.stdin.take());
        assert!(held.wait().unwrap().success());
        assert_eq!(ok(dir, "rev-parse HEAD"), head, "{line}");
    }
}

/// The hook takes the lock away, stages another file in the index and refuses the commit.
#[cfg(unix)]
#[test]
fn a_refused_commit_keeps_what_was_staged_meanwhile() {
    use std::os::unix::fs::PermissionsExt;
    for line in [
        "commit -q -a -m x",
        "commit -q -m x -- a",
        "commit -q -i -m x a",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        branches(dir);
        write(dir, "a", "edited\n");
        write(dir, "h", "h\n");
        let arks = env!("CARGO_BIN_EXE_arks");
        let hook = dir.join(".git/hooks/pre-commit");
        fs::create_dir_all(dir.join(".git/hooks")).unwrap();
        let text = format!(
            "#!/bin/sh\nrm -f .git/index.lock; unset GIT_INDEX_FILE; \"{arks}\" add h; exit 1\n"
        );
        fs::write(&hook, text).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(run(dir, line).status.code(), Some(1), "{line}");
        assert_eq!(ok(dir, "diff --cached --name-only"), "h\n", "{line}");
        assert!(!dir.join(".git/index.lock").exists(), "{line}");
    }
}

/// A command that has the lock and waits for its input.
fn holder(dir: &Path) -> Child {
    let mut held = command(dir);
    held.args(["update-index", "--stdin"]).stdin(Stdio::piped());
    // A script that starts the tests with `&` has these two ignored, and a child keeps that.
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        // SAFETY: `signal` may be called between fork and exec.
        held.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGQUIT, libc::SIG_DFL);
            Ok(())
        });
    }
    let mut held = held.spawn().unwrap();
    let start = Instant::now();
    while !dir.join(".git/index.lock").exists() {
        assert!(held.try_wait().unwrap().is_none(), "it waits for its input");
        assert!(start.elapsed() < Duration::from_secs(60), "no lock");
        std::thread::sleep(Duration::from_millis(5));
    }
    held
}

#[test]
fn a_command_that_waits_for_its_input_keeps_the_others_out() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    branches(dir);
    write(dir, "a", "edited\n");
    write(dir, "b", "edited\n");
    let mut held = holder(dir);
    assert_eq!(run(dir, "add b").status.code(), Some(128));
    let mut input = held.stdin.take().unwrap();
    input.write_all(b"a\n").unwrap();
    drop(input);
    assert!(held.wait().unwrap().success());
    assert_eq!(ok(dir, "diff --cached --name-only"), "a\n");
    ok(dir, "add b");
    assert_eq!(ok(dir, "diff --cached --name-only"), "a\nb\n");
}

#[cfg(unix)]
#[test]
fn a_signal_takes_the_lock_away_and_only_our_own() {
    use std::os::unix::process::ExitStatusExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    branches(dir);
    let before = state(dir);
    let lock = dir.join(".git/index.lock");
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        let mut held = holder(dir);
        // Open until the end: `wait` would close it, and the command could end before the signal.
        let _input = held.stdin.take();
        // SAFETY: a signal to a child that has not been waited for.
        unsafe { libc::kill(held.id() as libc::pid_t, signal) };
        assert_eq!(held.wait().unwrap().signal(), Some(signal));
        assert!(!lock.exists(), "signal {signal}");
    }
    // It cannot be noticed. The lock stays, as that of git does, and is not ours any more.
    let mut held = holder(dir);
    held.kill().unwrap();
    held.wait().unwrap();
    assert!(lock.exists());
    assert_eq!(run(dir, "add e").status.code(), Some(128));
    assert!(lock.exists());
    fs::remove_file(&lock).unwrap();
    assert_eq!(state(dir), before);
}

/// The hook of the first name stages `h` with the command itself while the second runs.
#[cfg(unix)]
#[test]
fn a_hook_can_stage_a_file() {
    use std::os::unix::fs::PermissionsExt;
    // The hook, the command, and whether the file is in the index at the end. `rebase` puts the
    // index of the commit over what the first checkout has left, as in git.
    let rows = [
        ("post-checkout", "checkout -q side", "h\n"),
        ("post-checkout", "switch -q side", "h\n"),
        ("pre-merge-commit", "merge -q --no-edit side", "h\n"),
        ("commit-msg", "merge -q --no-edit side", "h\n"),
        ("post-merge", "merge -q --no-edit side", "h\n"),
        ("prepare-commit-msg", "cherry-pick side", "h\n"),
        ("prepare-commit-msg", "revert --no-edit HEAD", "h\n"),
        ("post-checkout", "rebase -q side", ""),
        ("post-rewrite", "rebase -q side", "h\n"),
    ];
    for (hook, line, staged) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        branches(dir);
        write(dir, "h", "h\n");
        let path = dir.join(".git/hooks").join(hook);
        fs::create_dir_all(dir.join(".git/hooks")).unwrap();
        let arks = env!("CARGO_BIN_EXE_arks");
        let text = format!("#!/bin/sh\n\"{arks}\" add h 2>> .git/said; echo $? >> .git/said\n");
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        ok(dir, line);
        let said = fs::read_to_string(dir.join(".git/said")).unwrap_or_default();
        assert!(!said.is_empty(), "{hook} of {line} has not run");
        assert!(said.lines().all(|l| l == "0"), "{hook} of {line}: {said}");
        assert_eq!(ok(dir, "ls-files h"), staged, "{hook} of {line}");
        assert!(!dir.join(".git/index.lock").exists(), "{hook} of {line}");
    }
}
