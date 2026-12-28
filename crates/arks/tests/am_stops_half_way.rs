//! `am` has no room for one of the files of a mail: what is changed by then, and what the next
//! command makes of it. Compared with git: exit codes, files, index, commits and the open `am`.
//! Cite: <https://git-scm.com/docs/git-am>.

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

const LINES: &str = "1\n2\n3\n4\n5\n";

/// Before `f` in the mail: `a` is changed, `b` is deleted, `c` becomes `cc`, `r` becomes `e`, `d`
/// is new. After it: `s/s` is deleted, `t` becomes `u`, `w` is new, `x/m` and `z` are changed.
fn repository(dir: &Path, f_first: bool) -> Vec<String> {
    fs::create_dir(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    for name in ["a", "b", "c", "r", "s/s", "t", "x/m", "y", "z"] {
        write(dir, name, &format!("{name}\n{LINES}"));
    }
    commit(dir, "base");
    git(dir, &["checkout", "-qb", "side"]);
    let changed: &[&str] = if f_first {
        &["x/m", "z"]
    } else {
        &["a", "x/m", "z"]
    };
    for name in changed {
        write(dir, name, &format!("{name} changed\n{LINES}"));
    }
    git(dir, &["rm", "-q", "b", "s/s"]);
    git(dir, &["mv", "t", "u"]);
    if !f_first {
        git(dir, &["mv", "c", "cc"]);
        git(dir, &["mv", "r", "e"]);
        write(dir, "d", "new\n");
    }
    write(dir, "f", "new\n");
    write(dir, "w", "new\n");
    commit(dir, "first");
    write(dir, "y", &format!("second\n{LINES}"));
    commit(dir, "second");
    let mails = git(dir, &["format-patch", "-2", "-o", "../mails"]);
    git(dir, &["checkout", "-q", "main"]);
    mails.lines().map(str::to_owned).collect()
}

#[test]
fn what_is_written_and_what_follows() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let checkout: &[&str] = &["checkout", "-q", "."];
    let after: [&[&[&str]]; 7] = [
        &[checkout],
        &[&["am", "--abort"], checkout],
        &[&["am", "--skip"]],
        &[&["am", "--continue"]],
        &[checkout, &["am", "--continue"]],
        &[&["add", "-u"], &["am", "--continue"]],
        &[&["am", "--quit"], checkout],
    ];
    for (f_first, exclude, options) in [
        (false, "", &["am", "-q"][..]),
        (false, "f\n", &["am", "-q"]),
        (false, "", &["am", "-q", "-3"]),
        (false, "f\n", &["am", "-q", "-3"]),
        (true, "", &["am", "-q"]),
        (true, "f\n", &["am", "-q"]),
        (true, "", &["am", "-q", "-3"]),
    ] {
        for steps in after {
            let [expected, got] = ["git", ARKS].map(|program| {
                let outer = TempDir::new().unwrap();
                let dir = outer.path().join("r");
                let mails = repository(&dir, f_first);
                write(&dir, ".git/info/exclude", exclude);
                write(&dir, "f/in", "mine\n");
                let mut args = options.to_vec();
                args.extend(mails.iter().map(String::as_str));
                let mut seen = vec![format!("{:?}", run(program, &dir, &args).0)];
                seen.extend(state(&dir));
                for step in steps {
                    seen.push(format!("{step:?}: {:?}", run(program, &dir, step).0));
                    seen.extend(state(&dir));
                }
                assert_eq!(fs::read_to_string(dir.join("f/in")).unwrap(), "mine\n");
                seen
            });
            assert_eq!(expected[0], "Some(128)");
            assert_eq!(
                got, expected,
                "{options:?}, {f_first}, {exclude:?}, {steps:?}"
            );
        }
    }
}

/// A mail that does not apply changes nothing.
#[test]
fn a_mail_that_does_not_apply() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let [expected, got] = ["git", ARKS].map(|program| {
        let outer = TempDir::new().unwrap();
        let dir = outer.path().join("r");
        let mails = repository(&dir, false);
        write(&dir, "z", "other\n");
        commit(&dir, "other");
        write(&dir, "f/in", "mine\n");
        let before = state(&dir);
        let (code, _) = run(program, &dir, &["am", "-q", &mails[0]]);
        assert_eq!(state(&dir)[..5], before[..5], "{program}");
        code
    });
    assert_eq!(got, expected);
}

/// What stays in the way of `f` or `f/t` when the files of the mail are gone. The other file that
/// the mail changes comes before it as `a` or after it as `z`.
fn what_stays(dir: &Path, kind: &str, other: &str) -> String {
    let (old, new) = match kind {
        "our file above" => ("gone", "f/t"),
        "only our file below" => ("gone", "f"),
        _ => ("f/t", "f"),
    };
    fs::create_dir(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    for name in [other, "b", "y", old] {
        write(dir, name, &format!("{name}\n{LINES}"));
    }
    commit(dir, "base");
    git(dir, &["checkout", "-qb", "side"]);
    git(dir, &["rm", "-q", "b", old]);
    write(dir, new, "new\n");
    write(dir, other, &format!("changed\n{LINES}"));
    commit(dir, "side");
    let mail = git(dir, &["format-patch", "-1", "-o", "../mails"]);
    git(dir, &["checkout", "-q", "main"]);
    match kind {
        "our file above" => write(dir, "f", "ours\n"),
        "an empty directory" => fs::create_dir_all(dir.join("f/sub/empty")).unwrap(),
        _ => write(dir, "f/new", "ours\n"),
    }
    if kind != "an empty directory" {
        commit(dir, "ours");
    }
    mail.trim().to_owned()
}

#[test]
fn what_is_ours_stays_in_the_way() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let kinds = [
        "our file above",
        "our file below",
        "only our file below",
        "an empty directory",
    ];
    for kind in kinds {
        for (other, options) in [
            ("a", &["am", "-q"][..]),
            ("a", &["am", "-q", "-3"]),
            ("z", &["am", "-q"]),
        ] {
            for (edit, next) in [
                ("", "--abort"),
                ("", "--skip"),
                ("", "--continue"),
                ("not staged", "--abort"),
                ("not staged", "--skip"),
                ("staged", "--abort"),
                ("staged", "--skip"),
            ] {
                let ours = match kind {
                    "our file above" => "f",
                    "an empty directory" => "y",
                    _ => "f/new",
                };
                let [expected, got] = ["git", ARKS].map(|program| {
                    let outer = TempDir::new().unwrap();
                    let dir = outer.path().join("r");
                    let mail = what_stays(&dir, kind, other);
                    if !edit.is_empty() {
                        write(&dir, ours, "an edit\n");
                    }
                    if edit == "staged" {
                        git(&dir, &["add", ours]);
                    }
                    let mut args = options.to_vec();
                    args.push(&mail);
                    let first = (run(program, &dir, &args).0, state(&dir));
                    let code = run(program, &dir, &["am", next]).0;
                    (first, code, state(&dir))
                });
                assert_eq!(
                    expected.0.0,
                    Some(128),
                    "{kind}, {other}, {options:?}, {edit}"
                );
                assert_eq!(
                    got, expected,
                    "{kind}, {other}, {options:?}, {edit}, {next}"
                );
                if edit == "not staged" {
                    let files = &got.2[0];
                    assert!(
                        files.contains("an edit"),
                        "{kind}, {other}, {options:?}, {next}"
                    );
                }
            }
        }
    }
}

/// A mail that adds a submodule, where a directory of ours holds files that are not tracked. git
/// records the submodule and keeps the files. arks changes nothing, so the files stay too. An
/// ignored file with the name of the submodule is refused by both; only with `-3` git replaces it.
#[test]
fn a_submodule_does_not_replace_files() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let link = format!("160000,{},c", "1".repeat(40));
    for other in [false, true] {
        for (name, rule) in [
            ("c/u.o", "*.o\n"),
            ("c/u", "*.o\n"),
            ("c/d/u", "c/\n"),
            ("c", "c\n"),
        ] {
            for options in [&["am"][..], &["am", "--reject"], &["am", "-3"]] {
                let outer = TempDir::new().unwrap();
                let dir = outer.path().join("w");
                fs::create_dir(&dir).unwrap();
                git(&dir, &["init", "-qb", "main"]);
                write(&dir, "k", "k\n");
                write(&dir, ".gitignore", rule);
                commit(&dir, "one");
                git(&dir, &["checkout", "-qb", "side"]);
                git(&dir, &["update-index", "--add", "--cacheinfo", &link]);
                if other {
                    write(&dir, "a", "a\n");
                    write(&dir, "k", "theirs\n");
                    git(&dir, &["add", "a", "k"]);
                }
                git(&dir, &["commit", "-qm", "side"]);
                let mail = git(&dir, &["format-patch", "-1", "-o", "../m"]);
                git(&dir, &["checkout", "-qf", "main"]);
                write(&dir, name, "mine\n");
                let before = state(&dir);
                let mut args = options.to_vec();
                args.push(mail.trim());
                let row = format!("{name}, {options:?}, other files: {other}");
                let (code, _) = run(ARKS, &dir, &args);
                let three_way = options.contains(&"-3");
                let expected = if three_way || name == "c" { 128 } else { 1 };
                assert_eq!(code, Some(expected), "{row}");
                assert_eq!(state(&dir)[..4], before[..4], "{row}");
                run(ARKS, &dir, &["am", "--abort"]);
                assert_eq!(state(&dir), before, "{row}");
                let (code, _) = run("git", &dir, &args);
                let refused = name == "c" && !three_way;
                assert_eq!(code, Some(if refused { 128 } else { 0 }), "git, {row}");
                let kept = state(&dir)[0].contains("mine");
                assert_eq!(kept, name != "c" || refused, "git, {row}");
            }
        }
    }
}
