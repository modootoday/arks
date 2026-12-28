//! The version of an index, the order of its entries and the checksum at its end. Zeros (`index.skipHash`) and a wrong one stop no command;
//! only `fsck` names a wrong one.
//!
//! Git behaviour: <https://git-scm.com/docs/git-config>, `index.skipHash`, and git 2.56.1.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn run(dir: &Path, line: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(line.split_whitespace())
        .stdin(Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap()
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

/// A new repository `name`: `f` is 1 in `HEAD` and 2 in the work tree, `g` is staged,
/// and the branch `side` has neither change.
fn repository(tmp: &Path, name: &str) -> PathBuf {
    let dir = tmp.join(name);
    fs::create_dir(&dir).unwrap();
    ok(&dir, "init -q -b main");
    for (key, value) in [("maintenance.auto", "false"), ("core.autocrlf", "false")] {
        ok(&dir, &format!("config {key} {value}"));
    }
    for text in ["0", "1"] {
        write(&dir, "f", text);
        write(&dir, "g", "0");
        ok(&dir, "add .");
        ok(&dir, &format!("commit -q -m {text}"));
    }
    ok(&dir, "branch side HEAD~1");
    write(&dir, "f", "edited");
    write(&dir, "g", "staged");
    ok(&dir, "add g");
    dir
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Zeros,
    Wrong,
}

fn damage(index: &Path, kind: Kind) {
    let mut bytes = fs::read(index).unwrap();
    let end = bytes.len() - 20;
    match kind {
        Kind::Zeros => bytes[end..].fill(0),
        Kind::Wrong => bytes[end] ^= 1,
    }
    fs::write(index, bytes).unwrap();
}

/// Commands that end with 0 on a good index.
const COMMANDS: &[&str] = &[
    "status --porcelain",
    "diff",
    "diff --cached",
    "ls-files -s",
    "add f",
    "commit -q -m x",
    "commit -q -a -m x",
    "commit -q -m x -- f",
    "rm -q --cached g",
    "mv g h",
    "checkout -q HEAD -- f",
    "checkout -q -f",
    "checkout -q -f side",
    "restore f",
    "restore --staged g",
    "reset -q",
    "reset -q -- g",
    "reset -q --hard",
    "reset -q --hard HEAD~1",
    "reset -q --soft HEAD~1",
    "merge -q HEAD",
    "stash -q",
    "write-tree",
    "read-tree HEAD",
    "update-index --add f",
    "clean -n -q",
    "gc -q",
    "prune",
];

#[test]
fn zeros_or_a_wrong_checksum_stop_no_command() {
    let tmp = tempfile::tempdir().unwrap();
    for (n, line) in COMMANDS.iter().enumerate() {
        let mut ends = Vec::new();
        for kind in [None, Some(Kind::Zeros), Some(Kind::Wrong)] {
            let dir = repository(tmp.path(), &format!("{n}-{}", ends.len()));
            if let Some(kind) = kind {
                damage(&dir.join(".git/index"), kind);
            }
            let out = run(&dir, line);
            assert_eq!(out.status.code(), Some(0), "{line} {kind:?}: {out:?}");
            assert!(out.stderr.is_empty(), "{line} {kind:?}: {out:?}");
            let files = ["f", "g", "h"].map(|name| fs::read(dir.join(name)).ok());
            let entries = ok(&dir, "ls-files -s");
            let tree = ok(&dir, "rev-parse HEAD^{tree}");
            ends.push((out.stdout, files, entries, tree));
        }
        assert_eq!(ends[1], ends[0], "{line}, zeros");
        assert_eq!(ends[2], ends[0], "{line}, wrong");
    }
}

/// `fsck` looks at the indexes of all worktrees.
#[test]
fn only_fsck_names_a_wrong_checksum() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = repository(tmp.path(), "r");
    ok(&dir, "worktree add -q --detach ../linked");
    let linked = tmp.path().join("linked");
    let own = dir.join(".git/index");
    let other = dir.join(".git/worktrees/linked/index");
    let check = |dir: &Path, line: &str| {
        let out = run(dir, line);
        let error = String::from_utf8(out.stderr).unwrap();
        (out.status.code(), error)
    };
    let named = "error: bad index file sha1 signature\nfatal: index file corrupt\n";
    for index in [&own, &other] {
        let good = fs::read(index).unwrap();
        damage(index, Kind::Zeros);
        assert_eq!(check(&dir, "fsck").0, Some(0));
        fs::write(index, &good).unwrap();
        damage(index, Kind::Wrong);
        for place in [&dir, &linked] {
            for line in ["fsck", "fsck --cache HEAD", "fsck --connectivity-only"] {
                assert_eq!(check(place, line), (Some(128), named.into()), "{line}");
            }
            assert_eq!(check(place, "fsck HEAD").0, Some(0));
        }
        fs::write(index, good).unwrap();
    }
    assert_eq!(check(&dir, "fsck").0, Some(0));
}

/// Without an index a file is one that git does not know: `reset --merge` keeps it.
#[test]
fn reset_merge_without_an_index_keeps_an_edited_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = repository(tmp.path(), "r");
    fs::remove_file(dir.join(".git/index")).unwrap();
    let head = ok(&dir, "rev-parse HEAD");
    let out = run(&dir, "reset -q --merge HEAD~1");
    assert_eq!(out.status.code(), Some(128), "{out:?}");
    assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), "edited");
    assert_eq!(ok(&dir, "rev-parse HEAD"), head);
}

/// What the last bytes of an index file are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Zeros,
    Checksum,
}

fn end_of(index: &Path) -> End {
    let bytes = fs::read(index).unwrap();
    if bytes[bytes.len() - 20..].iter().all(|b| *b == 0) {
        End::Zeros
    } else {
        End::Checksum
    }
}

/// `index.skipHash` decides, and without it `feature.manyFiles`.
#[test]
fn zeros_are_written_where_the_configuration_asks_for_them() {
    let tmp = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], End)] = &[
        (&[], End::Checksum),
        (&["index.skipHash true"], End::Zeros),
        (&["index.skipHash 1"], End::Zeros),
        (&["index.skipHash false"], End::Checksum),
        (&["feature.manyFiles true"], End::Zeros),
        (
            &["feature.manyFiles true", "index.skipHash false"],
            End::Checksum,
        ),
        (
            &["feature.manyFiles false", "index.skipHash true"],
            End::Zeros,
        ),
    ];
    let commands = [
        "add f",
        "rm -q --cached g",
        "reset -q",
        "reset -q --hard",
        "checkout -q -f side",
        "read-tree HEAD",
        "commit -q -a -m x",
        "stash -q",
    ];
    for (n, (settings, end)) in cases.iter().enumerate() {
        for (m, line) in commands.iter().enumerate() {
            let dir = repository(tmp.path(), &format!("{n}-{m}"));
            for setting in *settings {
                ok(&dir, &format!("config {setting}"));
            }
            ok(&dir, line);
            let index = dir.join(".git/index");
            assert_eq!(end_of(&index), *end, "{line} {settings:?}");
            ok(&dir, "fsck");
            ok(&dir, "status --porcelain");
        }
    }
}

/// Every other place that an index is written to.
#[test]
fn zeros_are_written_into_other_index_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = repository(tmp.path(), "r");
    let own = dir.join(".git/index");
    ok(&dir, "-c index.skipHash=true add f");
    assert_eq!(end_of(&own), End::Zeros, "-c");
    ok(&dir, "reset -q");
    assert_eq!(end_of(&own), End::Checksum, "no setting any more");

    ok(&dir, "config index.skipHash true");
    ok(&dir, "read-tree --index-output=.git/other HEAD");
    assert_eq!(
        end_of(&dir.join(".git/other")),
        End::Zeros,
        "--index-output"
    );
    ok(&dir, "worktree add -q --detach ../linked");
    let linked = dir.join(".git/worktrees/linked/index");
    assert_eq!(end_of(&linked), End::Zeros, "worktree add");
    ok(tmp.path(), "clone -q -c index.skipHash=true r copy");
    let copy = tmp.path().join("copy/.git/index");
    assert_eq!(end_of(&copy), End::Zeros, "clone");
}

#[test]
fn a_value_that_is_no_boolean_ends_a_command_and_leaves_the_index() {
    let tmp = tempfile::tempdir().unwrap();
    for (n, key) in ["index.skipHash", "feature.manyFiles"].iter().enumerate() {
        let dir = repository(tmp.path(), &n.to_string());
        ok(&dir, &format!("config {key} maybe"));
        let index = dir.join(".git/index");
        let before = fs::read(&index).unwrap();
        let key = key.to_ascii_lowercase();
        let named = format!("fatal: bad boolean config value 'maybe' for '{key}'\n");
        for line in [
            "add f",
            "reset -q",
            "reset -q --hard",
            "status",
            "ls-files",
            "grep edited",
        ] {
            let out = run(&dir, line);
            assert_eq!(out.status.code(), Some(128), "{line}: {out:?}");
            assert_eq!(String::from_utf8_lossy(&out.stderr), named, "{line}");
            assert_eq!(fs::read(&index).unwrap(), before, "{line}");
            assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), "edited");
        }
    }
}

/// The version of an index file.
fn version_of(index: &Path) -> u8 {
    fs::read(index).unwrap()[7]
}

/// An index keeps its version. One that is made anew has the version of the configuration, and
/// so has one that `read-tree` makes without `-m`.
#[test]
fn a_new_index_has_the_version_that_is_configured() {
    let tmp = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], u8)] = &[
        (&[], 2),
        (&["index.version 4"], 4),
        (&["feature.manyFiles true"], 4),
        (&["feature.manyFiles true", "index.version 2"], 2),
    ];
    let commands = [
        ("add f", false),
        ("reset -q", false),
        ("reset -q --hard", false),
        ("read-tree -m HEAD", false),
        ("read-tree HEAD", true),
        ("read-tree --empty", true),
    ];
    for (n, (settings, version)) in cases.iter().enumerate() {
        for (m, (line, is_new)) in commands.iter().enumerate() {
            for present in [Some(2), Some(4), None] {
                let name = format!("{n}-{m}-{}", present.unwrap_or(0));
                let dir = repository(tmp.path(), &name);
                let index = dir.join(".git/index");
                match present {
                    Some(old) => {
                        ok(&dir, &format!("update-index --index-version {old}"));
                        assert_eq!(version_of(&index), old);
                    }
                    None => fs::remove_file(&index).unwrap(),
                }
                for setting in *settings {
                    ok(&dir, &format!("config {setting}"));
                }
                ok(&dir, line);
                let wanted = present.filter(|_| !is_new).unwrap_or(*version);
                assert_eq!(
                    version_of(&index),
                    wanted,
                    "{line} {settings:?} {present:?}"
                );
                ok(&dir, "ls-files -s");
            }
        }
    }
}

#[test]
fn a_version_that_is_none_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = repository(tmp.path(), "r");
    let index = dir.join(".git/index");
    let out = run(&dir, "-c index.version=9 read-tree HEAD");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let warning = "warning: index.version set, but the value is invalid.\nUsing version 3\n";
    assert_eq!(String::from_utf8_lossy(&out.stderr), warning);
    assert_eq!(version_of(&index), 2);

    let before = fs::read(&index).unwrap();
    for line in ["add f", "status", "read-tree HEAD"] {
        let out = run(&dir, &format!("-c index.version=x {line}"));
        assert_eq!(out.status.code(), Some(128), "{line}: {out:?}");
        let error = String::from_utf8_lossy(&out.stderr);
        let named = "fatal: bad numeric config value 'x' for 'index.version'";
        assert!(error.starts_with(named), "{line}: {error}");
        assert_eq!(fs::read(&index).unwrap(), before, "{line}");
    }
}

/// `read-tree` without `-m` does not need the present index.
#[test]
fn read_tree_replaces_an_index_that_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    for (n, line) in ["read-tree HEAD", "read-tree --empty"].iter().enumerate() {
        let dir = repository(tmp.path(), &n.to_string());
        let index = dir.join(".git/index");
        ok(&dir, line);
        let wanted = ok(&dir, "ls-files -s");
        let whole = fs::read(&index).unwrap();
        for damaged in [&b"DIRX"[..], &b""[..], &b"DIRC\0\0\0\x02\0\0\0\x05cut"[..]] {
            fs::write(&index, damaged).unwrap();
            ok(&dir, line);
            assert_eq!(ok(&dir, "ls-files -s"), wanted, "{line} {damaged:?}");
            assert_eq!(fs::read(&index).unwrap(), whole, "{line} {damaged:?}");
            assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), "edited");
        }
    }
}

/// The entries of `f` and `g` change places, or `g` gets the name `f`.
fn put_out_of_order(index: &Path, twice: bool) {
    const HEADER: usize = 12;
    const ENTRY: usize = 64;
    let mut bytes = fs::read(index).unwrap();
    let (f, g) = bytes[HEADER..HEADER + 2 * ENTRY].split_at_mut(ENTRY);
    assert_eq!((f[62], g[62]), (b'f', b'g'));
    if twice {
        g[62] = b'f';
    } else {
        f.swap_with_slice(g);
    }
    let end = bytes.len() - 20;
    bytes[end..].fill(0);
    fs::write(index, bytes).unwrap();
}

#[test]
fn entries_out_of_order_stop_only_fsck() {
    let tmp = tempfile::tempdir().unwrap();
    let named = [
        "fatal: unordered stage entries in index\n",
        "fatal: multiple stage entries for merged file 'f'\n",
    ];
    for (twice, named) in [false, true].into_iter().zip(named) {
        let dir = repository(tmp.path(), &format!("fsck-{twice}"));
        put_out_of_order(&dir.join(".git/index"), twice);
        let out = run(&dir, "fsck");
        assert_eq!(out.status.code(), Some(128), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), named);
    }
    for (n, line) in [
        "rm -q --cached g",
        "checkout -q -b new",
        "add f",
        "reset -q",
    ]
    .iter()
    .enumerate()
    {
        let dir = repository(tmp.path(), &n.to_string());
        put_out_of_order(&dir.join(".git/index"), false);
        ok(&dir, line);
        ok(&dir, "ls-files -s");
        assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), "edited");
    }
}
