//! `refs/stash` and its reflog, which lists the entries, when something stops the command that
//! adds an entry or takes one out.
//! Cite: DISCUSSION in <https://git-scm.com/docs/git-stash>: the latest entry is `refs/stash`,
//! older ones are in its reflog. Exit codes and words are those of git 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Exit code, standard output and standard error.
fn run(program: &str, dir: &Path, args: &[&str]) -> (i32, String, String) {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        );
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "t");
        command.env(format!("GIT_{who}_EMAIL"), "t@example.com");
    }
    let out = command.output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let code = out.status.code().unwrap_or(-1);
    (code, text(&out.stdout), text(&out.stderr))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text, said) = run("git", dir, args);
    assert_eq!(code, 0, "git {args:?}: {said}");
    text
}

/// One commit, these entries in the stash, the last one on top, and an edit of `f`.
fn repository(entries: &[&str]) -> TempDir {
    let dir = TempDir::new().unwrap();
    let r = dir.path();
    git(r, &["init", "-q", "-b", "main"]);
    git(r, &["config", "core.autocrlf", "false"]);
    git(r, &["config", "core.filesRefLockTimeout", "0"]);
    fs::write(r.join("f"), "one\n").unwrap();
    git(r, &["add", "f"]);
    git(r, &["commit", "-q", "-m", "one"]);
    for entry in entries {
        edit(r, entry);
        git(r, &["stash", "push", "-q", "-m", entry]);
    }
    edit(r, "edit");
    dir
}

fn edit(dir: &Path, text: &str) {
    fs::write(dir.join("f"), text).unwrap();
}

fn content(dir: &Path) -> String {
    fs::read_to_string(dir.join("f")).unwrap()
}

/// `refs/stash` and the names of the entries, newest first.
fn stash(dir: &Path) -> (String, Vec<String>) {
    let top = run("git", dir, &["rev-parse", "-q", "--verify", "refs/stash"]);
    let list = git(dir, &["stash", "list", "--format=%gs"]);
    let names = list.lines().map(|name| name.rsplit(": ").next().unwrap());
    (top.1, names.map(String::from).collect())
}

/// Nothing can be written to the reflog of the stash.
fn block_log(dir: &Path) {
    fs::create_dir_all(dir.join(".git/logs/refs/stash/d")).unwrap();
}

const REF_LOCK: &str = ".git/refs/stash.lock";
const LOG_LOCK: &str = ".git/logs/refs/stash.lock";

fn lock(dir: &Path, name: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "").unwrap();
}

#[test]
fn no_entry_without_its_log() {
    let dir = repository(&[]);
    let r = dir.path();
    let commit = git(r, &["stash", "create"]);
    let commit = commit.trim();
    block_log(r);
    let (code, _, said) = run(ARKS, r, &["stash"]);
    let want = "Cannot save the current status\n";
    assert_eq!((code, said.as_str()), (1, want));
    let (code, _, said) = run(ARKS, r, &["stash", "store", "-m", "x", commit]);
    let want = format!(
        "error: update_ref failed for ref 'refs/stash': cannot update the ref 'refs/stash': \
         there are still logs under '.git/logs/refs/stash'\n\
         Cannot update refs/stash with {commit}\n"
    );
    assert_eq!((code, said), (128, want));
    assert!(!r.join(".git/refs/stash").exists());
    assert!(!r.join(REF_LOCK).exists());
    assert_eq!(content(r), "edit");
}

#[test]
fn a_locked_ref_leaves_all_as_it_is() {
    for args in [
        &["stash"][..],
        &["stash", "--", "f"],
        &["stash", "push"],
        &["stash", "save", "words"],
        &["stash", "-q"],
        &["stash", "push", "-q"],
        &["stash", "drop"],
        &["stash", "drop", "stash@{1}"],
        &["stash", "clear"],
    ] {
        let dir = repository(&["old", "new"]);
        let r = dir.path();
        let before = stash(r);
        lock(r, REF_LOCK);
        let (code, _, said) = run(ARKS, r, args);
        let clear = args.contains(&"clear");
        // Without the word `push` or `save` a stash ends with 1.
        let one = clear || matches!(args, ["stash"] | ["stash", "--" | "-q", ..]);
        assert_eq!(code, if one { 1 } else { 128 }, "{args:?}: {said}");
        if args.contains(&"-q") {
            assert_eq!(said, "", "{args:?}");
        } else if clear || args.contains(&"drop") {
            assert!(said.starts_with("error: cannot lock ref 'refs/stash': Unable to create"));
            assert_eq!(said.contains("Could not drop stash entry"), !clear);
        } else {
            assert!(said.starts_with("Cannot save the current status\n"));
        }
        fs::remove_file(r.join(REF_LOCK)).unwrap();
        assert_eq!(stash(r), before, "{args:?}");
        assert_eq!(content(r), "edit");
        assert!(!r.join(LOG_LOCK).exists());
    }
}

/// git writes a line of a reflog under the lock of the ref alone.
#[test]
fn a_locked_log_stops_no_new_entry() {
    let dir = repository(&["old"]);
    let r = dir.path();
    lock(r, LOG_LOCK);
    let (code, _, said) = run(ARKS, r, &["stash", "push", "-m", "new"]);
    assert_eq!((code, said.as_str()), (0, ""));
    assert_eq!(content(r), "one\n");
    assert_eq!(stash(r).1, ["new", "old"]);
    git(r, &["stash", "apply"]);
    assert_eq!(content(r), "edit");
}

#[test]
fn a_locked_log_keeps_its_entries() {
    for place in ["stash@{0}", "stash@{1}"] {
        let dir = repository(&["old", "new"]);
        let r = dir.path();
        let before = stash(r);
        lock(r, LOG_LOCK);
        let (code, _, said) = run(ARKS, r, &["stash", "drop", place]);
        assert_eq!(code, 128, "{said}");
        assert!(said.starts_with("error: Unable to create "), "{said}");
        assert!(said.ends_with("Could not drop stash entry\n"), "{said}");
        assert_eq!(stash(r), before);
        git(r, &["checkout", "-q", "--", "f"]);
        let (code, _, said) = run(ARKS, r, &["stash", "pop", place]);
        assert_eq!(code, 128, "{said}");
        assert_eq!(stash(r), before);
        fs::remove_file(r.join(LOG_LOCK)).unwrap();
    }
}

#[test]
fn entries_go_one_by_one() {
    for (place, left) in [("stash@{0}", "old"), ("stash@{1}", "new")] {
        let dir = repository(&["old", "new"]);
        let r = dir.path();
        for (name, left) in [(place, Some(left)), ("stash@{0}", None)] {
            let (code, _, said) = run(ARKS, r, &["stash", "drop", name]);
            assert_eq!((code, said.as_str()), (0, ""));
            assert_eq!(stash(r).1, Vec::from_iter(left));
        }
        assert_eq!(stash(r), (String::new(), vec![]));
        assert!(!r.join(LOG_LOCK).exists());
        assert!(!r.join(".git/logs/refs/stash").exists());
    }
}

const LOG: &str = ".git/logs/refs/stash";

/// These commits can be entries.
fn commits(dir: &Path, count: usize) -> Vec<(String, String)> {
    let tree = git(dir, &["rev-parse", "HEAD^{tree}"]);
    let commit = |name: &str, parents: &[&str]| {
        let mut args = vec!["commit-tree", "-m", name, tree.trim()];
        parents.iter().for_each(|p| args.extend(["-p", p]));
        git(dir, &args).trim().to_string()
    };
    let base = commit("base", &[]);
    let index = commit("index", &[&base]);
    let names = (0..count).map(|n| format!("new{n}"));
    let entry = |name: String| (commit(&name, &[&base, &index]), name);
    names.map(entry).collect()
}

/// Twelve at once: each waits for the lock as git does by default, and none is refused.
#[test]
fn entries_that_come_at_once() {
    let dir = repository(&["old"]);
    let r = dir.path();
    git(r, &["config", "--unset", "core.filesRefLockTimeout"]);
    let new = commits(r, 12);
    std::thread::scope(|scope| {
        for (commit, name) in &new {
            scope.spawn(move || {
                let (code, _, said) = run(ARKS, r, &["stash", "store", "-m", name, commit]);
                assert_eq!((code, said.as_str()), (0, ""));
            });
        }
    });
    let (top, mut listed) = stash(r);
    listed.sort();
    let mut want: Vec<_> = new.into_iter().map(|(_, name)| name).collect();
    want.push("old".into());
    want.sort();
    assert_eq!(listed, want);
    // Each line begins with the commit of the one before it, and the ref is the last.
    let log = fs::read_to_string(r.join(LOG)).unwrap();
    let mut before = "0".repeat(top.trim().len());
    for line in log.lines() {
        let mut ids = line.split(' ');
        assert_eq!(ids.next(), Some(before.as_str()), "{log}");
        before = ids.next().unwrap().to_string();
    }
    assert_eq!(before, top.trim());
}

/// What is left after `drop`, byte for byte as git leaves it. A line that git does not read
/// counts for no place and is gone afterwards.
#[test]
fn a_drop_leaves_the_log_that_git_leaves() {
    let dir = repository(&["one", "two", "three"]);
    let r = dir.path();
    let log = fs::read_to_string(r.join(LOG)).unwrap();
    let top = fs::read(r.join(".git/refs/stash")).unwrap();
    let lines: Vec<_> = log.split_inclusive('\n').collect();
    let no_time = format!("{} t <t@example.com>\tx\n", &lines[0][..81]);
    for odd in ["", "not a line\n", "\n", &no_time] {
        for at in 0..=if odd.is_empty() { 0 } else { 3 } {
            let mut with = lines.clone();
            with.insert(at, odd);
            for place in 0..3 {
                let place = format!("stash@{{{place}}}");
                let left = [git as fn(&Path, &[&str]) -> String, arks].map(|program| {
                    fs::write(r.join(LOG), with.concat()).unwrap();
                    fs::write(r.join(".git/refs/stash"), &top).unwrap();
                    let said = program(r, &["stash", "drop", &place]);
                    (said, stash(r), fs::read_to_string(r.join(LOG)).unwrap())
                });
                assert_eq!(left[0], left[1], "{odd:?} at {at}, {place}");
            }
        }
    }
}

fn arks(dir: &Path, args: &[&str]) -> String {
    let (code, text, said) = run(ARKS, dir, args);
    assert_eq!(code, 0, "arks {args:?}: {said}");
    text
}

/// The ref alone names an entry when its log has none: `drop` and `pop` take both away.
#[test]
fn a_log_without_an_entry() {
    for log in ["", "not a line\n"] {
        for args in [
            &["stash", "drop"][..],
            &["stash", "drop", "stash@{0}"],
            &["stash", "pop"],
        ] {
            let dir = repository(&["one"]);
            let r = dir.path();
            git(r, &["checkout", "-q", "--", "f"]);
            fs::write(r.join(LOG), log).unwrap();
            assert_eq!(arks(r, &["stash", "list"]), "");
            arks(r, args);
            assert!(!r.join(LOG).exists(), "{args:?}");
            assert!(!r.join(".git/refs/stash").exists(), "{args:?}");
        }
    }
}

/// The log alone lists nothing, and `clear` leaves it.
#[test]
fn a_log_without_its_ref() {
    let dir = repository(&["old", "new"]);
    let r = dir.path();
    let log = fs::read(r.join(LOG)).unwrap();
    fs::remove_file(r.join(".git/refs/stash")).unwrap();
    assert_eq!(arks(r, &["stash", "list"]), "");
    assert_eq!(arks(r, &["stash", "clear"]), "");
    let (code, _, said) = run(ARKS, r, &["stash", "drop", "stash@{1}"]);
    let want = "error: stash@{1} is not a valid reference\n";
    assert_eq!((code, said.as_str()), (128, want));
    assert_eq!(fs::read(r.join(LOG)).unwrap(), log);
}

/// Entries come while others go; those that came last are all there.
#[test]
fn entries_that_come_meanwhile_stay() {
    for remover in [ARKS, "git"] {
        let dir = repository(&["keep", "go1", "go2", "go3", "go4", "go5", "go6"]);
        let r = dir.path();
        git(r, &["config", "--unset", "core.filesRefLockTimeout"]);
        let new = commits(r, 15);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for (commit, name) in &new {
                    let (code, _, said) = run(ARKS, r, &["stash", "store", "-m", name, commit]);
                    assert_eq!((code, said.as_str()), (0, ""));
                }
            });
            // The oldest but one, seen from below, is one of these until all six are gone.
            for _ in 0..6 {
                let mut tries = 0..2000;
                while tries.next().is_some() {
                    let list = git(r, &["stash", "list", "--format=%gs"]);
                    let last = list.lines().count() - 2;
                    let place = format!("stash@{{{last}}}");
                    let shown = git(r, &["stash", "list", "--format=%gs"]);
                    let same = shown == list && list.lines().nth(last).unwrap().contains(": go");
                    if same && run(remover, r, &["stash", "drop", &place]).0 == 0 {
                        break;
                    }
                }
                assert!(tries.next().is_some(), "{remover}: refused 2000 times");
            }
        });
        let listed = stash(r).1;
        for (_, name) in &new {
            let there = listed.iter().filter(|n| *n == name).count();
            assert!(there <= 1, "{listed:?}");
        }
        // An entry that comes between the look and the drop moves the places by one.
        assert_eq!(listed.len(), 1 + new.len(), "{listed:?}");
    }
}

/// The ref cannot change although it is locked. As in git, its log is written by then.
#[test]
fn a_ref_that_cannot_change() {
    for (args, left) in [
        (
            &["stash", "push", "-m", "more"][..],
            &["more", "new", "old"][..],
        ),
        (&["stash", "drop"], &["old"]),
        (&["stash", "drop", "stash@{1}"], &["new"]),
    ] {
        let dir = repository(&["old", "new"]);
        let r = dir.path();
        git(r, &["pack-refs", "--all"]);
        let (top, _) = stash(r);
        let in_the_way = r.join(".git/refs/stash/d");
        fs::create_dir_all(&in_the_way).unwrap();
        fs::write(in_the_way.join("x.lock"), "").unwrap();
        let (code, _, said) = run(ARKS, r, args);
        assert_eq!(code, 128, "{args:?}: {said}");
        assert!(!r.join(REF_LOCK).exists());
        assert!(!r.join(LOG_LOCK).exists());
        fs::remove_dir_all(r.join(".git/refs/stash")).unwrap();
        let left = left.iter().map(|name| name.to_string()).collect();
        assert_eq!(stash(r), (top, left), "{args:?}");
        assert_eq!(content(r), "edit");
    }
}

#[test]
fn no_stash_without_a_work_tree() {
    let dir = repository(&["old"]);
    let r = dir.path();
    let commit = git(r, &["rev-parse", "HEAD"]);
    let log = fs::read(r.join(LOG)).unwrap();
    git(r, &["worktree", "add", "-q", "linked"]);
    // Inside the git directory of a repository that has a work tree, and in a bare repository.
    for (bare, place) in [
        ("false", ".git"),
        ("false", ".git/refs"),
        ("false", ".git/worktrees/linked"),
        ("true", ".git"),
    ] {
        git(r, &["config", "core.bare", bare]);
        for args in [
            &["stash"][..],
            &["stash", "list"],
            &["stash", "store", commit.trim()],
            &["stash", "drop"],
            &["stash", "clear"],
        ] {
            let (code, out, said) = run(ARKS, &r.join(place), args);
            let want = "fatal: this operation must be run in a work tree\n";
            assert_eq!((code, out.as_str(), said.as_str()), (128, "", want));
            assert_eq!(fs::read(r.join(LOG)).unwrap(), log);
        }
        assert_eq!(run(ARKS, &r.join(place), &["stash", "-h"]).0, 0);
    }
}
