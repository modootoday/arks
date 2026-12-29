//! Kinetic commands and `index.lock`: what another command stages while they run or wait stays
//! staged, and an ended command leaves no lock.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

fn arks(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "")
        .env("ARKS_ACTOR", "t")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid");
    command
}

fn done(out: Output, what: &str) -> String {
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{what}: {:?} {error}", out.status);
    String::from_utf8(out.stdout).unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    done(arks(dir, args).output().unwrap(), &args.join(" "))
}

/// `f` was drafted twice, and `g` is as in the first commit.
fn repository(dir: &Path) -> PathBuf {
    fs::create_dir(dir).unwrap();
    ok(dir, &["init", "-q", "-b", "main"]);
    for (key, value) in [("maintenance.auto", "false"), ("core.autocrlf", "false")] {
        ok(dir, &["config", key, value]);
    }
    fs::write(dir.join("f"), "1\n").unwrap();
    fs::write(dir.join("g"), "1\n").unwrap();
    ok(dir, &["add", "."]);
    ok(dir, &["commit", "-q", "-m", "one"]);
    ok(dir, &["kinetic", "enable"]);
    fs::write(dir.join("f"), "2\n").unwrap();
    ok(dir, &["draft", "-m", "two"]);
    dir.to_path_buf()
}

/// Another command has `index.lock`, stages a new content of `g`, and ends after a while.
fn stage_beside(dir: &Path, start: impl FnOnce() -> Child) -> (Output, String) {
    let index = dir.join(".git/index");
    let lock = dir.join(".git/index.lock");
    let next = dir.join(".git/next");
    fs::copy(&index, &next).unwrap();
    let mut hash = arks(dir, &["hash-object", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    hash.stdin.take().unwrap().write_all(b"staged\n").unwrap();
    let blob = done(hash.wait_with_output().unwrap(), "hash-object");
    let entry = format!("100644,{},g", blob.trim());
    let staged = arks(dir, &["update-index", "--cacheinfo", &entry])
        .env("GIT_INDEX_FILE", &next)
        .output()
        .unwrap();
    done(staged, "update-index");
    fs::File::create_new(&lock).unwrap();
    let child = start();
    std::thread::sleep(Duration::from_secs(1));
    fs::copy(&next, &lock).unwrap();
    fs::rename(&lock, &index).unwrap();
    (child.wait_with_output().unwrap(), blob.trim().to_string())
}

#[test]
fn what_is_staged_during_the_wait_stays_staged() {
    let tmp = tempfile::tempdir().unwrap();
    let commands: &[&[&str]] = &[
        &["draft", "-m", "three"],
        &["amend"],
        &["prev"],
        &["undo"],
        &["op", "restore", "FIRST"],
        &["lane", "commit", "l1", "-m", "x"],
        &["lane", "unapply", "l1"],
        &["lane", "apply", "l1"],
    ];
    std::thread::scope(|scope| {
        for (n, command) in commands.iter().enumerate() {
            let dir = tmp.path().join(n.to_string());
            scope.spawn(move || {
                let dir = repository(&dir);
                let log = ok(&dir, &["op", "log", "--json"]);
                let first = log.rsplit("\"op_id\"").next().unwrap();
                let first = first.split('"').nth(1).unwrap();
                if command[0] == "lane" {
                    ok(&dir, &["lane", "create", "l1"]);
                }
                if ["lane", "draft", "amend"].contains(&command[0]) {
                    fs::write(dir.join("f"), "3\n").unwrap();
                }
                if command[0] == "lane" {
                    ok(&dir, &["lane", "assign", "f", "--lane", "l1"]);
                }
                if command.contains(&"apply") {
                    ok(&dir, &["lane", "unapply", "l1"]);
                }
                let args: Vec<&str> = command
                    .iter()
                    .map(|arg| if *arg == "FIRST" { first } else { arg })
                    .collect();
                let (out, blob) = stage_beside(&dir, || arks(&dir, &args).spawn().unwrap());
                done(out, &command.join(" "));
                let entry = ok(&dir, &["ls-files", "-s", "g"]);
                assert!(entry.contains(&blob), "{command:?}: {entry}");
                assert_eq!(fs::read_to_string(dir.join("g")).unwrap(), "1\n");
                assert!(!dir.join(".git/index.lock").exists(), "{command:?}");
            });
        }
    });
}

/// `g` is changed in the workspace `w`, and the lock of its index is there. Gives the directory of
/// the workspace, the lock and the running commit.
fn commit_in_a_locked_workspace(tmp: &Path, name: &str) -> (PathBuf, PathBuf, Child) {
    let dir = repository(&tmp.join(name));
    let tree = tmp.join(format!("{name}-w"));
    let place = tree.to_str().unwrap();
    ok(&dir, &["ws", "spawn", "w", "--cow", "--dir", place]);
    let git_dir = ok(&tree, &["rev-parse", "--absolute-git-dir"]);
    let lock = Path::new(git_dir.trim()).join("index.lock");
    fs::File::create_new(&lock).unwrap();
    let write = ["ws", "exec", "w", "--write", "g", "--content", "2\n"];
    let commit = [&write[..], &["--commit", "-m", "x"]].concat();
    let child = arks(&dir, &commit).spawn().unwrap();
    (tree, lock, child)
}

#[test]
fn a_commit_in_a_workspace_waits_for_its_index() {
    let tmp = tempfile::tempdir().unwrap();
    let (tree, lock, child) = commit_in_a_locked_workspace(tmp.path(), "a");
    std::thread::sleep(Duration::from_secs(1));
    fs::remove_file(&lock).unwrap();
    done(child.wait_with_output().unwrap(), "ws exec");
    let blob = ok(&tree, &["hash-object", "g"]);
    let entry = ok(&tree, &["ls-files", "-s", "g"]);
    assert!(entry.contains(blob.trim()), "{entry}");
    assert_eq!(ok(&tree, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(ok(&tree, &["log", "-1", "--format=%s"]), "x\n");
    assert!(!lock.exists());
}

/// No commit is made beside a lock that stays, and the next try makes it.
#[test]
fn a_commit_in_a_workspace_ends_beside_a_lock_that_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let (tree, lock, child) = commit_in_a_locked_workspace(tmp.path(), "a");
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(128), "{out:?}");
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("index.lock"), "{error}");
    let dir = tmp.path().join("a");
    let subjects = ["log", "-1", "--format=%s"];
    assert_eq!(ok(&tree, &subjects), ok(&dir, &subjects));
    assert_eq!(ok(&tree, &["diff", "--cached", "--name-only"]), "");
    fs::remove_file(&lock).unwrap();
    ok(&dir, &["ws", "exec", "w", "--commit", "-m", "x"]);
    assert_eq!(ok(&tree, &subjects), "x\n");
    assert_eq!(ok(&tree, &["show", ":g"]), "2\n");

    fs::write(tree.join("g"), "3\n").unwrap();
    fs::File::create_new(&lock).unwrap();
    let sandbox = ["sandbox", "commit", "w", "-m", "y"];
    let out = arks(&dir, &sandbox).output().unwrap();
    assert_eq!(out.status.code(), Some(128), "{out:?}");
    assert_eq!(ok(&tree, &subjects), "x\n");
    fs::remove_file(&lock).unwrap();
    ok(&dir, &sandbox);
    assert_eq!(ok(&tree, &subjects), "y\n");
    assert_eq!(ok(&tree, &["show", ":g"]), "3\n");
}

/// The branches and lanes, the files and the index are as before when the lock stays.
#[test]
fn a_lock_that_stays_ends_the_command_before_anything_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let commands: &[(&[&str], i32)] = &[
        (&["draft", "-m", "x"], 128),
        (&["undo"], 128),
        (&["prev"], 128),
        (&["lane", "unapply", "l1"], 1),
        (&["lane", "commit", "l1", "-m", "x"], 1),
    ];
    std::thread::scope(|scope| {
        for (n, (command, code)) in commands.iter().enumerate() {
            let dir = tmp.path().join(n.to_string());
            scope.spawn(move || {
                let dir = repository(&dir);
                if command[0] == "lane" {
                    ok(&dir, &["lane", "create", "l1"]);
                    fs::write(dir.join("f"), "3\n").unwrap();
                    ok(&dir, &["lane", "assign", "f", "--lane", "l1"]);
                }
                let state = || {
                    let head = ok(&dir, &["rev-parse", "HEAD"]);
                    let places = ["for-each-ref", "refs/heads", "refs/arks/lanes"];
                    let refs = ok(&dir, &places);
                    let f = fs::read_to_string(dir.join("f")).unwrap();
                    (head, refs, f, fs::read(dir.join(".git/index")).unwrap())
                };
                let before = state();
                let lock = dir.join(".git/index.lock");
                fs::write(&lock, "").unwrap();
                let out = arks(&dir, command).output().unwrap();
                assert_eq!(out.status.code(), Some(*code), "{command:?}: {out:?}");
                let error = String::from_utf8_lossy(&out.stderr);
                assert!(error.contains("index.lock"), "{command:?}: {error}");
                assert_eq!(state(), before, "{command:?}");
                assert!(lock.exists(), "{command:?}");
            });
        }
    });
}

#[cfg(unix)]
#[test]
fn a_draft_that_is_ended_by_a_signal_leaves_no_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = repository(&tmp.path().join("r"));
    fs::create_dir(dir.join("many")).unwrap();
    for n in 0..1500 {
        fs::write(dir.join(format!("many/{n}")), n.to_string()).unwrap();
    }
    ok(&dir, &["draft", "-m", "many"]);
    let lock = dir.join(".git/index.lock");
    for round in 0..4 {
        fs::write(dir.join("f"), format!("round {round}\n")).unwrap();
        let mut draft = arks(&dir, &["draft", "-m", "x"]).spawn().unwrap();
        while !lock.exists() && draft.try_wait().unwrap().is_none() {}
        // SAFETY: a signal to a child that has not been waited for.
        unsafe { libc::kill(draft.id() as libc::pid_t, libc::SIGTERM) };
        draft.wait().unwrap();
        assert!(!lock.exists(), "round {round}");
    }
}
