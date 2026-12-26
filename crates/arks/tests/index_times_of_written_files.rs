//! An index entry has the size and the times of its file only when the file holds the blob of the
//! entry. Otherwise `status`, `add`, `commit -a` and `stash` take the file as unchanged
//! (git-update-index(1), "Using --refresh").
//!
//! The times of the files are set, so that no result depends on the speed of the machine.

use std::cell::Cell;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

/// 2020-01-01 00:00:00 UTC.
const OLD: u64 = 1_577_836_800;

struct Repo(TempDir, Cell<u64>);

impl Repo {
    fn new() -> Self {
        let repo = Self(TempDir::new().unwrap(), Cell::new(OLD));
        repo.arks(&["init", "-q", "-b", "main"]);
        repo.arks(&["config", "core.autocrlf", "false"]);
        repo
    }

    fn root(&self) -> &Path {
        self.0.path()
    }

    fn run(&self, args: &[&str], editor: &str) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        command.args(args).current_dir(self.root());
        for role in ["AUTHOR", "COMMITTER"] {
            command
                .env(format!("GIT_{role}_NAME"), "Index Tester")
                .env(format!("GIT_{role}_EMAIL"), "index@example.com");
        }
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.root().join("no-config"))
            .env("ARKS_PERSONALITY", "git")
            .env("TZ", "UTC")
            .env_remove("ARKS_EDITOR")
            .env("GIT_EDITOR", editor)
            .output()
            .expect("spawn arks")
    }

    fn arks(&self, args: &[&str]) -> String {
        let out = self.run(args, "true");
        let why = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {why}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Write the file and set its time.
    fn write(&self, name: &str, text: &str) {
        fs::write(self.root().join(name), text).unwrap();
        self.make_old(name);
    }

    /// Each time is another one, a day after the one before.
    fn make_old(&self, name: &str) {
        let mut open = File::options();
        let file = open.write(true).open(self.root().join(name)).unwrap();
        self.1.set(self.1.get() + 86_400);
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(self.1.get());
        file.set_modified(time).unwrap();
    }

    fn commit(&self, files: &[(&str, &str)]) {
        for (name, text) in files {
            self.write(name, text);
            self.arks(&["add", name]);
        }
        self.arks(&["commit", "-qm", "change"]);
    }

    /// `script` is the smudge filter `late`.
    fn filter(&self, script: &str) {
        fs::write(self.root().join(".git/late.sh"), script).unwrap();
        self.arks(&["config", "filter.late.smudge", "sh .git/late.sh"]);
    }

    /// The next command, whichever it is, finds that `name` holds `text`.
    fn finds_the_change(&self, name: &str, text: &str, when: &str) {
        let place = self.root().join(".git/index");
        let index = fs::read(&place).unwrap();
        let shown = |rev: &str| self.arks(&["show", &format!("{rev}:{name}")]);

        assert_ne!(self.arks(&["diff", "--stat", "--", name]), "", "{when}");
        fs::write(&place, &index).unwrap();
        let status = self.arks(&["status", "--porcelain", "--", name]);
        assert_eq!(status.as_bytes().get(1), Some(&b'M'), "{when}: {status}");
        fs::write(&place, &index).unwrap();
        self.arks(&["add", name]);
        assert_eq!(shown(""), text, "{when}, add");
        fs::write(&place, &index).unwrap();
        self.arks(&["stash", "-q"]);
        assert_eq!(shown("stash"), text, "{when}, stash");
        self.write(name, text);
        fs::write(&place, &index).unwrap();
        self.arks(&["commit", "-qam", "all"]);
        assert_eq!(shown("HEAD"), text, "{when}, commit -a");
    }
}

#[test]
fn a_file_from_another_commit_is_a_change() {
    for (old, new) in [("one1\n", "two2\n"), ("one\n", "another size\n")] {
        let repo = Repo::new();
        repo.commit(&[("f", old)]);
        repo.commit(&[("f", new)]);
        repo.arks(&["restore", "--source=HEAD~1", "f"]);
        // The times from before may not stay in the entry either.
        repo.make_old("f");
        repo.finds_the_change("f", old, "restore --source");
    }
}

#[cfg(unix)]
#[test]
fn a_file_with_another_mode_is_a_change() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    repo.commit(&[("f", "one1\n")]);
    let executable = fs::Permissions::from_mode(0o755);
    fs::set_permissions(repo.root().join("f"), executable).unwrap();
    repo.arks(&["add", "f"]);
    repo.arks(&["commit", "-qm", "mode"]);
    repo.arks(&["restore", "--source=HEAD~1", "f"]);
    repo.make_old("f");
    repo.arks(&["commit", "-qam", "back"]);
    let tree = repo.arks(&["ls-tree", "HEAD", "f"]);
    assert!(tree.starts_with("100644 "), "{tree}");
}

/// The filter of `z` changes `f`, which was written before it, and sets its time.
#[test]
#[cfg_attr(windows, ignore = "the filter is a shell script with `touch -t`")]
fn an_edit_while_other_files_are_written_is_a_change() {
    for args in [
        &["restore", "."][..],
        &["checkout", "--", "."],
        &["checkout", "HEAD", "--", "."],
        &["restore", "--source=HEAD", "--staged", "--worktree", "."],
    ] {
        let repo = Repo::new();
        repo.commit(&[
            (".gitattributes", "z filter=late\n"),
            ("f", "one1\n"),
            ("z", "z\n"),
        ]);
        repo.filter("echo two2 >f\ntouch -t 202001010000 f\ncat\n");
        fs::remove_file(repo.root().join("f")).unwrap();
        fs::remove_file(repo.root().join("z")).unwrap();
        repo.arks(args);
        repo.arks(&["config", "--unset", "filter.late.smudge"]);
        repo.finds_the_change("f", "two2\n", &format!("{args:?}"));
    }
}

/// The filter of `z` only sets the time of `f`, which came from another commit.
#[test]
#[cfg_attr(windows, ignore = "the filter is a shell script with `touch -t`")]
fn a_file_from_another_commit_gets_no_times_later() {
    let repo = Repo::new();
    repo.commit(&[
        (".gitattributes", "z filter=late\n"),
        ("f", "one1\n"),
        ("z", "z\n"),
    ]);
    repo.commit(&[("f", "two2\n")]);
    repo.filter("touch -t 202001010000 f\ncat\n");
    repo.arks(&["restore", "--source=HEAD~1", "."]);
    repo.arks(&["config", "--unset", "filter.late.smudge"]);
    repo.finds_the_change("f", "one1\n", "restore --source .");
}

#[test]
#[cfg_attr(windows, ignore = "the editor is `cp`")]
fn a_part_taken_out_in_the_editor_stays_a_change() {
    let repo = Repo::new();
    let lines = |second: &str, last: &str| {
        let middle: String = (3..40).map(|n| format!("{n}\n")).collect();
        format!("1\n{second}\n{middle}{last}\n")
    };
    repo.commit(&[("f", &lines("2", "40"))]);
    repo.write("f", &lines("two", "forty"));
    let patch = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,5 +1,5 @@\n 1\n-2\n+two\n 3\n 4\n 5\n";
    fs::write(repo.root().join(".git/kept"), patch).unwrap();
    let editor = format!("cp {}", repo.root().join(".git/kept").display());
    let out = repo.run(&["add", "-e"], &editor);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(repo.arks(&["show", ":f"]), lines("two", "40"));
    repo.finds_the_change("f", &lines("two", "forty"), "add -e");
}

#[test]
fn merge_one_file_does_not_hide_an_edit() {
    let repo = Repo::new();
    repo.commit(&[("k", "k\n")]);
    repo.write("n", "one\n");
    repo.arks(&["add", "n"]);
    let ours = repo.arks(&["rev-parse", ":n"]);
    repo.write("n", "two\n");
    repo.arks(&["merge-one-file", "", ours.trim(), "", "n", "", "100644", ""]);
    repo.finds_the_change("n", "two\n", "merge-one-file");
}
