//! `notes` keeps what other tools and other processes put under a notes ref.
//!
//! Skipped when `git` is not on PATH.

use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn command(program: &str, dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    // Leaves the text as it is.
    cmd.env("GIT_EDITOR", "true");
    cmd.args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("XDG_CONFIG_HOME", dir.join("no-such-dir"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Notes Tester")
        .env("GIT_AUTHOR_EMAIL", "notes@example.com")
        .env("GIT_COMMITTER_NAME", "Notes Tester")
        .env("GIT_COMMITTER_EMAIL", "notes@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    cmd
}

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    command(program, dir, args).output().expect("spawn")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn git_available() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

fn repository(commits: usize) -> TempDir {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main", "."]);
    for n in 1..=commits {
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", &format!("c{n}")],
        );
    }
    dir
}

/// A commit whose tree has `entries`: mode, content and path.
fn tree_commit(dir: &Path, parent: Option<&str>, entries: &[(&str, &str, &str)]) -> String {
    let index = dir.join(".git/notes-test-index");
    let _ = std::fs::remove_file(&index);
    let with_index = |args: &[&str]| {
        let out = command("git", dir, args)
            .env("GIT_INDEX_FILE", &index)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {err}");
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    };
    for (mode, content, path) in entries {
        std::fs::write(dir.join(".git/content"), content).unwrap();
        let blob = git(dir, &["hash-object", "-w", "--no-filters", ".git/content"]);
        let info = format!("{mode},{blob},{path}");
        with_index(&["update-index", "--add", "--cacheinfo", &info]);
    }
    let tree = with_index(&["write-tree"]);
    let mut args = vec!["commit-tree", &tree, "-m", "notes"];
    if let Some(parent) = parent {
        args.extend(["-p", parent]);
    }
    git(dir, &args)
}

#[test]
fn entries_that_are_no_notes_stay_as_they_are() {
    if !git_available() {
        return;
    }
    let steps: &[&[&str]] = &[
        &["notes", "list"],
        &["notes", "add", "-m", "new", "HEAD"],
        &["notes", "append", "-m", "more", "HEAD~2"],
        &["notes", "copy", "HEAD~2", "HEAD~1"],
        &["notes", "list"],
        &["notes", "remove", "HEAD"],
        &["notes", "prune", "-v"],
        &["notes", "merge", "-s", "ours", "side"],
        &["notes", "show", "HEAD~2"],
    ];
    let seen = ["git", ARKS].map(|program| {
        let dir = repository(4);
        let dir = dir.path();
        let id = |rev: &str| git(dir, &["rev-parse", rev]);
        let (old, upper) = (id("HEAD~2"), id("HEAD~3").to_uppercase());
        let fan_out = format!("{}/{}", &old[..2], &old[2..]);
        let inside = format!("{}/readme", &old[..2]);
        let entries = [
            ("100755", "old\n", fan_out.as_str()),
            ("100644", "text\n", &inside),
            ("100644", "upper\n", &upper),
            ("100644", "text\n", "dir/readme"),
            ("100755", "run\n", "run"),
            ("120000", "run", "link"),
        ];
        let base = tree_commit(dir, None, &entries);
        let mut other = entries[..5].to_vec();
        other.push(("100644", "theirs\n", "theirs"));
        let side = tree_commit(dir, Some(&base), &other);
        git(dir, &["update-ref", "refs/notes/commits", &base]);
        git(dir, &["update-ref", "refs/notes/side", &side]);
        let mut seen = Vec::new();
        for args in steps {
            let out = run(program, dir, args);
            seen.push((
                *args,
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                git(dir, &["ls-tree", "-r", "refs/notes/commits"]),
            ));
        }
        seen
    });
    for (git, arks) in seen[0].iter().zip(&seen[1]) {
        assert_eq!(git, arks);
    }
    assert!(seen[1].last().unwrap().3.contains("\tdir/readme"));
}

#[test]
fn a_lock_that_stays_is_refused_as_git_does() {
    if !git_available() {
        return;
    }
    let steps: &[&[&str]] = &[
        &["notes", "add", "-m", "x", "HEAD"],
        &["notes", "append", "-m", "x", "HEAD~1"],
        &["notes", "copy", "HEAD~1", "HEAD"],
        &["notes", "remove", "HEAD~1"],
        &["notes", "merge", "side"],
        &["notes", "prune"],
        &["notes", "show", "HEAD~1"],
    ];
    let seen = ["git", ARKS].map(|program| {
        let dir = repository(3);
        let dir = dir.path();
        git(dir, &["notes", "add", "-m", "a", "HEAD~1"]);
        git(dir, &["notes", "--ref", "side", "add", "-m", "b", "HEAD~2"]);
        let lock = dir.join(".git/refs/notes/commits.lock");
        std::fs::write(&lock, "").unwrap();
        let before = git(dir, &["rev-parse", "refs/notes/commits"]);
        let seen = steps.iter().map(|args| {
            let out = run(program, dir, args);
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            let refused = err.lines().find(|l| l.starts_with("fatal: "));
            let refused = refused.map(|l| l.split("Unable to create").next().unwrap().to_string());
            (*args, out.status.code(), refused)
        });
        let seen: Vec<_> = seen.collect();
        assert_eq!(git(dir, &["rev-parse", "refs/notes/commits"]), before);
        assert!(lock.exists());
        seen
    });
    assert_eq!(seen[0], seen[1]);
}

/// The same object with a note at more than one path of the tree.
#[test]
fn notes_of_one_object_at_two_paths_are_joined() {
    if !git_available() {
        return;
    }
    let texts: &[&[&str]] = &[
        &["flat\n", "fan\n"],
        &["flat", "fan"],
        &["flat\n\n", "fan\n\n"],
        &["", "fan\n"],
        &["flat\n", ""],
        &["\n", "fan\n"],
        &["same\n", "same\n"],
        &["one\n", "two\n", "three\n"],
    ];
    let commands: &[&[&str]] = &[
        &["notes", "list"],
        &["notes", "show", "HEAD~1"],
        &["notes", "add", "-m", "new", "HEAD"],
        &["notes", "append", "-m", "more", "HEAD~1"],
        &["notes", "copy", "HEAD~1", "HEAD"],
        &["notes", "remove", "HEAD~1"],
    ];
    let mut wrong = Vec::new();
    for texts in texts {
        let mut seen = Vec::new();
        for program in ["git", ARKS] {
            let dir = repository(2);
            let object = git(dir.path(), &["rev-parse", "HEAD~1"]);
            let paths = [
                object.clone(),
                format!("{}/{}", &object[..2], &object[2..]),
                format!("{}/{}/{}", &object[..2], &object[2..4], &object[4..]),
            ];
            let entries: Vec<(&str, &str, &str)> = texts
                .iter()
                .zip(&paths)
                .map(|(text, path)| ("100644", *text, path.as_str()))
                .collect();
            let start = tree_commit(dir.path(), None, &entries);
            for args in commands {
                git(dir.path(), &["update-ref", "refs/notes/commits", &start]);
                let out = run(program, dir.path(), args);
                seen.push((
                    out.status.code(),
                    String::from_utf8_lossy(&out.stdout).replace('\r', ""),
                    git(dir.path(), &["notes", "list"]),
                ));
            }
        }
        let (stock, ours) = seen.split_at(commands.len());
        for (args, (stock, ours)) in commands.iter().zip(stock.iter().zip(ours)) {
            if stock != ours {
                wrong.push(format!("{texts:?} {args:?}: git {stock:?}, arks {ours:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Texts in any encoding, with and without a newline at the end.
#[test]
fn the_text_of_a_note_is_kept_byte_by_byte() {
    if !git_available() {
        return;
    }
    let texts: &[&[u8]] = &[
        b"",
        b"\n",
        b"one",
        b"one\n",
        b"one\n\n",
        b"caf\xe9",
        b"caf\xe9\n\nb\xff\n",
        b"b\na\n\nb\n",
        "wide\u{3000}\n\u{a0}\n".as_bytes(),
    ];
    let other = b"th\xe9 \t\r\n\x0b\n\n\na\n";
    let commands: &[&[&str]] = &[
        &["show", "HEAD~1"],
        &["edit", "HEAD~1"],
        &["add", "-F", "other", "HEAD"],
        &["add", "--no-stripspace", "-F", "other", "HEAD"],
        &["add", "-f", "-C", "NOTE", "HEAD"],
        &["add", "-f", "-c", "NOTE", "HEAD"],
        &["append", "-F", "other", "HEAD~1"],
        &["append", "-C", "NOTE", "HEAD"],
        &["append", "-m", "more", "HEAD~1"],
        &["append", "-m", "more", "-m", "two", "HEAD~1"],
        &["append", "--separator=x", "-m", "more", "HEAD~1"],
        &["append", "--no-separator", "-m", "more", "HEAD~1"],
        &["add", "-f", "-C", "NOTE", "-m", "b", "HEAD"],
        &["add", "-f", "-m", "b", "-C", "NOTE", "HEAD"],
        &["add", "-f", "-C", "NOTE", "-C", "NOTE", "HEAD"],
        &["add", "-f", "-m", "b", "-C", "NOTE", "-m", "c", "HEAD"],
        &["add", "-f", "-C", "NOTE", "-m", "b", "-C", "NOTE", "HEAD"],
        &["add", "-f", "-m", "b", "-m", "", "-m", "c", "HEAD"],
        &["append", "-C", "NOTE", "-m", "b", "HEAD"],
        &["add", "-f", "--stripspace", "-C", "NOTE", "HEAD"],
        &["add", "--no-separator", "-C", "NOTE", "-m", "b", "HEAD"],
        &[
            "add",
            "--no-stripspace",
            "-m",
            "b",
            "-m",
            "",
            "-m",
            "c",
            "HEAD",
        ],
        &["add", "--no-stripspace", "-m", "", "-m", "c", "HEAD"],
        &["merge", "-s", "union", "theirs"],
        &["merge", "-q", "-s", "union", "theirs"],
        &["merge", "-s", "cat_sort_uniq", "theirs"],
        &["merge", "-s", "ours", "theirs"],
        &["merge", "-s", "theirs", "theirs"],
    ];
    let mut wrong = Vec::new();
    for text in texts {
        let mut seen = Vec::new();
        for program in ["git", ARKS] {
            let dir = repository(2);
            let path = dir.path();
            let object = git(path, &["rev-parse", "HEAD~1"]);
            let start = |content: &[u8]| {
                std::fs::write(path.join("other"), content).unwrap();
                let blob = git(path, &["hash-object", "-w", "--no-filters", "other"]);
                let info = format!("100644,{blob},{object}");
                (tree_of(path, &info), blob)
            };
            let (theirs, _) = start(other);
            git(path, &["update-ref", "refs/notes/theirs", &theirs]);
            let (ours, note) = start(text);
            std::fs::write(path.join("other"), other).unwrap();
            for args in commands {
                git(path, &["update-ref", "refs/notes/commits", &ours]);
                let args: Vec<&str> = std::iter::once("notes")
                    .chain(
                        args.iter()
                            .map(|a| if *a == "NOTE" { &note[..] } else { *a }),
                    )
                    .collect();
                let out = run(program, path, &args);
                let mut blobs = Vec::new();
                for line in git(path, &["notes", "list"]).lines() {
                    let blob = line.split(' ').next().unwrap();
                    let text = run("git", path, &["cat-file", "blob", blob]).stdout;
                    blobs.push(text.escape_ascii().to_string());
                }
                let shown = out.stdout.escape_ascii().to_string();
                seen.push((out.status.code(), shown, blobs));
            }
        }
        let (stock, ours) = seen.split_at(commands.len());
        for (args, (stock, ours)) in commands.iter().zip(stock.iter().zip(ours)) {
            if stock != ours {
                let text = text.escape_ascii();
                wrong.push(format!("{text} {args:?}: git {stock:?}, arks {ours:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A commit whose tree has one entry, `mode,object,path`.
fn tree_of(dir: &Path, info: &str) -> String {
    let index = dir.join(".git/notes-test-index");
    let _ = std::fs::remove_file(&index);
    let with_index = |args: &[&str]| {
        let mut cmd = command("git", dir, args);
        let out = cmd.env("GIT_INDEX_FILE", &index).output().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    };
    with_index(&["update-index", "--add", "--cacheinfo", info]);
    let tree = with_index(&["write-tree"]);
    git(dir, &["commit-tree", &tree, "-m", "notes"])
}
