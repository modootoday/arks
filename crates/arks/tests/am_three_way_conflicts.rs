//! `am -3` of a mail that conflicts with what our side has committed: nothing is written over an
//! edit, and a file against a directory stops `am` before anything is changed.
//! Cite: <https://git-scm.com/docs/git-am> (`--3way`, `--continue`, `--skip`, `--abort`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The exit code and what `program` writes.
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
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", message]);
}

const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n";

/// `main` has `from`, and `ours` with a change of its own; the mail changes `a` and has `to` in
/// the place of `from`.
fn repository(dir: &Path, from: &str, to: &str, ours: &str) -> String {
    fs::create_dir(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    write(dir, "a", "a\n");
    write(dir, from, &format!("base\n{LINES}"));
    commit(dir, "base");
    git(dir, &["checkout", "-qb", "side"]);
    write(dir, "a", "theirs\n");
    if from == to {
        write(dir, to, &format!("theirs\n{LINES}"));
    } else {
        git(dir, &["rm", "-q", from]);
        write(dir, to, "theirs\n");
    }
    commit(dir, "side");
    let mail = git(dir, &["format-patch", "-1", "-o", "../mails"]);
    git(dir, &["checkout", "-q", "main"]);
    write(dir, ours, &format!("ours\n{LINES}"));
    commit(dir, "ours");
    mail.trim().to_owned()
}

fn files(dir: &Path, below: &Path, found: &mut BTreeMap<String, String>) {
    for entry in fs::read_dir(below).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(dir).unwrap().display().to_string();
        if name == ".git" {
        } else if path.is_dir() {
            files(dir, &path, found);
            found.insert(name, "directory".into());
        } else {
            found.insert(name, fs::read_to_string(&path).unwrap());
        }
    }
}

fn state(dir: &Path) -> Vec<String> {
    let mut found = BTreeMap::new();
    files(dir, dir, &mut found);
    let next = fs::read_to_string(dir.join(".git/rebase-apply/next"));
    vec![
        format!("{found:?}"),
        git(dir, &["ls-files", "-s"]),
        git(dir, &["status", "--porcelain"]),
        git(dir, &["log", "--format=%s %T"]),
        git(dir, &["symbolic-ref", "HEAD"]),
        format!("{:?}", next.ok().map(|n| n.trim().to_owned())),
    ]
}

/// Our side has changed the file that the mail replaces, or has one of its own there. git stops
/// with a conflict and gives one of the two another name; the exit codes are the same. Where the
/// mail applies and only `f/new` is in the way, git has changed the files before `f` by then.
#[test]
fn a_file_against_a_directory_changes_nothing() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for (from, to, ours) in [
        ("f/t", "f", "f/t"),
        ("f/t", "f", "f/new"),
        ("f", "f/t", "f"),
    ] {
        for edit in [false, true] {
            for (then, ends) in [("--continue", 128), ("--skip", 0), ("--abort", 0)] {
                let mut half_way = Vec::new();
                for program in ["git", ARKS] {
                    let outer = TempDir::new().unwrap();
                    let dir = outer.path().join("r");
                    let mail = repository(&dir, from, to, ours);
                    if edit {
                        write(&dir, ours, "an edit\n");
                    }
                    let before = state(&dir);
                    let name = format!("{program}: {ours}, {to}, {edit}, {then}");
                    let code = run(program, &dir, &["am", "-q", "-3", &mail]).0;
                    assert_eq!(code, Some(128), "{name}");
                    let stopped = state(&dir);
                    let code = run(program, &dir, &["am", then]).0;
                    assert_eq!(code, Some(ends), "{name}");
                    let after = state(&dir);
                    if program == "git" && ours == "f/new" {
                        half_way = vec![stopped, after];
                    } else if program == ARKS {
                        let [first, second] = match &half_way[..] {
                            [first, second] => [first, second],
                            _ => [&before, &before],
                        };
                        assert_eq!(stopped[..5], first[..5], "{name}");
                        assert_eq!(after[..5], second[..5], "{name}");
                        let open = dir.join(".git/rebase-apply").exists();
                        assert_eq!(open, ends != 0, "{name}");
                    }
                }
            }
        }
    }
}

/// Both sides change the same line of `f`, and `f` has an edit.
#[test]
fn an_edit_in_a_file_with_a_conflict_stays() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for staged in [false, true] {
        for then in ["--continue", "--abort"] {
            let [expected, got] = ["git", ARKS].map(|program| {
                let outer = TempDir::new().unwrap();
                let dir = outer.path().join("r");
                let mail = repository(&dir, "f", "f", "f");
                write(&dir, "f", "an edit\n");
                if staged {
                    git(&dir, &["add", "f"]);
                }
                let mut seen = vec![format!(
                    "{:?}",
                    run(program, &dir, &["am", "-q", "-3", &mail]).0
                )];
                seen.extend(state(&dir));
                seen.push(format!("{:?}", run(program, &dir, &["am", then]).0));
                seen.extend(state(&dir));
                let text = fs::read_to_string(dir.join("f")).unwrap();
                assert_eq!(text, "an edit\n", "{program}: {staged}, {then}");
                seen
            });
            assert_eq!(got, expected, "{staged}, {then}");
            assert_eq!(got[0], "Some(128)", "{staged}, {then}");
        }
    }
}

/// The mail has the file `f` in the place of `f/t`. With `rename` it is the same file and we have
/// changed a line, with `mode` we have changed the mode only, else nothing.
fn mail_that_empties(dir: &Path, kind: &str) -> String {
    fs::create_dir(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    write(dir, "a", "a\n");
    write(dir, "f/t", LINES);
    commit(dir, "base");
    git(dir, &["checkout", "-qb", "side"]);
    git(dir, &["rm", "-q", "f/t"]);
    let text = if kind == "rename" { LINES } else { "theirs\n" };
    write(dir, "f", text);
    write(dir, "a", "theirs\n");
    commit(dir, "side");
    let mail = git(dir, &["format-patch", "-1", "-o", "../mails"]);
    git(dir, &["checkout", "-q", "main"]);
    if kind == "rename" {
        write(dir, "f/t", &format!("{LINES}ours\n"));
        git(dir, &["commit", "-qam", "ours"]);
    } else if kind == "mode" {
        git(dir, &["update-index", "--chmod=+x", "f/t"]);
        git(dir, &["checkout-index", "-f", "f/t"]);
        git(dir, &["commit", "-qam", "ours"]);
    }
    mail.trim().to_owned()
}

/// What git brings in without a conflict: a rename of a file that we have changed, and a file in
/// the place of one of which we have changed the mode only.
#[test]
fn a_directory_that_the_mail_empties() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let kinds: &[&str] = if cfg!(unix) {
        &["rename", "mode", "nothing"]
    } else {
        &["rename", "nothing"]
    };
    for kind in kinds {
        for options in [&["am", "-q"][..], &["am", "-q", "-3"]] {
            let [expected, got] = ["git", ARKS].map(|program| {
                let outer = TempDir::new().unwrap();
                let dir = outer.path().join("r");
                let mail = mail_that_empties(&dir, kind);
                let mut args = options.to_vec();
                args.push(&mail);
                (run(program, &dir, &args).0, state(&dir))
            });
            assert_eq!(expected.0, Some(0), "{kind}, {options:?}");
            assert_eq!(got, expected, "{kind}, {options:?}");
        }
    }
}

/// The same with an edit in `f/t`: not staged, staged, and of the same size with the old time.
#[cfg(unix)]
#[test]
fn an_edit_in_a_directory_that_the_mail_empties() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let same_size = LINES.replace('8', "9");
    for kind in ["mode", "nothing"] {
        for edit in ["not staged", "staged", "old time"] {
            for options in [&["am", "-q"][..], &["am", "-q", "-3"]] {
                for program in ["git", ARKS] {
                    let outer = TempDir::new().unwrap();
                    let dir = outer.path().join("r");
                    let mail = mail_that_empties(&dir, kind);
                    let file = dir.join("f/t");
                    let time = fs::metadata(&file).unwrap().modified().unwrap();
                    let mine = if edit == "old time" {
                        same_size.as_str()
                    } else {
                        "an edit\n"
                    };
                    write(&dir, "f/t", mine);
                    if edit == "old time" {
                        let open = fs::File::options().write(true).open(&file).unwrap();
                        open.set_modified(time).unwrap();
                    } else if edit == "staged" {
                        git(&dir, &["add", "f/t"]);
                    }
                    let mut args = options.to_vec();
                    args.push(&mail);
                    let name = format!("{program}: {kind}, {edit}, {options:?}");
                    assert_eq!(run(program, &dir, &args).0, Some(128), "{name}");
                    assert_eq!(fs::read_to_string(&file).unwrap(), mine, "{name}");
                    if program == ARKS {
                        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "a\n", "{name}");
                        assert_eq!(run(program, &dir, &["am", "--abort"]).0, Some(0), "{name}");
                        assert_eq!(fs::read_to_string(&file).unwrap(), mine, "{name}");
                    }
                }
            }
        }
    }
}

/// The second of two mails conflicts: the first commit stays until `--abort`.
#[test]
fn the_second_mail_is_refused() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for program in ["git", ARKS] {
        let outer = TempDir::new().unwrap();
        let dir = outer.path().join("r");
        let second = repository(&dir, "f/t", "f", "f/t");
        let start = state(&dir);
        git(&dir, &["checkout", "-qb", "other", "main~1"]);
        write(&dir, "new", "new\n");
        commit(&dir, "first");
        let first = git(&dir, &["format-patch", "-1", "-o", "../first"]);
        git(&dir, &["checkout", "-q", "main"]);
        let args = ["am", "-q", "-3", first.trim(), &second];
        assert_eq!(run(program, &dir, &args).0, Some(128), "{program}");
        let subjects = git(&dir, &["log", "--format=%s"]);
        assert_eq!(subjects, "first\nours\nbase\n", "{program}");
        assert_eq!(state(&dir)[5], "Some(\"2\")", "{program}");
        if program == ARKS {
            assert_eq!(git(&dir, &["status", "--porcelain"]), "");
        }
        assert_eq!(run(program, &dir, &["am", "--abort"]).0, Some(0));
        // git 2.43.0 leaves the file that it moved aside.
        let end = state(&dir);
        let compared = if program == ARKS { 0..6 } else { 3..6 };
        assert_eq!(end[compared.clone()], start[compared], "{program}");
        assert_eq!(end[1], start[1], "{program}");
    }
}

/// We have renamed the file `c`, and `c` is a directory now with something that is not tracked.
/// The mail changes `c`: the change comes to our new name, and the directory stays.
#[test]
fn a_directory_at_the_old_name_stays() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for inside in ["u.o", "two", "sub/u.o", "u", "repository", "nothing"] {
        for (new, changed) in [("g", false), ("g", true), ("q/g", false)] {
            let [expected, got] = ["git", ARKS].map(|program| {
                let outer = TempDir::new().unwrap();
                let dir = outer.path().join("r");
                fs::create_dir(&dir).unwrap();
                git(&dir, &["init", "-q", "-b", "main"]);
                git(&dir, &["config", "core.autocrlf", "false"]);
                write(&dir, ".gitignore", "*.o\n");
                write(&dir, "c", LINES);
                commit(&dir, "base");
                git(&dir, &["checkout", "-qb", "side"]);
                write(&dir, "c", &format!("theirs\n{LINES}"));
                commit(&dir, "side");
                let mail = git(&dir, &["format-patch", "-1", "-o", "../mails"]);
                git(&dir, &["checkout", "-q", "main"]);
                fs::create_dir_all(dir.join("q")).unwrap();
                git(&dir, &["mv", "c", new]);
                let _ = fs::remove_dir(dir.join("q"));
                if changed {
                    write(&dir, new, &format!("{LINES}ours\n"));
                }
                commit(&dir, "ours");
                match inside {
                    "nothing" => fs::create_dir(dir.join("c")).unwrap(),
                    "repository" => {
                        git(&dir, &["init", "-q", "c"]);
                    }
                    "two" => {
                        write(&dir, "c/u.o", "mine\n");
                        write(&dir, "c/v.o", "mine\n");
                    }
                    name => write(&dir, &format!("c/{name}"), "mine\n"),
                }
                let code = run(program, &dir, &["am", "-q", "-3", mail.trim()]).0;
                (code, state(&dir))
            });
            assert_eq!(expected.0, Some(0), "{inside}, {new}, {changed}");
            assert!(expected.1[0].contains("\"c\": \"directory\""), "{inside}");
            assert_eq!(got, expected, "{inside}, {new}, {changed}");
        }
    }
}

/// The merge writes the new file `c`, with a rename of ours in the other file of the mail and
/// without one: an ignored file gives way, any other stops `am` before the first change.
#[test]
fn a_directory_where_the_merge_writes_a_file() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for (inside, code) in [("u.o", 0), ("u", 128)] {
        for renamed in [false, true] {
            let [expected, got] = ["git", ARKS].map(|program| {
                let outer = TempDir::new().unwrap();
                let dir = outer.path().join("r");
                fs::create_dir(&dir).unwrap();
                git(&dir, &["init", "-q", "-b", "main"]);
                git(&dir, &["config", "core.autocrlf", "false"]);
                write(&dir, ".gitignore", "*.o\n");
                write(&dir, "k", LINES);
                commit(&dir, "base");
                git(&dir, &["checkout", "-qb", "side"]);
                write(&dir, "k", &format!("theirs\n{LINES}"));
                write(&dir, "c", "new\n");
                commit(&dir, "side");
                let mail = git(&dir, &["format-patch", "-1", "-o", "../mails"]);
                git(&dir, &["checkout", "-q", "main"]);
                if renamed {
                    git(&dir, &["mv", "k", "g"]);
                } else {
                    write(&dir, "k", &LINES.replace("3\n", "3 ours\n"));
                }
                commit(&dir, "ours");
                write(&dir, &format!("c/{inside}"), "mine\n");
                let code = run(program, &dir, &["am", "-q", "-3", mail.trim()]).0;
                (code, state(&dir))
            });
            assert_eq!(expected.0, Some(code), "{inside}, {renamed}");
            assert_eq!(got, expected, "{inside}, {renamed}");
        }
    }
}
