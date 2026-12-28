//! A configuration file that is a symbolic link stays one: `config` changes the file that it
//! leads to.
//!
//! Cite: `--global` and `-f` in <https://git-scm.com/docs/git-config>. Every row was measured
//! with git 2.43.0 and 2.56.1 on Linux.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const TEXT: &str = "[a]\n\tb = 1\n[s \"x\"]\n\ty = 2\n";

struct Place {
    _dir: TempDir,
    top: PathBuf,
}

impl Place {
    /// The repository `r` and the home directory `h` with a directory `h/dots`.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let top = dir.path().to_path_buf();
        let here = Self { _dir: dir, top };
        fs::create_dir_all(here.top.join("h/dots")).unwrap();
        here.ok(".", &["init", "-q", "-b", "main", "r"]);
        here
    }

    fn command(&self, cwd: &str, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_CONFIG_GLOBAL"] {
            command.env_remove(name);
        }
        command
            .args(args)
            .current_dir(self.top.join(cwd))
            .env("HOME", self.top.join("h"))
            .env("XDG_CONFIG_HOME", self.top.join("none"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("ARKS_PERSONALITY", "git");
        command
    }

    fn run(&self, cwd: &str, args: &[&str]) -> Output {
        self.command(cwd, args).output().unwrap()
    }

    fn ok(&self, cwd: &str, args: &[&str]) {
        let out = self.run(cwd, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {err}");
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.top.join(name)).unwrap()
    }
}

#[cfg(unix)]
fn make_link(to: &str, link: &Path) {
    std::os::unix::fs::symlink(to, link).unwrap();
}

#[cfg(windows)]
fn make_link(to: &str, link: &Path) {
    std::os::windows::fs::symlink_file(to, link).unwrap();
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).unwrap().is_symlink()
}

/// Where the file is, the options that name it, and the file that its link names.
const FILES: [(&str, &[&str], &str); 3] = [
    ("r/.git/config", &[], "real"),
    ("h/.gitconfig", &["--global"], "dots/gitconfig"),
    ("r/my", &["--file", "my"], "real"),
];

#[test]
#[cfg_attr(windows, ignore = "a link needs a right of its own there")]
fn the_file_behind_a_link_is_changed() {
    let changes: [(&[&str], &str, &str); 4] = [
        (&["a.b", "c"], "b = 1", "b = c"),
        (&["--unset", "s.x.y"], "[s \"x\"]\n\ty = 2\n", ""),
        (&["--rename-section", "s.x", "s.z"], "\"x\"", "\"z\""),
        (&["--remove-section", "s.x"], "[s \"x\"]\n\ty = 2\n", ""),
    ];
    for (file, options, named) in FILES {
        for is_chain in [false, true] {
            for (change, old, new) in changes {
                let place = Place::new();
                let path = place.top.join(file);
                let before = fs::read_to_string(&path).unwrap_or_default() + TEXT;
                let _ = fs::remove_file(&path);
                let real = path.with_file_name(named);
                fs::write(&real, &before).unwrap();
                let beside = path.with_file_name("mid");
                if is_chain {
                    make_link(named, &beside);
                    make_link("mid", &path);
                } else {
                    make_link(named, &path);
                }
                place.ok("r", &[&["config"], options, change].concat());
                let row = format!("{file} {change:?}, chain: {is_chain}");
                let after = fs::read_to_string(&real).unwrap();
                assert_eq!(after, before.replacen(old, new, 1), "{row}");
                assert!(is_link(&path), "{row}");
                assert!(!is_chain || is_link(&beside), "{row}");
                let lock = format!("{}.lock", real.display());
                assert!(!Path::new(&lock).exists(), "{row}");
            }
        }
    }
}

#[test]
#[cfg_attr(windows, ignore = "a link needs a right of its own there")]
fn a_link_to_no_file_makes_the_file() {
    for (file, options, named) in &FILES[1..] {
        let place = Place::new();
        let path = place.top.join(file);
        make_link(named, &path);
        place.ok("r", &[&["config"], *options, &["a.b", "c"]].concat());
        assert!(is_link(&path), "{file}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "[a]\n\tb = c\n");
        // Without the directory there is no place for the lock.
        fs::remove_file(&path).unwrap();
        make_link("none/real", &path);
        let out = place.run("r", &[&["config"], *options, &["a.b", "c"]].concat());
        assert_eq!(out.status.code(), Some(255), "{file}");
        assert!(is_link(&path), "{file}");
    }
}

/// The lock is that of the file behind the link, not one beside the link.
#[test]
#[cfg_attr(windows, ignore = "a link needs a right of its own there")]
fn the_lock_belongs_to_the_file_behind_the_link() {
    let place = Place::new();
    let path = place.top.join("h/.gitconfig");
    make_link("dots/gitconfig", &path);
    fs::write(place.top.join("h/dots/gitconfig"), TEXT).unwrap();
    let lock = place.top.join("h/dots/gitconfig.lock");
    fs::write(&lock, "").unwrap();
    let change = ["config", "--global", "a.b", "c"];
    assert_eq!(place.run("r", &change).status.code(), Some(255));
    assert_eq!(place.read("h/dots/gitconfig"), TEXT);
    assert!(lock.exists() && is_link(&path));
    fs::remove_file(&lock).unwrap();
    fs::write(place.top.join("h/.gitconfig.lock"), "").unwrap();
    place.ok("r", &change);
    assert_eq!(
        place.read("h/dots/gitconfig"),
        TEXT.replace("b = 1", "b = c")
    );
}

/// A command that ends with 0 has written its setting, also beside another one.
#[test]
#[cfg_attr(windows, ignore = "a link needs a right of its own there")]
fn two_at_once_lose_nothing() {
    let place = Place::new();
    let path = place.top.join("h/.gitconfig");
    make_link("dots/gitconfig", &path);
    let mut written = Vec::new();
    for round in 0..10 {
        let names = [0, 1].map(|one| format!("t.k{round}x{one}"));
        let two = names.each_ref().map(|name| {
            let mut command = place.command("r", &["config", "--global", name, "1"]);
            command.stderr(std::process::Stdio::null()).spawn().unwrap()
        });
        for (mut one, name) in two.into_iter().zip(names) {
            if one.wait().unwrap().success() {
                written.push(name);
            }
        }
    }
    assert!(written.len() >= 10);
    for name in written {
        place.ok("r", &["config", "--global", &name]);
    }
    assert!(is_link(&path));
}
