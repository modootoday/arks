//! What the index knows after a merge of the files that the merge does not write: an unedited one
//! stays unedited, an edit still shows. Compared with git.
//! Cite: <https://git-scm.com/docs/racy-git>, <https://git-scm.com/docs/gitattributes> (`eol`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const COMMANDS: [&[&str]; 6] = [
    &["merge", "-q", "--no-edit", "side"],
    &["cherry-pick", "side"],
    &["revert", "--no-edit", "main~2"],
    &["rebase", "-q", "side"],
    &["stash", "pop", "-q"],
    &["am", "-q", "-3", "../side.patch"],
];

fn output(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = output("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn set_time(path: &Path) {
    let file = fs::File::options().append(true).open(path).unwrap();
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    file.set_modified(time).unwrap();
}

/// Another time than that of the entry: only the content tells that nothing was edited.
fn touch(path: &Path) {
    let file = fs::File::options().append(true).open(path).unwrap();
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    file.set_modified(time).unwrap();
}

/// Lines 1 to 12 with other words for the lines 8 and 10.
fn text(eight: &str, ten: &str) -> String {
    let line = |i: i32| match i {
        8 => format!("{eight}\n"),
        10 => format!("{ten}\n"),
        _ => format!("{i}\n"),
    };
    (1..=12).map(line).collect()
}

struct Repo {
    outer: TempDir,
    dir: PathBuf,
}

impl Repo {
    /// `side` changes `m` and takes away the attributes, `next` changes `u`. `main` has another
    /// change of `m`, and before it one that a revert takes back. `None` without git.
    fn new() -> Option<Self> {
        Command::new("git").arg("--version").output().ok()?;
        let outer = TempDir::new().unwrap();
        let dir = outer.path().join("r");
        fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        // git 2.56.1 goes on with it after `commit` has ended, and its lock file comes and goes
        // while the repository is copied.
        git(&dir, &["config", "maintenance.auto", "false"]);
        git(&dir, &["config", "core.autocrlf", "false"]);
        git(&dir, &["config", "core.safecrlf", "false"]);
        git(&dir, &["config", "core.trustctime", "false"]);
        let put = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
        let commit = || {
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", "c"]);
        };
        put("m", &text("8", "ten"));
        put("u", "a\nb\nc\n");
        put("other", "1\n");
        commit();
        put("m", &text("8", "10"));
        put(".gitattributes", "* text=auto eol=crlf\n");
        commit();
        git(&dir, &["checkout", "-q", "-b", "next"]);
        put("u", "a\nb\nC\n");
        commit();
        let patch = git(&dir, &["format-patch", "--stdout", "-1"]);
        fs::write(outer.path().join("next.patch"), patch).unwrap();
        git(&dir, &["checkout", "-q", "-b", "side", "main"]);
        put("m", &text("8", "TEN"));
        fs::remove_file(dir.join(".gitattributes")).unwrap();
        commit();
        let patch = git(&dir, &["format-patch", "--stdout", "-1"]);
        fs::write(outer.path().join("side.patch"), patch).unwrap();
        git(&dir, &["checkout", "-q", "main"]);
        put("m", &text("8", "TEN"));
        fs::remove_file(dir.join(".gitattributes")).unwrap();
        git(&dir, &["stash", "-q"]);
        put("other", "2\n");
        commit();
        put("m", &text("EIGHT", "10"));
        commit();
        Some(Self { outer, dir })
    }

    /// A copy with files that are older than the index.
    fn copy(&self, name: &str) -> PathBuf {
        let dir = self.outer.path().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        copy_all(&self.dir, &dir);
        for name in git(&dir, &["ls-files"]).lines() {
            fs::remove_file(dir.join(name)).unwrap();
        }
        git(&dir, &["checkout", "-q", "--", ".gitattributes"]);
        git(&dir, &["checkout", "-q", "--", "."]);
        for name in git(&dir, &["ls-files"]).lines() {
            set_time(&dir.join(name));
        }
        git(&dir, &["update-index", "-q", "--refresh"]);
        dir
    }
}

fn copy_all(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => {
                fs::create_dir(&to).unwrap();
                copy_all(&entry.path(), &to);
            }
            false => {
                let from = entry.path();
                fs::copy(&from, &to).unwrap_or_else(|error| panic!("{}: {error}", from.display()));
            }
        }
    }
}

/// The exit codes of `args` and of the merge of `next` after it, with the status after each, and
/// the lines of `u` at the end. Which line ends a merge writes is not looked at here.
fn after(program: &str, dir: &Path, args: &[&str]) -> Vec<String> {
    let mut seen = Vec::new();
    for args in [args, &["merge", "-q", "--no-edit", "next"]] {
        let out = output(program, dir, args);
        seen.push(format!("{:?}", out.status.code()));
        for reader in ["git", program] {
            let status = output(reader, dir, &["status", "--porcelain", "--", "u", "other"]);
            seen.push(String::from_utf8(status.stdout).unwrap());
        }
    }
    let u = fs::read_to_string(dir.join("u")).unwrap();
    seen.push(u.replace('\r', ""));
    seen
}

/// Without the attributes the CRLF of an old file would count as an edit, if its content were
/// compared. The index still knows it as unchanged, and the next merge writes it. That goes for
/// a file that was only touched, too.
#[test]
fn an_unedited_file_stays_unedited() {
    let Some(repo) = Repo::new() else { return };
    for (args, is_touched) in COMMANDS
        .iter()
        .flat_map(|args| [(*args, false), (*args, true)])
    {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let dir = repo.copy(name);
            if is_touched {
                touch(&dir.join("u"));
            }
            after(program, &dir, args)
        });
        assert_eq!(got, expected, "{args:?} {is_touched}");
        assert_eq!(got[0], "Some(0)", "{args:?} {is_touched}");
        assert_eq!(got[2], "", "{args:?} {is_touched}");
    }
}

/// An edit of the same size with the time of the entry shows by its content when the entry is as
/// young as the index. That has to stay so when the merge writes a new index.
#[test]
fn an_edit_in_the_second_of_the_index_still_shows() {
    let Some(repo) = Repo::new() else { return };
    // A rebase does not begin with an edited file.
    for args in COMMANDS.into_iter().filter(|args| args[0] != "rebase") {
        let dir = repo.copy("a");
        let u = dir.join("u");
        let edited = fs::read_to_string(&u).unwrap().replace('a', "E");
        fs::write(&u, &edited).unwrap();
        set_time(&u);
        set_time(&dir.join(".git/index"));
        let seen = after(ARKS, &dir, args);
        for status in [&seen[1], &seen[2], &seen[4], &seen[5]] {
            assert!(status.contains(" M u"), "{args:?}: {seen:?}");
        }
        assert_eq!(fs::read_to_string(&u).unwrap(), edited);
    }
}

/// Without an edit the same entry is still known as unchanged: `diff-files`, which reads no
/// content, names what it names after git's command. Here no merge changes the attributes.
#[test]
fn an_unedited_file_from_the_second_of_the_index_is_known() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    // `side` changes one end of `m`, `main` the other one.
    let outer = TempDir::new().unwrap();
    let young = |name: &str| {
        let dir = outer.path().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "maintenance.auto", "false"]);
        git(&dir, &["config", "core.autocrlf", "false"]);
        git(&dir, &["config", "core.trustctime", "false"]);
        for file in ["m", "other", "u"] {
            fs::write(dir.join(file), text("8", "10")).unwrap();
        }
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "base"]);
        git(&dir, &["checkout", "-q", "-b", "side"]);
        fs::write(dir.join("m"), text("8", "TEN")).unwrap();
        git(&dir, &["commit", "-q", "-a", "-m", "side"]);
        let patch = git(&dir, &["format-patch", "--stdout", "-1"]);
        fs::write(outer.path().join("side.patch"), patch).unwrap();
        git(&dir, &["checkout", "-q", "main"]);
        fs::write(dir.join("m"), format!("0\n{}", text("8", "10"))).unwrap();
        git(&dir, &["commit", "-q", "-a", "-m", "main"]);
        for file in ["m", "other", "u"] {
            set_time(&dir.join(file));
        }
        git(&dir, &["update-index", "-q", "--refresh"]);
        set_time(&dir.join(".git/index"));
        dir
    };
    let others = ["revert", "stash"];
    for args in COMMANDS
        .into_iter()
        .filter(|args| !others.contains(&args[0]))
    {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let dir = young(name);
            let code = output(program, &dir, args).status.code();
            (code, git(&dir, &["diff-files", "--name-only"]))
        });
        assert_eq!(got, expected, "{args:?}");
        assert_eq!(got, (Some(0), String::new()), "{args:?}");
    }
}

/// Another file in its place, with the same size and time, is an edit by its number.
#[cfg(unix)]
#[test]
fn another_file_with_the_same_size_and_time_shows() {
    let Some(repo) = Repo::new() else { return };
    for args in COMMANDS.into_iter().filter(|args| args[0] != "rebase") {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let dir = repo.copy(name);
            let edited = fs::read_to_string(dir.join("u")).unwrap().replace('a', "E");
            fs::write(dir.join("new"), edited).unwrap();
            set_time(&dir.join("new"));
            fs::rename(dir.join("new"), dir.join("u")).unwrap();
            let seen = after(program, &dir, args);
            // By the index, as git reads it.
            [0, 1, 3, 4, 6].map(|i| seen[i].clone())
        });
        assert_eq!(got, expected, "{args:?}");
        assert!(got[1].contains(" M u"), "{args:?}: {got:?}");
    }
}

/// An edit of the same size with its old time put back shows by the change time, and `am` stops.
/// Without `core.trustCtime` nothing tells it, and `am` writes over it as git does.
#[cfg(unix)]
#[test]
fn am_sees_an_edit_with_the_old_time() {
    use std::os::unix::fs::MetadataExt;
    let Some(repo) = Repo::new() else { return };
    for trust in ["true", "false"] {
        for args in [
            &["am", "-q", "../next.patch"][..],
            &["am", "-q", "-3", "../next.patch"],
        ] {
            let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
                let dir = repo.copy(name);
                git(&dir, &["config", "core.trustctime", trust]);
                git(&dir, &["update-index", "-q", "--refresh"]);
                let u = dir.join("u");
                let edited = fs::read_to_string(&u).unwrap().replace('a', "E");
                let changed = || fs::metadata(&u).unwrap().ctime();
                // Only whole seconds count, and a clock can be set back.
                let recorded = changed();
                while changed() == recorded {
                    std::thread::sleep(Duration::from_millis(100));
                    fs::write(&u, &edited).unwrap();
                    set_time(&u);
                }
                let code = output(program, &dir, args).status.code();
                (code, fs::read_to_string(&u).unwrap().replace('\r', ""))
            });
            assert_eq!(got, expected, "{trust} {args:?}");
            assert_eq!(got.1.contains('E'), trust == "true", "{args:?}");
        }
    }
}
