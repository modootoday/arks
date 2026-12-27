//! What only a reflog in the tables of the reftable format names stays: `gc`, `prune`, `repack`
//! and `maintenance run` count it as git does, also when a table is damaged or missing.
//! Cite: <https://git-scm.com/docs/reftable>, <https://git-scm.com/docs/git-prune>,
//! <https://git-scm.com/docs/git-gc>.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const DELETE: &[&str] = &[
    "gc -q",
    "gc -q --prune=now",
    "prune --expire=now",
    "repack -q -a -d",
    "maintenance run --quiet",
];

/// `at <days>` sets the time of the commits.
const HELPERS: &str = r#"at() { GIT_AUTHOR_DATE="$((now - $1 * 86400)) +0000"; GIT_COMMITTER_DATE=$GIT_AUTHOR_DATE; }
now=$(date +%s); export GIT_AUTHOR_DATE GIT_COMMITTER_DATE; at 20
"#;

/// Made by git: three stashes, a lost commit of 20 days ago and one of today.
const LOST: &str = "set -e; git init -q -b main --ref-format=reftable .
git config gc.auto 0; git config maintenance.auto false
echo 1 > f; git add f; git commit -qm base
echo old > f; git commit -qam old; git reset -q --hard HEAD~1
for i in 1 2 3; do echo $i > f; git stash push -q -m s$i; done
at 0; echo new > f; git commit -qam new; git reset -q --hard HEAD~1; git branch other";

fn sh(dir: &Path, script: &str) -> (Option<i32>, String) {
    let mut command = Command::new("sh");
    command
        .args(["-c", &format!("exec 2>&1\n{HELPERS}{script}")])
        .current_dir(dir)
        .env("P", ARKS)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git");
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "n");
        command.env(format!("GIT_{who}_EMAIL"), "n@example.invalid");
    }
    let out = command.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

fn ok(dir: &Path, script: &str) -> String {
    let (code, text) = sh(dir, script);
    assert_eq!(code, Some(0), "{script}: {text}");
    text
}

/// Every object file is 20 days old.
fn objects_old(dir: &Path) {
    let old = SystemTime::now() - Duration::from_secs(20 * 86400);
    let mut directories = vec![dir.join(".git/objects")];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
            } else {
                fs::File::open(path).unwrap().set_modified(old).unwrap();
            }
        }
    }
}

/// The commits that are there, and the entries of the stash that git can show.
fn state(dir: &Path) -> String {
    ok(
        dir,
        "git cat-file --batch-all-objects --batch-check='%(objectname) %(objecttype)' | grep commit
for i in 0 1 2; do git show stash@{$i}:f; done; git reflog show --all --format='%gd %H %gs'",
    )
}

#[test]
#[ignore = "needs git 2.45 or later"]
fn what_git_logged_stays() {
    for joined in ["", "git pack-refs --all"] {
        for packed in ["", "git repack -q -a -d"] {
            for command in DELETE {
                let dir = TempDir::new().unwrap();
                let r = dir.path();
                ok(r, &format!("{LOST}\n{joined}\n{packed}"));
                objects_old(r);
                let before = state(r);
                ok(r, &format!("$P {command}"));
                let row = format!("{command}, {joined}, {packed}");
                assert_eq!(state(r), before, "{row}");
                assert_eq!(ok(r, "git fsck --no-dangling"), "", "{row}");
                ok(r, "$P fsck");
            }
        }
    }
}

/// A linked work tree has tables of its own, with the log of its `HEAD`.
#[test]
#[ignore = "needs git 2.45 or later"]
fn the_log_of_another_work_tree_counts() {
    for (from, other) in [(".", "w"), ("w", ".")] {
        for command in DELETE {
            let dir = TempDir::new().unwrap();
            let r = dir.path();
            let lose = format!(
                "git init -q -b main --ref-format=reftable .
git commit -q --allow-empty -m base; git worktree add -q --detach w
git -C {other} checkout -q --detach; git -C {other} commit -q --allow-empty -m lost
git -C {other} rev-parse HEAD > lost; git -C {other} checkout -q --detach HEAD~1"
            );
            ok(r, &lose);
            objects_old(r);
            ok(r, &format!("cd {from}; $P {command}"));
            let kind = ok(r, "git cat-file -t $(cat lost)");
            assert_eq!(kind, "commit\n", "{command} in {from}");
        }
    }
}

/// Something that happens to the newest table.
type Damage = (&'static str, fn(PathBuf));

/// As in git 2.56.1, the refs and reflogs count for nothing after the damage: `gc` and `prune`
/// delete the commit in `.git/named`.
fn damaged_tables_name_nothing(setup: &str, (name, damage): Damage) {
    for command in DELETE {
        let dir = TempDir::new().unwrap();
        let r = dir.path();
        ok(r, setup);
        objects_old(r);
        let tables = r.join(".git/reftable");
        let list = fs::read_to_string(tables.join("tables.list")).unwrap();
        damage(tables.join(list.lines().last().unwrap()));
        ok(r, &format!("$P {command}"));
        let there = sh(r, "$P cat-file -e $(cat .git/named)").0 == Some(0);
        let deletes = command.starts_with("gc") || command.starts_with("prune");
        assert_eq!(there, !deletes, "{command}, {name}");
    }
}

/// The table is written anew: git makes its tables read-only.
fn rewrite(table: PathBuf, change: fn(&mut Vec<u8>)) {
    let mut bytes = fs::read(&table).unwrap();
    change(&mut bytes);
    fs::remove_file(&table).unwrap();
    fs::write(table, bytes).unwrap();
}

const DAMAGES: [Damage; 3] = [
    ("another first letter", |table| {
        rewrite(table, |bytes| bytes[0] = b'z');
    }),
    ("cut", |table| {
        rewrite(table, |bytes| bytes.truncate(bytes.len() - 30));
    }),
    ("gone", |table| fs::remove_file(table).unwrap()),
];

/// The first byte of the log blocks says what they are; their place is in the footer.
const UNKNOWN_BLOCK: Damage = ("unknown block", |table| {
    rewrite(table, |bytes| {
        let place = bytes.len() - 20;
        let place = u64::from_be_bytes(bytes[place..place + 8].try_into().unwrap());
        let kind = &mut bytes[usize::try_from(place).unwrap()];
        assert_eq!(*kind, b'g');
        *kind = b'z';
    });
});

#[test]
#[ignore = "needs git 2.45 or later"]
fn a_damaged_table_of_git_names_nothing() {
    let setup = format!("{LOST}\ngit pack-refs --all; git rev-parse stash@{{1}} > .git/named");
    for damage in DAMAGES.into_iter().chain([UNKNOWN_BLOCK]) {
        damaged_tables_name_nothing(&setup, damage);
    }
}

/// The same without a git that knows the format: a table with logs of git beside those of arks.
#[test]
fn a_damaged_table_names_nothing() {
    let table = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../arks-refs/tests/reftable/only-logs-sha1.ref"
    );
    assert!(fs::metadata(table).is_ok());
    let setup = format!(
        "set -e; git init -q -b main .; git config gc.auto 0; echo 1 > f; git add f
git commit -qm 1; git rev-parse HEAD > .git/named; rm -rf .git/logs
$P refs migrate --ref-format=reftable --no-reflog
cp '{table}' .git/reftable/logs.ref; echo logs.ref >> .git/reftable/tables.list"
    );
    let dir = TempDir::new().unwrap();
    ok(dir.path(), &setup);
    ok(dir.path(), "$P gc -q");
    for damage in DAMAGES {
        damaged_tables_name_nothing(&setup, damage);
    }
}
