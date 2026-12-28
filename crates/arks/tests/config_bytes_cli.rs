//! Commands that change a configuration file, on a file with a name that is not UTF-8:
//! `André` in Latin-1 and a Korean name in EUC-KR. No line of it may get lost. Most of them change
//! the file as git does; the others refuse to.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const NAMES: [&[u8]; 2] = [b"Andr\xe9", b"\xb1\xe8\xc3\xb6\xbc\xf6"];

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let f = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(f.path("home")).unwrap();
        std::fs::create_dir(f.path("repo")).unwrap();
        f.ok(&["init", "-q"]);
        f.ok(&["config", "user.name", "T"]);
        f.ok(&["config", "user.email", "t@example.invalid"]);
        std::fs::create_dir(f.path("repo/d")).unwrap();
        std::fs::write(f.path("repo/d/a.txt"), "a\n").unwrap();
        f.ok(&["add", "."]);
        f.ok(&["commit", "-q", "-m", "one"]);
        f
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(args)
            .current_dir(self.path("repo"))
            .env("ARKS_PERSONALITY", "arks")
            .env("HOME", self.path("home"))
            .env("USERPROFILE", self.path("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_EDITOR", "true")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) {
        let out = self.run(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    /// Appends a section with `name`, a remote and an alias to the file.
    fn add_name(&self, rel: &str, name: &[u8]) -> Vec<u8> {
        let path = self.path(rel);
        let mut text = std::fs::read(&path).unwrap_or_default();
        text.extend_from_slice(b"[user]\n\tname = ");
        text.extend_from_slice(name);
        text.extend_from_slice(
            b"\n[remote \"origin\"]\n\turl = https://example.invalid/r.git\n\
              \tfetch = +refs/heads/*:refs/remotes/origin/*\n[alias]\n\tst = status\n",
        );
        std::fs::write(&path, &text).unwrap();
        text
    }
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

/// Runs `args` with such a name in the file `rel` and expects a refusal that leaves it alone.
fn refuses(rel: &str, prepare: &[&[&str]], args: &[&str]) {
    for name in NAMES {
        let f = Fixture::new();
        for p in prepare {
            f.ok(p);
        }
        let before = f.add_name(rel, name);
        let out = f.run(args);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        assert_eq!(read(&f.path(rel)), before, "{args:?} changed {rel}");
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(err.contains("is not valid UTF-8"), "{args:?}: {err}");
        assert!(err.contains("nothing was written"), "{args:?}: {err}");
        let lock = f.path(&format!("{rel}.lock"));
        assert!(!lock.exists(), "{args:?} left {}", lock.display());
    }
}

const LOCAL: &str = "repo/.git/config";
const GLOBAL: &str = "home/.gitconfig";

/// Runs `args` with such a name in the file `rel`: it ends with 0 and the lines of the name and
/// of the file behind it are all there.
fn changes(rel: &str, prepare: &[&[&str]], args: &[&str]) {
    for name in NAMES {
        let f = Fixture::new();
        for p in prepare {
            f.ok(p);
        }
        let before = f.add_name(rel, name);
        f.ok(args);
        let after = read(&f.path(rel));
        assert_ne!(after, before, "{args:?}");
        let line = [b"\tname = ", name].concat();
        let found = after.windows(line.len()).any(|part| part == line);
        assert!(found, "{args:?} changed the name in {rel}");
    }
}

/// As git 2.43.0 and 2.56.1.
#[test]
fn config_changes_a_file_with_such_a_name() {
    changes(LOCAL, &[], &["config", "core.x", "1"]);
    changes(LOCAL, &[], &["config", "--add", "core.x", "1"]);
    changes(LOCAL, &[], &["config", "--unset", "alias.st"]);
    changes(LOCAL, &[], &["config", "--remove-section", "alias"]);
    changes(LOCAL, &[], &["config", "--rename-section", "alias", "x"]);
    changes(GLOBAL, &[], &["config", "--global", "core.x", "1"]);
}

/// As git 2.43.0 and 2.56.1.
#[test]
fn other_commands_change_a_file_with_such_a_name() {
    let url = "https://example.invalid/2";
    changes(LOCAL, &[], &["remote", "add", "o2", url]);
    changes(LOCAL, &[], &["remote", "set-url", "origin", url]);
    changes(LOCAL, &[], &["remote", "remove", "origin"]);
    changes(LOCAL, &[], &["maintenance", "register"]);
    changes(GLOBAL, &[], &["maintenance", "register"]);
    let register: &[&str] = &["maintenance", "register"];
    changes(GLOBAL, &[register], &["maintenance", "unregister"]);
    changes(LOCAL, &[], &["lfs", "install"]);
}

#[test]
fn sparse_checkout_keeps_the_file() {
    refuses(LOCAL, &[], &["sparse-checkout", "set", "d"]);
    refuses(LOCAL, &[], &["sparse-checkout", "init"]);
    refuses(
        LOCAL,
        &[&["sparse-checkout", "set", "d"]],
        &["sparse-checkout", "disable"],
    );
}

/// As git 2.56.1.
#[test]
fn refs_migrate_changes_a_file_with_such_a_name() {
    let format = "--ref-format=reftable";
    changes(LOCAL, &[], &["refs", "migrate", format, "--no-reflog"]);
}

/// As git 2.43.0 and 2.56.1.
#[test]
fn submodule_init_changes_a_file_with_such_a_name() {
    for name in NAMES {
        let f = Fixture::new();
        std::fs::write(
            f.path("repo/.gitmodules"),
            "[submodule \"s\"]\n\tpath = s\n\turl = https://example.invalid/s\n",
        )
        .unwrap();
        let link = "160000,1111111111111111111111111111111111111111,s";
        f.ok(&["update-index", "--add", "--cacheinfo", link]);
        let before = f.add_name(LOCAL, name);
        f.ok(&["submodule", "init"]);
        let after = read(&f.path(LOCAL));
        let section = b"[submodule \"s\"]\n\tactive = true\n\turl = https://example.invalid/s\n";
        assert_eq!(after, [&before[..], section].concat());
        assert!(!f.path("repo/.git/config.lock").exists());
    }
}

#[test]
fn branch_description_that_cannot_be_read_does_not_remove_the_old_one() {
    let f = Fixture::new();
    f.ok(&["config", "branch.main.description", "old"]);
    f.ok(&["config", "branch.master.description", "old"]);
    let before = read(&f.path(LOCAL));
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(["branch", "--edit-description"])
        .current_dir(f.path("repo"))
        .env("ARKS_PERSONALITY", "arks")
        .env("HOME", f.path("home"))
        .env("GIT_EDITOR", "printf 'caf\\351\\n' >")
        .output()
        .unwrap();
    if cfg!(unix) {
        assert!(!out.status.success(), "{out:?}");
    }
    assert_eq!(read(&f.path(LOCAL)), before);
}
