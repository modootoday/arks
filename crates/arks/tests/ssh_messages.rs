//! What ssh says reaches the user, however much it is, and a missing answer ends as with git.
//!
//! Cite: <https://git-scm.com/docs/git#_environment_variables> (`GIT_SSH_COMMAND`). The rows are
//! measured with git 2.43.0 and 2.56.1. Scripts stand for ssh and connect nowhere.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

struct Place {
    tmp: TempDir,
}

impl Place {
    /// The repository `r` with one commit, `b.git` with the same one, and the remote `o` for it
    /// by ssh.
    fn new() -> Self {
        let place = Self {
            tmp: TempDir::new().unwrap(),
        };
        let root = place.tmp.path().display().to_string();
        place.ok(".", &["init", "-q", "-b", "main", "r"]);
        place.ok("r", &["commit", "-q", "--allow-empty", "-m", "one"]);
        place.ok("r", &["clone", "-q", "--bare", ".", "../b.git"]);
        let url = format!("ssh://h{root}/b.git");
        place.ok("r", &["config", "remote.o.url", &url]);
        let fetch = "+refs/heads/*:refs/remotes/o/*";
        place.ok("r", &["config", "remote.o.fetch", fetch]);
        // The other side starts the program of the place, not one from `PATH`.
        let peer = format!(
            "\"$ARKS\" \"$(echo \"$2\" | sed \"s/^git-\\([a-z-]*\\) .*/\\1/\")\" \"{root}/b.git\""
        );
        place.script("no", "echo 'Permission denied (publickey).' >&2; exit 255");
        place.script("quiet", "exit 0");
        place.script("banner", &format!("echo 'a banner' >&2; exec {peer}"));
        let much = "yes 'a line of the server' | head -n 10000 >&2";
        place.script("much", &format!("{much}; exec {peer}"));
        place.script("much-no", &format!("{much}; exit 255"));
        place
    }

    fn script(&self, name: &str, text: &str) {
        let path = self.tmp.path().join(name);
        let options = "while [ \"$1\" = -o ]; do shift 2; done";
        fs::write(&path, format!("#!/bin/sh\n{options}\n{text}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self, dir: &str, ssh: &str, args: &[&str]) -> (Option<i32>, String) {
        let ssh: PathBuf = self.tmp.path().join(ssh);
        let out = Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(args)
            .current_dir(self.tmp.path().join(dir))
            .env("ARKS", env!("CARGO_BIN_EXE_arks"))
            .env("ARKS_PERSONALITY", "git")
            .env("HOME", self.tmp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
            )
            .env("GIT_SSH_COMMAND", ssh)
            .env("GIT_SSH_VARIANT", "ssh")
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
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code(), said)
    }

    fn ok(&self, dir: &str, args: &[&str]) {
        let (code, said) = self.run(dir, "no", args);
        assert_eq!(code, Some(0), "{args:?}: {said}");
    }
}

const NO_ANSWER: &str = "fatal: Could not read from remote repository.\n\n\
    Please make sure you have the correct access rights\nand the repository exists.\n";

fn commands(url: &str) -> [(Vec<&str>, i32); 5] {
    [
        (vec!["ls-remote", "o"], 128),
        (vec!["fetch", "-q", "o"], 128),
        (vec!["pull", "-q", "o", "main"], 1),
        (vec!["push", "-q", "o", "main:new"], 128),
        (vec!["clone", "-q", url, "n"], 128),
    ]
}

#[test]
fn why_ssh_failed_is_told() {
    let place = Place::new();
    let url = format!("ssh://h{}/b.git", place.tmp.path().display());
    for (args, status) in commands(&url) {
        let (code, said) = place.run("r", "no", &args);
        assert_eq!(code, Some(status), "{args:?}: {said}");
        let wanted = format!("Permission denied (publickey).\n{NO_ANSWER}");
        assert_eq!(said, wanted, "{args:?}");
        let (code, said) = place.run("r", "quiet", &args);
        assert_eq!((code, said.as_str()), (Some(status), NO_ANSWER), "{args:?}");
    }
}

#[test]
fn what_the_server_says_is_shown() {
    let place = Place::new();
    let url = format!("ssh://h{}/b.git", place.tmp.path().display());
    for (args, _) in commands(&url) {
        let (code, said) = place.run("r", "banner", &args);
        assert_eq!(code, Some(0), "{args:?}: {said}");
        // `clone` and the others may start ssh more than once.
        assert!(said.contains("a banner\n"), "{args:?}: {said}");
    }
}

/// 230,000 bytes, more than a pipe holds.
#[test]
fn much_text_does_not_stop_the_command() {
    let place = Place::new();
    let url = format!("ssh://h{}/b.git", place.tmp.path().display());
    let line = "a line of the server\n";
    for (args, status) in commands(&url) {
        let (code, said) = place.run("r", "much-no", &args);
        assert_eq!(code, Some(status), "{args:?}");
        assert_eq!(said.matches(line).count(), 10_000, "{args:?}");
        assert!(said.ends_with(NO_ANSWER), "{args:?}");
        let (code, said) = place.run("r", "much", &args);
        assert_eq!(code, Some(0), "{args:?}");
        assert!(said.matches(line).count() >= 10_000, "{args:?}");
    }
}

/// The program on the other side is told when nothing is wanted, so it has nothing to complain of.
#[test]
fn the_other_side_does_not_complain() {
    let place = Place::new();
    for args in [
        vec!["fetch", "-q", "o"],
        vec!["ls-remote", "-q", "o", "refs/heads/none"],
        vec!["fetch", "-q", "o"],
        vec!["push", "-q", "o", "main:new"],
        vec!["push", "-q", "o", "main:new"],
        vec!["push", "-q", "-n", "o", "main:other"],
        vec!["push", "-q", "o", ":new"],
    ] {
        let (code, said) = place.run("r", "banner", &args);
        assert_eq!(code, Some(0), "{args:?}: {said}");
        assert_eq!(said.replace("a banner\n", ""), "", "{args:?}");
    }
}

/// ssh can leave a program behind that holds its standard output, and the other side can write on
/// behind its answer. The command waits for ssh alone, and does not stop.
#[test]
fn the_command_ends_with_ssh() {
    let place = Place::new();
    let banner = fs::read_to_string(place.tmp.path().join("banner")).unwrap();
    let peer = banner
        .lines()
        .last()
        .unwrap()
        .split_once("exec ")
        .unwrap()
        .1;
    let behind = "{ sleep 20; echo over >\"$0.over\"; } 2>/dev/null &";
    place.script("behind", &format!("{behind}\nexec {peer}"));
    place.script("longer", &format!("{peer}\nyes | head -n 150000"));
    for (ssh, args, status) in [
        ("behind", vec!["ls-remote", "-q", "o"], 0),
        ("behind", vec!["push", "-q", "o", "main:new"], 0),
        ("longer", vec!["ls-remote", "-q", "o"], 0),
        ("longer", vec!["push", "-q", "o", "main:other"], 1),
    ] {
        let (code, said) = place.run("r", ssh, &args);
        assert_eq!(code, Some(status), "{ssh}, {args:?}: {said}");
        assert!(!place.tmp.path().join("behind.over").exists(), "{args:?}");
    }
}
