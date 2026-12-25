//! `am -3` keeps what the user edited below a directory that the mail replaces by a file.
//! Compared with git: the exit code, the files, the index, the commits and the open `am`.
//! Cite: <https://git-scm.com/docs/git-am> (`--3way`, `--continue`, `--skip`, `--abort`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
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

/// What the middle one of three mails does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mail {
    /// `d/x` and `d/e/y` go, `d` is a file.
    DirectoryToFile,
    /// The same below `p`.
    TwoLevels,
    /// `d/x` is renamed to `d`.
    Rename,
    /// `d` goes, `d/x` is new.
    FileToDirectory,
}

impl Mail {
    /// The directory, or the file that becomes one.
    fn place(self) -> &'static str {
        match self {
            Mail::TwoLevels => "p/d",
            _ => "d",
        }
    }

    /// The tracked file that is edited.
    fn file(self) -> String {
        match self {
            Mail::FileToDirectory => "d".into(),
            _ => format!("{}/x", self.place()),
        }
    }
}

/// A repository on `main` and, beside it, the three mails.
fn repository(outer: &Path, mail: Mail) -> (PathBuf, Vec<String>) {
    let dir = outer.join("r");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "core.autocrlf", "false"]);
    for name in ["a", "k", "other"] {
        write(&dir, name, "1\n");
    }
    let place = mail.place();
    let text = "x\n1\n2\n3\n4\n5\n";
    if mail == Mail::FileToDirectory {
        write(&dir, place, text);
    } else {
        write(&dir, &format!("{place}/x"), text);
        write(&dir, &format!("{place}/e/y"), "y\n");
    }
    commit(&dir, "base");
    git(&dir, &["checkout", "-qb", "side"]);
    write(&dir, "a", "first\n");
    commit(&dir, "first");
    git(&dir, &["rm", "-rq", place]);
    match mail {
        Mail::FileToDirectory => write(&dir, "d/x", "new\n"),
        Mail::Rename => write(&dir, place, text),
        _ => write(&dir, place, "new\n"),
    }
    commit(&dir, "second");
    write(&dir, "k", "third\n");
    commit(&dir, "third");
    let mails = git(&dir, &["format-patch", "-o", "../mails", "main"]);
    git(&dir, &["checkout", "-q", "main"]);
    (dir, mails.lines().map(str::to_owned).collect())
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

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    None,
    Edited,
    Staged,
    Deleted,
    #[cfg(unix)]
    Mode,
}

fn prepare(dir: &Path, mail: Mail, change: Change) {
    let file = mail.file();
    match change {
        Change::None => {}
        Change::Edited => write(dir, &file, "mine\n"),
        Change::Staged => {
            write(dir, &file, "mine\n");
            git(dir, &["add", &file]);
        }
        Change::Deleted => fs::remove_file(dir.join(&file)).unwrap(),
        #[cfg(unix)]
        Change::Mode => {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join(&file), fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

/// Where git keeps the file, the refusal comes before anything of this mail is changed.
#[test]
fn what_the_user_changed_below_the_directory_stays() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for mail in [
        Mail::DirectoryToFile,
        Mail::TwoLevels,
        Mail::Rename,
        Mail::FileToDirectory,
    ] {
        let outer = TempDir::new().unwrap();
        let (dir, mails) = repository(outer.path(), mail);
        let mut args = vec!["am", "-q", "-3"];
        args.extend(mails.iter().map(String::as_str));
        for change in [
            Change::None,
            Change::Edited,
            Change::Staged,
            Change::Deleted,
            #[cfg(unix)]
            Change::Mode,
        ] {
            for then in ["--continue", "--skip", "--abort"] {
                let [expected, got] = ["git", ARKS].map(|program| {
                    let _ = fs::remove_dir_all(dir.join(".git/rebase-apply"));
                    git(&dir, &["checkout", "-qfB", "work", "main"]);
                    git(&dir, &["reset", "-q", "--hard"]);
                    git(&dir, &["clean", "-ffdqx"]);
                    prepare(&dir, mail, change);
                    let mut seen = vec![format!("{:?}", run(program, &dir, &args).0)];
                    seen.extend(state(&dir));
                    if dir.join(".git/rebase-apply").exists() {
                        seen.push(format!("{:?}", run(program, &dir, &["am", then]).0));
                        seen.extend(state(&dir));
                    }
                    seen
                });
                assert_eq!(expected, got, "{mail:?}, {change:?}, then {then}");
                if change == Change::Edited {
                    assert_eq!(got[0], "Some(128)", "{mail:?}");
                    assert!(got[1].contains("mine"), "{mail:?}: {}", got[1]);
                }
            }
        }
    }
}

/// The refusal does not depend on the directory that `am` is started in.
#[test]
fn started_in_the_directory_the_edit_stays() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let (dir, mails) = repository(outer.path(), Mail::DirectoryToFile);
    let mut args = vec!["am", "-q", "-3"];
    args.extend(mails.iter().map(String::as_str));
    let absolute: Vec<String> = args[3..]
        .iter()
        .map(|mail| dir.join(mail).display().to_string())
        .collect();
    args.truncate(3);
    args.extend(absolute.iter().map(String::as_str));
    let [expected, got] = ["git", ARKS].map(|program| {
        let _ = fs::remove_dir_all(dir.join(".git/rebase-apply"));
        git(&dir, &["checkout", "-qfB", "work", "main"]);
        prepare(&dir, Mail::DirectoryToFile, Change::Edited);
        let mut seen = vec![format!("{:?}", run(program, &dir.join("d"), &args).0)];
        seen.extend(state(&dir));
        seen
    });
    assert_eq!(expected, got);
    assert!(got[1].contains("mine"), "{}", got[1]);
}

/// git stops with the tracked files deleted here; arks before it deletes anything.
#[test]
fn an_untracked_file_below_the_directory_stays() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for mail in [Mail::DirectoryToFile, Mail::TwoLevels, Mail::Rename] {
        let outer = TempDir::new().unwrap();
        let (dir, mails) = repository(outer.path(), mail);
        write(&dir, &format!("{}/e/u", mail.place()), "mine\n");
        let before = state(&dir);
        let args = ["am", "-q", "-3", mails[1].as_str()];
        assert_eq!(run(ARKS, &dir, &args).0, Some(128), "{mail:?}");
        assert_eq!(state(&dir)[..5], before[..5], "{mail:?}");
        assert_eq!(run(ARKS, &dir, &["am", "--abort"]).0, Some(0), "{mail:?}");
        assert_eq!(state(&dir), before, "{mail:?}");
    }
}
