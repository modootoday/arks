//! A file that git does not track is not overwritten by a merged, picked,
//! reverted or replayed commit, and an ignored one is.
//!
//! Git behaviour: git-merge(1), pre-merge checks
//! <https://git-scm.com/docs/git-merge#_pre_merge_checks>, and gitignore(5)
//! <https://git-scm.com/docs/gitignore>.
//! `matches_stock_git` runs every case with stock git as well.

use std::fs;
use std::path::Path;
use std::process::Command;

const COMMANDS: &[&[&str]] = &[
    &["merge", "-m", "m", "topic"],
    &["cherry-pick", "topic~1"],
    &["revert", "--no-edit", "back"],
    &["rebase", "main"],
    &["rebase", "-i", "main"],
    &["rebase", "--apply", "main"],
];

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join(".git/none"))
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn");
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

/// `topic` adds `notes` in its second commit. For a `rebase`, HEAD is on
/// `topic` and its third commit has removed the file again (#1286); else HEAD
/// is on `main`. The last commit of `back` removes `notes`, too.
fn fixture(program: &str, dir: &Path, rebase: bool, ignored: bool) {
    let ok = |args: &[&str]| {
        let (code, out) = run(program, dir, args);
        assert_eq!(code, Some(0), "{program} {args:?}: {out}");
    };
    let commit = |name: &str, text: &str| {
        fs::write(dir.join(name), text).unwrap();
        ok(&["add", name]);
        ok(&["commit", "-q", "-m", name]);
    };
    ok(&["init", "-q", "-b", "main", "."]);
    commit("base", "base\n");
    commit("notes", "theirs\n");
    ok(&["rm", "-q", "notes"]);
    ok(&["commit", "-q", "-m", "gone"]);
    ok(&["branch", "back"]);
    ok(&["checkout", "-q", "-b", "topic"]);
    commit("one", "1\n");
    commit("notes", "theirs\n");
    if rebase {
        ok(&["rm", "-q", "notes"]);
        ok(&["commit", "-q", "-m", "gone again"]);
    } else {
        commit("three", "3\n");
    }
    ok(&["checkout", "-q", "main"]);
    commit("main", "main\n");
    if rebase {
        ok(&["checkout", "-q", "topic"]);
    }
    fs::write(dir.join("notes"), "mine\n").unwrap();
    if ignored {
        fs::create_dir_all(dir.join(".git/info")).unwrap();
        fs::write(dir.join(".git/info/exclude"), "notes\n").unwrap();
    }
}

#[derive(PartialEq, Debug)]
struct Outcome {
    code: Option<i32>,
    names_the_file: bool,
    notes: Option<String>,
    log: String,
    status: String,
}

fn outcome(program: &str, args: &[&str], ignored: bool) -> Outcome {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fixture(program, dir, args[0] == "rebase", ignored);
    let (code, said) = run(program, dir, args);
    let text = "untracked working tree files would be overwritten by merge:\n\tnotes\n";
    Outcome {
        code,
        names_the_file: said.contains(text),
        notes: fs::read_to_string(dir.join("notes"))
            .ok()
            .map(|t| t.replace("\r\n", "\n")),
        log: run(program, dir, &["log", "--format=%s"]).1,
        status: run(program, dir, &["status", "--porcelain"]).1,
    }
}

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn keeps_the_file(args: &[&str]) {
    let o = outcome(ARKS, args, false);
    assert_ne!(o.code, Some(0), "{args:?}");
    assert_eq!(o.notes.as_deref(), Some("mine\n"), "{args:?}");
    assert!(o.names_the_file, "{args:?}");
    assert_eq!(o.status, "?? notes\n", "{args:?}");
}

/// #1213
#[test]
fn a_merge_keeps_an_untracked_file() {
    for args in COMMANDS.iter().filter(|a| a[0] != "rebase") {
        keeps_the_file(args);
    }
}

/// #1286
#[test]
fn a_rebase_keeps_an_untracked_file() {
    for args in COMMANDS.iter().filter(|a| a[0] == "rebase") {
        keeps_the_file(args);
    }
}

#[test]
fn an_ignored_file_is_replaced() {
    for args in COMMANDS {
        let o = outcome(ARKS, args, true);
        assert_eq!(o.code, Some(0), "{args:?}");
        // A later commit of the rebase removes it.
        let notes = (args[0] != "rebase").then_some("theirs\n");
        assert_eq!(o.notes.as_deref(), notes, "{args:?}");
    }
}

/// The refused step is not lost: it runs once the file is out of the way.
#[test]
fn a_rebase_goes_on_without_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fixture(ARKS, dir, true, false);
    assert_eq!(run(ARKS, dir, &["rebase", "main"]).0, Some(1));
    fs::rename(dir.join("notes"), dir.join(".git/notes")).unwrap();
    let (code, said) = run(ARKS, dir, &["rebase", "--continue"]);
    assert_eq!(code, Some(0), "{said}");
    let log = run(ARKS, dir, &["log", "--format=%s", "-3"]).1;
    assert_eq!(log, "gone again\nnotes\none\n");
}

#[test]
fn a_refused_rebase_can_be_aborted() {
    for args in COMMANDS.iter().filter(|a| a[0] == "rebase") {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fixture(ARKS, dir, true, false);
        let before = run(ARKS, dir, &["rev-parse", "topic"]).1;
        assert_eq!(run(ARKS, dir, args).0, Some(1), "{args:?}");
        let (code, said) = run(ARKS, dir, &["rebase", "--abort"]);
        assert_eq!(code, Some(0), "{args:?}: {said}");
        assert_eq!(run(ARKS, dir, &["rev-parse", "HEAD"]).1, before);
        assert_eq!(fs::read_to_string(dir.join("notes")).unwrap(), "mine\n");
    }
}

/// `--skip` leaves the refused commit out where git does so (`am`), and runs
/// the step again where git does that.
#[test]
fn skip_after_a_refused_step() {
    for (apply, code, log) in [
        // The commit that removes the file has nothing left to do.
        (true, 0, "one\nmain\ngone\n"),
        (false, 1, "one\nmain\ngone\n"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fixture(ARKS, dir, true, false);
        let start: &[&str] = if apply {
            &["rebase", "--apply", "main"]
        } else {
            &["rebase", "main"]
        };
        assert_eq!(run(ARKS, dir, start).0, Some(1));
        let (got, said) = run(ARKS, dir, &["rebase", "--skip"]);
        assert_eq!(got, Some(code), "{start:?}: {said}");
        assert_eq!(run(ARKS, dir, &["log", "--format=%s", "-3"]).1, log);
        assert_eq!(fs::read_to_string(dir.join("notes")).unwrap(), "mine\n");
    }
}

/// A commit adds a link to a directory, the next one puts a directory in its
/// place: the files behind the link are not in the way.
#[cfg(unix)]
#[test]
fn a_link_that_becomes_a_directory() {
    for args in [
        &["rebase", "main"][..],
        &["rebase", "-i", "main"],
        &["rebase", "--apply", "main"],
        &["cherry-pick", "main..topic"],
        &["merge", "-m", "m", "topic"],
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let ok = |args: &[&str]| {
            let (code, out) = run(ARKS, dir, args);
            assert_eq!(code, Some(0), "{args:?}: {out}");
            out
        };
        ok(&["init", "-q", "-b", "main", "."]);
        fs::create_dir(dir.join("d")).unwrap();
        fs::write(dir.join("d/x"), "d\n").unwrap();
        ok(&["add", "d/x"]);
        ok(&["commit", "-q", "-m", "base"]);
        ok(&["checkout", "-q", "-b", "topic"]);
        std::os::unix::fs::symlink("d", dir.join("o")).unwrap();
        ok(&["add", "o"]);
        ok(&["commit", "-q", "-m", "link"]);
        ok(&["rm", "-q", "o"]);
        fs::create_dir(dir.join("o")).unwrap();
        fs::write(dir.join("o/x"), "o\n").unwrap();
        ok(&["add", "o/x"]);
        ok(&["commit", "-q", "-m", "directory"]);
        ok(&["checkout", "-q", "main"]);
        fs::write(dir.join("m"), "m\n").unwrap();
        ok(&["add", "m"]);
        ok(&["commit", "-q", "-m", "main"]);
        if args[0] == "rebase" {
            ok(&["checkout", "-q", "topic"]);
        }
        ok(args);
        assert!(
            dir.join("o").symlink_metadata().unwrap().is_dir(),
            "{args:?}"
        );
        assert_eq!(fs::read_to_string(dir.join("o/x")).unwrap(), "o\n");
        assert_eq!(fs::read_to_string(dir.join("d/x")).unwrap(), "d\n");
        assert_eq!(ok(&["status", "--porcelain"]), "", "{args:?}");
    }
}

/// An untracked file or link where a directory has to be is what git names.
#[cfg(unix)]
#[test]
fn a_link_or_file_in_the_place_of_a_directory() {
    for link in [false, true] {
        for (args, code) in [
            (&["merge", "-m", "m", "topic"][..], 2),
            (&["cherry-pick", "topic"], 128),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let ok = |args: &[&str]| {
                let (code, out) = run(ARKS, dir, args);
                assert_eq!(code, Some(0), "{args:?}: {out}");
            };
            let commit = |name: &str| {
                fs::write(dir.join(name), "text\n").unwrap();
                ok(&["add", name]);
                ok(&["commit", "-q", "-m", name]);
            };
            ok(&["init", "-q", "-b", "main", "."]);
            commit("base");
            ok(&["checkout", "-q", "-b", "topic"]);
            fs::create_dir(dir.join("p")).unwrap();
            commit("p/x");
            ok(&["checkout", "-q", "main"]);
            commit("main");
            if link {
                std::os::unix::fs::symlink("elsewhere", dir.join("p")).unwrap();
            } else {
                fs::write(dir.join("p"), "mine\n").unwrap();
            }
            let (got, said) = run(ARKS, dir, args);
            assert_eq!(got, Some(code), "{args:?}: {said}");
            assert!(said.contains("overwritten by merge:\n\tp\n"), "{said}");
            assert!(!dir.join("p").symlink_metadata().unwrap().is_dir());
            assert_eq!(run(ARKS, dir, &["status", "--porcelain"]).1, "?? p\n");
        }
    }
}

/// The other side brings the file by a rename, or both sides deleted it and
/// theirs added it again (#1213).
#[test]
fn a_renamed_and_a_restored_file() {
    for restored in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let ok = |args: &[&str]| {
            let (code, out) = run(ARKS, dir, args);
            assert_eq!(code, Some(0), "{args:?}: {out}");
        };
        let commit = |name: &str, text: &str| {
            fs::write(dir.join(name), text).unwrap();
            ok(&["add", name]);
            ok(&["commit", "-q", "-m", name]);
        };
        let delete = |name: &str| {
            ok(&["rm", "-q", name]);
            ok(&["commit", "-q", "-m", "delete"]);
        };
        let text = "1\n2\n3\n4\n5\n6\n7\n8\n";
        ok(&["init", "-q", "-b", "main", "."]);
        commit("base", "base\n");
        commit(if restored { "notes" } else { "old" }, text);
        ok(&["checkout", "-q", "-b", "topic"]);
        if restored {
            delete("notes");
            commit("notes", "again\n");
        } else {
            ok(&["mv", "old", "notes"]);
            ok(&["commit", "-q", "-m", "rename"]);
        }
        ok(&["checkout", "-q", "main"]);
        commit("main", "main\n");
        if restored {
            delete("notes");
        }
        fs::write(dir.join("notes"), "mine\n").unwrap();
        let (code, said) = run(ARKS, dir, &["merge", "-m", "m", "topic"]);
        assert_eq!(code, Some(2), "{said}");
        assert_eq!(fs::read_to_string(dir.join("notes")).unwrap(), "mine\n");
        let (_, status) = run(ARKS, dir, &["status", "--porcelain"]);
        assert_eq!(status, "?? notes\n", "restored {restored}");
    }
}

/// On Windows and macOS `D/x` is the tracked file `d/x`, not an untracked one.
#[test]
fn a_directory_renamed_in_case_only() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let ok = |args: &[&str]| {
        let (code, out) = run(ARKS, dir, args);
        assert_eq!(code, Some(0), "{args:?}: {out}");
        out.trim().to_string()
    };
    ok(&["init", "-q", "-b", "main", "."]);
    fs::create_dir(dir.join("d")).unwrap();
    fs::write(dir.join("d/x"), "x\n").unwrap();
    ok(&["add", "d/x"]);
    ok(&["commit", "-q", "-m", "base"]);
    ok(&["checkout", "-q", "-b", "topic"]);
    let blob = ok(&["rev-parse", "HEAD:d/x"]);
    ok(&["update-index", "--force-remove", "d/x"]);
    ok(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("100644,{blob},D/x"),
    ]);
    ok(&["commit", "-q", "-m", "case"]);
    ok(&["reset", "-q", "--hard"]);
    // Elsewhere `d/x` is a file of its own, which no entry has.
    let is_d = |e: &fs::DirEntry| e.file_name().eq_ignore_ascii_case("d");
    let found = fs::read_dir(dir).unwrap().map(Result::unwrap);
    if found.filter(is_d).count() == 2 {
        fs::remove_dir_all(dir.join("d")).unwrap();
    }
    ok(&["checkout", "-q", "main"]);
    fs::write(dir.join("main"), "main\n").unwrap();
    ok(&["add", "main"]);
    ok(&["commit", "-q", "-m", "main"]);
    ok(&["merge", "-q", "-m", "m", "topic"]);
    assert_eq!(ok(&["ls-files", "D", "d"]), "D/x");
    assert_eq!(fs::read_to_string(dir.join("D/x")).unwrap().trim(), "x");
}

#[test]
fn matches_stock_git() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = Vec::new();
    for args in COMMANDS {
        for ignored in [false, true] {
            let git = outcome("git", args, ignored);
            let arks = outcome(ARKS, args, ignored);
            if git != arks {
                wrong.push(format!(
                    "{args:?} ignored {ignored}\n git {git:?}\narks {arks:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
