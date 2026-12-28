//! Mails that make a file executable, or change or rename one that is.
//! Compared with git: the exit code, the index, the commit and the files.
//! Cite: <https://git-scm.com/docs/git-am>, <https://git-scm.com/docs/git-apply> (`--index`).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
const EDITED: &str = "1\n2\n3\n4\n5\n6\n7\n8\nnine\n";
const NAMES: [&str; 5] = ["f", "x", "h", "n", "u"];

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    let text = String::from_utf8_lossy(&text).into_owned();
    (out.status.code(), text)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

fn write(dir: &Path, name: &str, text: &str) {
    fs::write(dir.join(name), text).unwrap();
}

fn chmod(dir: &Path, name: &str, mode: u32) {
    fs::set_permissions(dir.join(name), fs::Permissions::from_mode(mode)).unwrap();
}

type Change = fn(&Path);

/// The changes of a mail. `f` is a file and `x` an executable one.
const CHANGES: [(&str, Change); 10] = [
    ("executable", |dir| chmod(dir, "f", 0o755)),
    ("executable with an edit", |dir| {
        write(dir, "f", EDITED);
        chmod(dir, "f", 0o755);
    }),
    ("not executable", |dir| chmod(dir, "x", 0o644)),
    ("an edit of an executable", |dir| {
        write(dir, "x", "an\nexecutable\nprogram\n");
    }),
    ("an edit", |dir| write(dir, "f", EDITED)),
    ("another name", |dir| drop(git(dir, &["mv", "f", "h"]))),
    ("another name of an executable", |dir| {
        git(dir, &["mv", "x", "h"]);
    }),
    ("another name and executable", |dir| {
        git(dir, &["mv", "f", "h"]);
        chmod(dir, "h", 0o755);
    }),
    ("a new executable", |dir| {
        write(dir, "n", "new\n");
        chmod(dir, "n", 0o755);
    }),
    ("an executable goes", |dir| {
        fs::remove_file(dir.join("x")).unwrap();
    }),
];

/// What our side did after the base.
const OURS: [(&str, Change); 3] = [
    ("nothing", |_| ()),
    ("executable", |dir| chmod(dir, "f", 0o755)),
    ("an edit", |dir| {
        write(dir, "f", "one\n2\n3\n4\n5\n6\n7\n8\n9\n")
    }),
];

fn commit(dir: &Path, message: &str) {
    let known = git(dir, &["ls-files"]);
    for name in NAMES {
        if dir.join(name).exists() || known.lines().any(|line| line == name) {
            git(dir, &["update-index", "--add", "--remove", name]);
        }
    }
    git(dir, &["commit", "-qm", message]);
}

/// `main` with the change `ours`, and the change `theirs` as `.git/mail`.
fn repository(dir: &Path, ours: Change, theirs: Change) {
    git(dir, &["init", "-q", "-b", "main"]);
    write(dir, "f", LINES);
    write(dir, "x", "an\nexecutable\nfile\n");
    chmod(dir, "x", 0o755);
    commit(dir, "base");
    git(dir, &["checkout", "-qb", "side"]);
    theirs(dir);
    commit(dir, "side");
    let mail = git(dir, &["format-patch", "-1", "--stdout"]);
    fs::write(dir.join(".git/mail"), mail).unwrap();
    git(dir, &["checkout", "-qf", "main"]);
    ours(dir);
    write(dir, "u", "ours\n");
    commit(dir, "ours");
}

/// The index, the commit, what `status` says, and each file with its mode and text.
fn state(dir: &Path) -> [String; 4] {
    let mut files = String::new();
    for name in NAMES {
        if let Ok(text) = fs::read_to_string(dir.join(name)) {
            let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode();
            files.push_str(&format!("{name}, {}: {text}", mode & 0o100 != 0));
        }
    }
    let index = git(dir, &["ls-files", "-s"]);
    let status = git(dir, &["status", "--porcelain"]);
    [index, git(dir, &["rev-parse", "HEAD"]), status, files]
}

fn has_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

#[test]
fn the_commit_has_the_modes_of_the_mail() {
    if !has_git() {
        return;
    }
    for (ours, our_change) in OURS {
        for (theirs, their_change) in CHANGES {
            for options in [&[][..], &["-3"]] {
                let [expected, got] = ["git", ARKS].map(|program| {
                    let outer = tempfile::tempdir().unwrap();
                    let dir = outer.path();
                    repository(dir, our_change, their_change);
                    let args = [&["am"], options, &[".git/mail"]].concat();
                    let (code, _) = run(program, dir, &args);
                    (code, state(dir))
                });
                let name = format!("ours: {ours}, theirs: {theirs}, {options:?}");
                assert_eq!(got, expected, "{name}");
            }
        }
    }
}

/// The mode comes with `--continue` when it was staged by hand.
#[test]
fn a_mode_that_was_staged_by_hand() {
    if !has_git() {
        return;
    }
    let [expected, got] = ["git", ARKS].map(|program| {
        let outer = tempfile::tempdir().unwrap();
        let dir = outer.path();
        let ours: Change = |dir| write(dir, "f", "another file\n");
        repository(dir, ours, |dir| write(dir, "f", EDITED));
        assert_eq!(run(program, dir, &["am", ".git/mail"]).0, Some(128));
        chmod(dir, "f", 0o755);
        git(dir, &["add", "f"]);
        (run(program, dir, &["am", "--continue"]).0, state(dir))
    });
    assert_eq!(got, expected);
}

/// Modes that git itself does not write come from other programs.
#[test]
fn modes_that_no_commit_has() {
    if !has_git() {
        return;
    }
    let rows: [(&str, Change, &str, &[&str]); 3] = [
        (
            "f",
            |dir| chmod(dir, "f", 0o755),
            "new mode 100755",
            &["100775", "100700"],
        ),
        (
            "x",
            |dir| chmod(dir, "x", 0o644),
            "new mode 100644",
            &["100600", "100611", "100444"],
        ),
        (
            "n",
            |dir| {
                write(dir, "n", "new\n");
                chmod(dir, "n", 0o755);
            },
            "new file mode 100755",
            &["100775", "100654"],
        ),
    ];
    for (file, change, line, modes) in rows {
        for mode in modes {
            for options in [&[][..], &["-3"]] {
                let [expected, got] = ["git", ARKS].map(|program| {
                    let outer = tempfile::tempdir().unwrap();
                    let dir = outer.path();
                    repository(dir, |_| (), change);
                    let mail = fs::read_to_string(dir.join(".git/mail")).unwrap();
                    let words = line.rsplit_once(' ').unwrap().0;
                    let changed = mail.replace(line, &format!("{words} {mode}"));
                    assert_ne!(changed, mail);
                    fs::write(dir.join(".git/mail"), changed).unwrap();
                    let args = [&["am"], options, &[".git/mail"]].concat();
                    (run(program, dir, &args).0, state(dir))
                });
                assert_eq!(got, expected, "{file} {mode} {options:?}");
            }
        }
    }
}

/// A stopped `rebase --apply` keeps its state where `am` has its own. A mail is refused then, and
/// nothing of the rebase is touched.
#[test]
fn a_mail_with_modes_beside_a_stopped_rebase() {
    if !has_git() {
        return;
    }
    let rows: [&[&str]; 4] = [
        &["am", ".git/mail"],
        &["am", "-3", ".git/mail"],
        &["am", "--reject", ".git/mail"],
        &["am", "--continue"],
    ];
    for args in rows {
        let [expected, got] = ["git", ARKS].map(|program| {
            let outer = tempfile::tempdir().unwrap();
            let dir = outer.path();
            let ours: Change = |dir| write(dir, "f", "another file\n");
            repository(dir, ours, |dir| {
                write(dir, "f", EDITED);
                chmod(dir, "f", 0o755);
            });
            // Both begin with the state that git leaves.
            assert_eq!(run("git", dir, &["rebase", "--apply", "side"]).0, Some(1));
            let before = (state(dir), rebase_state(dir));
            let (code, _) = run(program, dir, args);
            assert_eq!(
                (state(dir), rebase_state(dir)),
                before,
                "{program} {args:?}"
            );
            code
        });
        assert_eq!(got, expected, "{args:?}");
    }
}

/// The names and the bytes of the files in `.git/rebase-apply`.
fn rebase_state(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let entries = fs::read_dir(dir.join(".git/rebase-apply")).unwrap();
    let mut files: Vec<_> = entries
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, fs::read(entry.path()).unwrap())
        })
        .collect();
    files.sort();
    files
}
