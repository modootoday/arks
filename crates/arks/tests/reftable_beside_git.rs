//! arks in a repository whose tables have reflogs that arks cannot list yet, or that another
//! process is joining: nothing is lost, and nothing is said to be done that is not.
//! Cite: <https://git-scm.com/docs/reftable>, <https://git-scm.com/docs/git-stash>,
//! <https://git-scm.com/docs/git-refs>.

use arks_oid::{Oid, OidKind};
use arks_refs::RefTarget;
use arks_refs::reftable::{LogRecord, LogUpdate, RefValue, ReftableStack};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// Exit code and standard error.
fn run(dir: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-file"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code().unwrap_or(-1), said)
}

fn ok(dir: &Path, args: &[&str]) {
    let (code, said) = run(dir, args);
    assert_eq!(code, 0, "arks {args:?}: {said}");
}

fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    ok(dir.path(), &["init", "-q", "-b", "main"]);
    fs::write(dir.path().join("f"), "one\n").unwrap();
    ok(dir.path(), &["add", "f"]);
    ok(dir.path(), &["commit", "-q", "-m", "one"]);
    ok(dir.path(), &["branch", "side"]);
    dir
}

fn to_reftable(dir: &Path) {
    let args = ["refs", "migrate", "--ref-format=reftable", "--no-reflog"];
    ok(dir, &args);
}

fn stack(dir: &Path) -> ReftableStack {
    ReftableStack::open(dir.join(".git/reftable"), OidKind::Sha1)
}

/// Every file of the repository with its content, but objects and what a fetch or a merge notes.
/// `.git/arks` has the records of arks itself, which git does not read: a `repack` that ends with
/// an error may leave an empty list of leases there.
fn state(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if !path.ends_with(".git/objects") && !path.ends_with(".git/arks") {
                    dirs.push(path);
                }
            } else if !path.ends_with(".git/FETCH_HEAD") && !path.ends_with(".git/ORIG_HEAD") {
                let what = match fs::read(&path) {
                    Err(e) if e.kind() == ErrorKind::PermissionDenied => b"closed".to_vec(),
                    read => read.unwrap(),
                };
                all.push((path, what));
            }
        }
    }
    all.sort();
    all
}

fn edit(dir: &Path, text: &str) {
    fs::write(dir.join("f"), text).unwrap();
}

fn log_entry(name: &str, index: u64, new_oid: Oid) -> LogRecord {
    LogRecord {
        refname: name.into(),
        update_index: index,
        update: Some(LogUpdate {
            old_oid: Oid::from_hex(&"0".repeat(40)).unwrap(),
            new_oid,
            name: b"t".to_vec(),
            email: b"t@example.com".to_vec(),
            time: 1_700_000_000,
            tz_offset: 0,
            message: b"WIP on main: by git\n".to_vec(),
        }),
    }
}

/// An entry of the stash as git writes it: only in the tables. It is the commit of `HEAD` here;
/// nobody gets so far as to look at it.
fn stash_in_the_tables(dir: &Path) {
    let stack = stack(dir);
    let head = stack.list_refs("refs/heads/main").unwrap()[0].1;
    let index = 1 + stack.verify().unwrap().max_update_index;
    let entry = log_entry("refs/stash", index, head);
    let stash = ("refs/stash".to_string(), RefValue::Direct(head));
    stack.append_transaction(vec![stash], vec![entry]).unwrap();
}

#[test]
fn no_stash_entry_goes_while_the_tables_have_others() {
    let git_only = |dir: &Path| stash_in_the_tables(dir);
    let git_first = |dir: &Path| {
        stash_in_the_tables(dir);
        edit(dir, "by arks\n");
        ok(dir, &["stash"]);
    };
    let arks_first = |dir: &Path| {
        edit(dir, "by arks\n");
        ok(dir, &["stash"]);
        stash_in_the_tables(dir);
    };
    let states: [&dyn Fn(&Path); 3] = [&git_only, &git_first, &arks_first];
    for make in states {
        let dir = repository();
        to_reftable(dir.path());
        make(dir.path());
        let before = state(dir.path());
        for args in [
            &["stash", "pop"][..],
            &["stash", "drop"],
            &["stash", "drop", "stash@{0}"],
            &["stash", "clear"],
        ] {
            let (code, said) = run(dir.path(), args);
            assert_eq!(code, 128, "{args:?}: {said}");
            assert!(said.contains("1 more in the reftable tables"), "{said}");
            assert_eq!(state(dir.path()), before, "{args:?}");
        }
    }
}

/// An entry that both know is no reason to refuse.
#[test]
fn the_stash_of_arks_alone_goes_as_before() {
    let dir = repository();
    let r = dir.path();
    to_reftable(r);
    edit(r, "edit\n");
    ok(r, &["stash"]);
    ok(r, &["stash", "pop"]);
    assert_eq!(fs::read_to_string(r.join("f")).unwrap(), "edit\n");
    ok(r, &["stash"]);
    ok(r, &["stash", "clear"]);
}

const WITH_AUTOSTASH: [&[&str]; 4] = [
    &["rebase", "--autostash", "main"],
    &["merge", "--autostash", "main"],
    &["pull", "--autostash", "--rebase", ".", "main"],
    &["pull", "--autostash", "--no-rebase", ".", "main"],
];

/// On `side`, whose commit is not in `main`, nor the one of `main` in `side`; `h` has an edit.
fn before_autostash() -> TempDir {
    let dir = repository();
    let r = dir.path();
    edit(r, "two\n");
    ok(r, &["commit", "-q", "-a", "-m", "two"]);
    ok(r, &["checkout", "-q", "side"]);
    fs::write(r.join("h"), "one\n").unwrap();
    ok(r, &["add", "h"]);
    ok(r, &["commit", "-q", "-m", "three"]);
    to_reftable(r);
    dir
}

/// The edits of `--autostash` are no entry, so nothing is taken from the stash.
#[test]
fn autostash_keeps_the_entries_of_git() {
    for args in WITH_AUTOSTASH {
        let dir = before_autostash();
        let r = dir.path();
        stash_in_the_tables(r);
        fs::write(r.join("h"), "edit\n").unwrap();
        let entries = || {
            let log = stack(r).log_of("refs/stash").unwrap();
            (log.len(), stack(r).list_refs("refs/stash").unwrap())
        };
        let before = entries();
        let (code, said) = run(r, args);
        assert_eq!(code, 0, "{args:?}: {said}");
        assert_eq!(fs::read_to_string(r.join("h")).unwrap(), "edit\n");
        assert_eq!(entries(), before, "{args:?}");
    }
}

#[test]
fn autostash_brings_the_edit_back() {
    for args in WITH_AUTOSTASH {
        let dir = before_autostash();
        let r = dir.path();
        fs::write(r.join("h"), "edit\n").unwrap();
        // Reflogs of git in the tables, as in a repository that git has made.
        let stack = stack(r);
        let head = stack.list_refs("refs/heads/side").unwrap()[0].1;
        for n in 0..3 {
            let entry = log_entry("HEAD", 100 + n, head);
            stack.append_transaction(vec![], vec![entry]).unwrap();
        }
        let (code, said) = run(r, args);
        assert_eq!(code, 0, "{args:?}: {said}");
        assert_eq!(fs::read_to_string(r.join("h")).unwrap(), "edit\n");
        assert_eq!(fs::read_to_string(r.join("f")).unwrap(), "two\n");
        assert!(stack.list_refs("refs/stash").unwrap().is_empty());
        assert_eq!(stack.log_of("HEAD").unwrap().len(), 3);
        for left in ["rebase-merge", "rebase-apply", "MERGE_AUTOSTASH"] {
            assert!(!r.join(".git").join(left).exists(), "{args:?}: {left}");
        }
    }
}

fn refused(dir: &Path, format: &str, lost: &str) {
    let before = state(dir);
    for more in [&[][..], &["--dry-run"]] {
        let args = [&["refs", "migrate", format], more].concat();
        let (code, said) = run(dir, &args);
        let want = format!(
            "fatal: refs migrate would lose {lost}; nothing was changed\n\
             hint: '--no-reflog' drops them and migrates\n"
        );
        assert_eq!((code, said), (128, want), "{args:?}");
        assert_eq!(state(dir), before, "{args:?}");
    }
}

#[test]
fn migrate_loses_no_reflog_without_a_word() {
    let dir = repository();
    let r = dir.path();
    let lost = "3 reflogs, with 0 stash entries";
    refused(r, "--ref-format=reftable", lost);
    edit(r, "edit\n");
    ok(r, &["stash"]);
    let lost = "4 reflogs, with 1 stash entry";
    refused(r, "--ref-format=reftable", lost);
    to_reftable(r);
    stash_in_the_tables(r);
    let lost = "1 reflog, with 1 stash entry";
    refused(r, "--ref-format=files", lost);
    ok(r, &["refs", "migrate", "--ref-format=files", "--no-reflog"]);
    ok(r, &["rev-parse", "--verify", "refs/heads/side"]);
}

/// What arks migrates has no reflog in the tables, so the way back needs no option; the files
/// of the reflogs that are still there do not count.
#[test]
fn the_way_back_needs_no_option() {
    let dir = repository();
    let r = dir.path();
    to_reftable(r);
    assert!(r.join(".git/logs/HEAD").exists());
    ok(r, &["refs", "migrate", "--ref-format=files", "--dry-run"]);
    ok(r, &["refs", "migrate", "--ref-format=files"]);
    ok(r, &["rev-parse", "--verify", "refs/heads/side"]);

    // Nor does the way there, without a reflog.
    let dir = repository();
    let r = dir.path();
    fs::remove_dir_all(r.join(".git/logs")).unwrap();
    ok(r, &["refs", "migrate", "--ref-format=reftable"]);
    ok(r, &["refs", "migrate", "--ref-format=files"]);
}

/// A table of arks 1.3.16 with a block that is longer than its header says, with 72 refs.
#[test]
fn the_way_back_from_a_damaged_table() {
    for option in [&[][..], &["--no-reflog"]] {
        let dir = repository();
        let r = dir.path();
        to_reftable(r);
        let tables = r.join(".git/reftable");
        let table = include_bytes!("../../arks-refs/tests/reftable/blocks-too-long.ref");
        fs::write(tables.join("old.ref"), table).unwrap();
        fs::write(tables.join("tables.list"), "old.ref\n").unwrap();
        let back = ["refs", "migrate", "--ref-format=files"];
        ok(r, &[&back[..], option].concat());
        let heads = fs::read_dir(r.join(".git/refs/heads")).unwrap();
        assert_eq!(heads.count(), 71);
    }
}

/// The words and exit codes of git 2.56.1 while another process joins a table.
#[test]
fn a_locked_table_stops_no_write() {
    let dir = repository();
    let r = dir.path();
    to_reftable(r);
    let stack = stack(r);
    let table = stack.table_names().unwrap()[0].clone();
    let lock = stack.dir().join(format!("{table}.lock"));
    fs::write(&lock, "").unwrap();
    let locked = "error: unable to compact stack: data is locked\n";
    let mut told = false;
    for n in 0..4 {
        let name = format!("b{n}");
        let (code, said) = run(r, &["branch", &name]);
        assert_eq!(code, 0, "{said}");
        assert!(said.is_empty() || said == locked, "{said}");
        told |= said == locked;
        ok(r, &["rev-parse", "--verify", &name]);
    }
    assert!(told);
    assert_eq!(run(r, &["pack-refs", "--all"]), (255, locked.to_string()));
    let (code, said) = run(r, &["gc", "-q"]);
    let want = format!("{locked}error: failed to run pack-refs\n");
    assert_eq!((code, said), (0, want));
    fs::remove_file(&lock).unwrap();
    ok(r, &["pack-refs", "--all"]);
    assert_eq!(stack.table_names().unwrap().len(), 1);
}

/// What git 2.56.1 does then: a command that reads sees no refs, one that writes fails before any
/// change, and `prune` and `gc` delete what only the refs name.
fn as_git_when_unreadable(r: &Path, code: i32, what: &str) {
    let other = repository();
    let before = state(r);
    let unborn = "fatal: failed to resolve HEAD as a valid ref\n";
    let broken = "fatal: your current branch appears to be broken\n";
    for (args, code, said) in [
        (&["for-each-ref"][..], 0, Some("")),
        (&["status"], 0, Some("")),
        (&["log"], 128, Some(broken)),
        (&["branch"], 128, Some(unborn)),
        (&["branch", "new", &tip(r)], 128, Some(unborn)),
        (&["pack-refs", "--all"], code, Some("")),
        (&["update-ref", "refs/heads/new", &tip(r)], 128, None),
        (&["update-ref", "-d", "refs/heads/side"], 1, None),
        (&["symbolic-ref", "HEAD", "refs/heads/side"], 1, None),
        (&["tag", "new", &tip(r)], 128, None),
        (&["commit", "-q", "--allow-empty", "-m", "new"], 128, None),
        (&["reset", "-q", "--hard", &tip(r)], 1, None),
        (
            &["push", "-q", ".", &format!("{}:refs/heads/new", tip(r))],
            1,
            None,
        ),
        (
            &["fetch", "-q", other.path().to_str().unwrap(), "main"],
            code,
            None,
        ),
        (&["refs", "migrate", "--ref-format=files"], 255, None),
        (&["fsck"], 128, None),
    ] {
        let (got, text) = run(r, args);
        assert_eq!(got, code, "{what}, {args:?}: {text}");
        match said {
            Some(said) => assert_eq!(text, said, "{what}, {args:?}"),
            None => assert!(!text.is_empty(), "{what}, {args:?}"),
        }
        assert_eq!(state(r), before, "{what}, {args:?}");
    }
}

/// The commit of the branches, from a file beside the repository's own data.
fn tip(dir: &Path) -> String {
    fs::read_to_string(dir.join(".git/arks/tip")).unwrap()
}

#[test]
fn a_list_or_table_that_cannot_be_read_is_as_in_git() {
    let made = || {
        let dir = repository();
        let r = dir.path();
        to_reftable(r);
        let RefTarget::Direct(tip) = stack(r).read_ref("refs/heads/side").unwrap() else {
            panic!("a symbolic ref");
        };
        // What arks logged in files stays, also when the tables cannot be read.
        fs::remove_dir_all(r.join(".git/logs")).unwrap();
        fs::create_dir_all(r.join(".git/arks")).unwrap();
        fs::write(r.join(".git/arks/tip"), tip.to_hex()).unwrap();
        dir
    };
    let tables = |r: &Path| r.join(".git/reftable");
    let list = |r: &Path| tables(r).join("tables.list");
    let table = |r: &Path| tables(r).join(stack(r).table_names().unwrap().pop().unwrap());
    let kept = |r: &Path| r.join(".git/arks/kept");
    type Place<'a> = &'a dyn Fn(&Path) -> PathBuf;
    type Damage = fn(&Path);
    let directory: Damage = |path| fs::create_dir(path).unwrap();
    let missing: Damage = |_| {};
    let cut: Damage = |path| fs::write(path, "REFT").unwrap();
    #[allow(unused_mut)]
    let mut cases: Vec<(&str, Place, Damage, i32)> = vec![
        ("a directory for the list", &list, directory, 254),
        ("no table", &table, missing, 252),
        ("a table that is cut off", &table, cut, 253),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let closed: Damage = |path| {
            fs::write(path, "").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        };
        // Root reads them all the same.
        let probe = TempDir::new().unwrap();
        closed(&probe.path().join("f"));
        if fs::read(probe.path().join("f")).is_err() {
            cases.push(("a closed list", &list, closed, 254));
            cases.push(("a closed table", &table, closed, 255));
        }
    }
    for (what, place, damage, code) in cases {
        for delete in [&["prune", "--expire=now"][..], &["gc", "-q", "--prune=now"]] {
            let dir = made();
            let r = dir.path();
            let place = place(r);
            fs::rename(&place, kept(r)).unwrap();
            damage(&place);
            if delete[0] == "prune" {
                as_git_when_unreadable(r, code, what);
            }
            let (got, said) = run(r, delete);
            assert_eq!(got, 0, "{what}, {delete:?}: {said}");
            let failed = "error: failed to run pack-refs\n";
            assert_eq!(said, if delete[0] == "gc" { failed } else { "" }, "{what}");
            let (got, _) = run(r, &["cat-file", "-e", &tip(r)]);
            assert_ne!(got, 0, "{what}, {delete:?}");
        }
    }
}

#[test]
fn a_name_that_fits_into_no_block_is_refused_as_in_git() {
    let dir = repository();
    let r = dir.path();
    to_reftable(r);
    let before = state(r);
    let name = "x/".repeat(2100) + "x";
    let (code, said) = run(r, &["branch", &name]);
    let want = "fatal: reftable: transaction failure: entry too large\n";
    assert_eq!((code, said.as_str()), (128, want));
    assert_eq!(state(r), before);
}

/// Reflogs of arks are files also beside tables; expiring them locks the refs in the tables.
#[test]
fn gc_beside_reflogs_in_files() {
    let dir = repository();
    let r = dir.path();
    to_reftable(r);
    fs::write(r.join("f"), "two\n").unwrap();
    ok(r, &["commit", "-qam", "two"]);
    assert!(r.join(".git/logs/refs/heads/main").is_file());
    ok(r, &["gc", "-q"]);
    ok(r, &["gc", "-q", "--prune=now"]);
    ok(r, &["fsck"]);
    assert!(!r.join(".git/reftable/tables.list.lock").exists());
}
