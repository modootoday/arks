//! A file whose name is not UTF-8 is not left out in silence: the command names it, ends with 128
//! and changes nothing.
//!
//! git takes such a name, so these rows are arks's own. The quoting is that of git.
//! Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corequotePath>.
#![cfg(target_os = "linux")]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

const NAME: &[u8] = b"caf\xe9";

struct Place {
    tmp: TempDir,
}

impl Place {
    /// A repository with the file `k`, changed since the commit, and the new file `new`.
    fn new() -> Self {
        let place = Self {
            tmp: TempDir::new().unwrap(),
        };
        place.ok(&["init", "-q", "-b", "main"]);
        place.ok(&["commit", "-q", "--allow-empty", "-m", "empty"]);
        fs::write(place.at("k"), "1\n").unwrap();
        place.ok(&["add", "k"]);
        place.ok(&["commit", "-q", "-m", "one"]);
        fs::write(place.at("k"), "2\n").unwrap();
        fs::write(place.at("new"), "new\n").unwrap();
        place
    }

    fn at(&self, path: impl AsRef<OsStr>) -> PathBuf {
        self.tmp.path().join(path.as_ref())
    }

    fn run<A: AsRef<OsStr>>(&self, args: &[A]) -> (Option<i32>, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(args)
            .current_dir(self.tmp.path())
            .env("ARKS_PERSONALITY", "git")
            .env("HOME", self.tmp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
            )
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, out, said) = self.run(args);
        assert_eq!(code, Some(0), "{args:?}: {said}");
        out
    }

    /// `args` end with 128 and name the file as `shown`; the index, the files and the stash stay.
    fn refused(&self, args: &[&str], shown: &str) {
        let before = self.ok(&["ls-files", "-s"]);
        let (code, _, said) = self.run(args);
        let wanted = format!("fatal: arks cannot store a name that is not UTF-8, yet: {shown}\n");
        assert_eq!((code, said), (Some(128), wanted), "{args:?}");
        assert_eq!(self.ok(&["ls-files", "-s"]), before, "{args:?}");
        assert_eq!(self.ok(&["stash", "list"]), "", "{args:?}");
        assert_eq!(fs::read_to_string(self.at("k")).unwrap(), "2\n");
        assert_eq!(fs::read_to_string(self.at("new")).unwrap(), "new\n");
    }
}

#[test]
fn add_and_stash_name_the_file() {
    let place = Place::new();
    fs::write(place.at(OsStr::from_bytes(NAME)), "mine\n").unwrap();
    for args in [
        vec!["add", "-A"],
        vec!["add", "."],
        vec!["add", "-n", "."],
        vec!["add", "-N", "."],
        vec!["add", "-f", "."],
        vec!["add", "new", "."],
        vec!["stash", "-u"],
        vec!["stash", "push", "-q", "-a"],
    ] {
        place.refused(&args, "\"caf\\351\"");
    }
    let mine = fs::read_to_string(place.at(OsStr::from_bytes(NAME)));
    assert_eq!(mine.unwrap(), "mine\n");
}

#[test]
fn a_directory_counts_as_well() {
    let place = Place::new();
    let dir = place.at("d").join(OsStr::from_bytes(NAME));
    fs::create_dir_all(&dir).unwrap();
    place.ok(&["add", "-n", "-A"]);
    fs::write(dir.join("f"), "f\n").unwrap();
    place.refused(&["add", "-A"], "\"d/caf\\351/f\"");
    place.refused(&["add", "d"], "\"d/caf\\351/f\"");
}

/// What the command does not ask for, and what is ignored, does not stop it.
#[test]
fn other_files_go_on() {
    let place = Place::new();
    fs::create_dir(place.at("d")).unwrap();
    fs::write(place.at("d").join(OsStr::from_bytes(NAME)), "mine\n").unwrap();
    place.ok(&["add", "new"]);
    place.ok(&["add", "-u"]);
    assert_eq!(place.ok(&["ls-files"]), "k\nnew\n");
    place.ok(&["commit", "-q", "-a", "-m", "two"]);
    fs::write(place.at(".git/info/exclude"), "d\n").unwrap();
    place.ok(&["add", "-A"]);
    assert_eq!(place.ok(&["ls-files"]), "k\nnew\n");
}

/// U+FFFD is a character as any other. It stands for a byte that is not UTF-8 only in messages.
#[test]
fn the_replacement_character_is_a_name() {
    let place = Place::new();
    fs::write(place.at("caf\u{fffd}"), "a character\n").unwrap();
    place.ok(&["add", "-A"]);
    let files = place.ok(&["ls-files", "-z"]);
    assert_eq!(files, "caf\u{fffd}\0k\0new\0");
    // Both files are there now, and the tracked one does not hide the other.
    fs::write(place.at(OsStr::from_bytes(NAME)), "mine\n").unwrap();
    place.refused(&["add", "-A"], "\"caf\\351\"");
}

#[test]
fn an_argument_is_refused_without_a_panic() {
    let place = Place::new();
    fs::write(place.at(OsStr::from_bytes(NAME)), "mine\n").unwrap();
    for command in ["add", "status", "log", "ls-files", "checkout"] {
        let args = [command.as_bytes(), b"--", NAME].map(OsStr::from_bytes);
        let (code, _, said) = place.run(&args);
        let wanted = "fatal: arks cannot take an argument that is not UTF-8, yet: \"caf\\351\"\n";
        assert_eq!((code, said.as_str()), (Some(128), wanted), "{command}");
    }
    assert_eq!(place.ok(&["ls-files"]), "k\n");
}
