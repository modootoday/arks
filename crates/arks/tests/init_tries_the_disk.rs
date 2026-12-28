//! `init` and `clone` try the disk and write what it can do into `core`, and what `add` makes of
//! an execute bit that the disk does not keep.
//!
//! Cite: `core.fileMode`, `core.ignoreCase` and `core.symlinks` in
//! <https://git-scm.com/docs/git-config>. Every row was measured with git 2.43.0 and 2.56.1 on
//! Linux, and on a Windows disk that Linux had mounted.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Place {
    _dir: TempDir,
    top: PathBuf,
}

impl Place {
    /// `src` has one commit with the file `f`.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let top = dir.path().to_path_buf();
        let here = Self { _dir: dir, top };
        here.ok(".", "init -q -b main src");
        fs::write(here.top.join("src/f"), "1\n").unwrap();
        here.ok("src", "add f");
        here.ok("src", "commit -qm one");
        here
    }

    fn run(&self, cwd: &str, line: &str) -> Output {
        self.command(cwd, line).output().unwrap()
    }

    fn command(&self, cwd: &str, line: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            command.env_remove(name);
        }
        command
            .args(line.split_whitespace())
            .current_dir(self.top.join(cwd))
            .env("HOME", &self.top)
            .env("XDG_CONFIG_HOME", self.top.join("none"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "A")
            .env("GIT_COMMITTER_EMAIL", "a@example.com")
            .env("ARKS_PERSONALITY", "git");
        command
    }

    fn ok(&self, cwd: &str, line: &str) -> String {
        let out = self.run(cwd, line);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{line}: {err}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// What the file `config` has for the four names, `-` for nothing.
    fn settings(&self, config: &str) -> [String; 4] {
        ["filemode", "symlinks", "ignorecase", "precomposeunicode"].map(|name| {
            let line = format!("config -f {config} core.{name}");
            let out = String::from_utf8(self.run(".", &line).stdout).unwrap();
            if out.is_empty() { "-" } else { out.trim_end() }.to_string()
        })
    }

    /// The same, as the disk of the tests answers.
    fn disk(&self) -> [String; 4] {
        let file = self.top.join("trial");
        fs::write(&file, "").unwrap();
        let link = self.top.join("trial-link");
        let has_links = make_link(&file, &link).is_ok();
        let ignores_case = self.top.join("TRIAL").exists();
        fs::write(self.top.join("trial-\u{e4}"), "").unwrap();
        let joins = cfg!(target_os = "macos") && self.top.join("trial-a\u{308}").exists();
        let only = |is_needed: bool, value: &str| if is_needed { value } else { "-" }.to_string();
        [
            keeps_mode(&file).to_string(),
            only(!has_links, "false"),
            only(ignores_case, "true"),
            only(joins, "true"),
        ]
    }

    /// `r` keeps links as files. The link `l` leads to `main` on the branch `main`, which is
    /// checked out, and to `other` on `other`.
    fn with_a_link_on_two_branches() -> Self {
        let place = Self::new();
        place.ok(".", "init -q -b main r");
        place.ok("r", "config core.symlinks false");
        for target in ["main", "other"] {
            fs::write(place.top.join("target"), target).unwrap();
            let id = place.ok("r", "hash-object -w ../target");
            let entry = format!("120000,{},l", id.trim());
            place.ok("r", &format!("update-index --add --cacheinfo {entry}"));
            place.ok("r", &format!("commit -qm {target}"));
        }
        place.ok("r", "branch other");
        place.ok("r", "reset -q --hard HEAD~1");
        assert_eq!(fs::read(place.top.join("r/l")).unwrap(), b"main");
        place
    }

    /// What a file holds that is no link.
    fn plain_file(&self, name: &str) -> String {
        let file = self.top.join(name);
        assert!(fs::symlink_metadata(&file).unwrap().is_file());
        fs::read_to_string(file).unwrap()
    }

    /// Where the link `l` leads to in a commit of `r`.
    fn target(&self, commit: &str) -> String {
        self.ok("r", &format!("cat-file blob {commit}:l"))
    }

    /// Mode and name of every entry of the index of `r`.
    fn modes(&self) -> String {
        let entries = self.ok("r", "ls-files -s");
        let rows = entries.lines().map(|line| {
            let (entry, name) = line.split_once('\t').unwrap();
            format!("{} {name},", &entry[..6])
        });
        rows.collect()
    }
}

#[cfg(unix)]
fn make_link(to: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(to, link)
}

#[cfg(windows)]
fn make_link(to: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(to, link)
}

#[cfg(unix)]
fn set_mode(file: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn keeps_mode(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let has = |mode: u32| {
        set_mode(file, mode);
        fs::metadata(file).unwrap().permissions().mode() & 0o100 == mode & 0o100
    };
    has(0o755) && has(0o644)
}

/// Windows has no execute bit.
#[cfg(windows)]
fn set_mode(_: &Path, _: u32) {}

#[cfg(windows)]
fn keeps_mode(_: &Path) -> bool {
    false
}

#[test]
fn a_new_repository_states_what_the_disk_can_do() {
    let place = Place::new();
    let disk = place.disk();
    // A setting for all repositories says nothing about this disk.
    let other = "[core]\n\tfilemode = false\n\tignorecase = false\n\tsymlinks = true\n";
    fs::write(place.top.join(".gitconfig"), other).unwrap();
    place.ok(".", "init -q -b main super");
    for (cwd, line, config) in [
        (".", "init -q a", "a/.git/config"),
        (".", "init -q --bare b", "b/config"),
        (".", "init -q --shared c", "c/.git/config"),
        (".", "init -q --object-format=sha256 d", "d/.git/config"),
        (".", "init -q --separate-git-dir=e.git e", "e.git/config"),
        (".", "-c core.filemode=false init -q g", "g/.git/config"),
        (".", "clone -q src h", "h/.git/config"),
        (".", "clone -q --bare src i", "i/config"),
        (".", "clone -q --mirror src j", "j/config"),
        (".", "clone -q --shared src k", "k/.git/config"),
        (".", "clone -q --no-checkout src l", "l/.git/config"),
        (
            "super",
            "-c protocol.file.allow=always submodule --quiet add ../src m",
            "super/.git/modules/m/config",
        ),
    ] {
        let line = line.replace("../src", &place.top.join("src").display().to_string());
        place.ok(cwd, &line);
        assert_eq!(place.settings(config), disk, "{line}");
        let git_dir = place.top.join(config).parent().unwrap().to_path_buf();
        let mut names = fs::read_dir(git_dir)
            .unwrap()
            .map(|x| x.unwrap().file_name());
        assert!(
            !names.any(|x| x.to_string_lossy().contains("trial")),
            "{line}"
        );
    }
}

/// `clone -c` has the last word: its value comes after the one of the disk.
#[test]
fn a_setting_of_the_command_line_stays_in_a_clone() {
    let place = Place::new();
    place.ok(".", "clone -q -c core.ignorecase=false src a");
    let [filemode, _, ignorecase, _] = place.disk();
    let seen = place.settings("a/.git/config");
    assert_eq!([&seen[0], "false"], [&filemode, seen[2].as_str()]);
    let all = place.ok(".", "config -f a/.git/config --get-all core.ignorecase");
    assert_eq!(all.lines().count(), 1 + usize::from(ignorecase == "true"));
}

/// With `core.filemode=false` a new file has no execute bit, and an entry keeps the one it has.
#[test]
fn a_mode_that_the_disk_does_not_keep_is_not_recorded() {
    for (line, new) in [
        ("add n", "100644 n,"),
        ("add .", "100644 n,"),
        ("add -N n", "100644 n,"),
        ("update-index --add n", "100644 n,"),
        ("add --chmod=+x n", "100755 n,"),
        ("commit -qam two", ""),
        ("add -u", ""),
    ] {
        let place = Place::new();
        place.ok(".", "init -q -b main r");
        let file = |name: &str| place.top.join("r").join(name);
        for name in ["f", "k"] {
            fs::write(file(name), "1\n").unwrap();
        }
        place.ok("r", "config core.filemode false");
        place.ok("r", "add f");
        place.ok("r", "add --chmod=+x k");
        place.ok("r", "commit -qm one");
        for name in ["f", "k", "n"] {
            fs::write(file(name), "2, longer\n").unwrap();
        }
        set_mode(&file("f"), 0o755);
        set_mode(&file("k"), 0o644);
        set_mode(&file("n"), 0o755);
        place.ok("r", line);
        assert_eq!(place.modes(), format!("100644 f,100755 k,{new}"), "{line}");
    }
}

#[test]
fn stash_records_a_new_file_without_the_bit() {
    let place = Place::new();
    place.ok("src", "config core.filemode false");
    fs::write(place.top.join("src/n"), "2\n").unwrap();
    set_mode(&place.top.join("src/n"), 0o755);
    place.ok("src", "stash -q -u");
    let tree = place.ok("src", "ls-tree -r stash@{0}^3");
    assert!(tree.starts_with("100644 blob "), "{tree}");
}

/// With `core.symlinks=false` a file stands for a link of the index.
#[test]
fn a_file_in_the_place_of_a_link_is_recorded_as_a_link() {
    for line in [
        "add .",
        "add -A",
        "add -u",
        "add l",
        "add --renormalize l",
        "commit -qam two",
        "commit -qm two l",
        "update-index l",
        "update-index --add l",
    ] {
        for text in ["f", "other"] {
            let place = Place::new();
            place.ok(".", "init -q -b main r");
            place.ok("r", "config core.symlinks false");
            let file = |name: &str| place.top.join("r").join(name);
            fs::write(file("f"), "1\n").unwrap();
            fs::write(place.top.join("text"), "f").unwrap();
            place.ok("r", "add f");
            let id = place.ok("r", "hash-object -w --no-filters ../text");
            let link = format!("update-index --add --cacheinfo 120000,{},l", id.trim());
            place.ok("r", &link);
            place.ok("r", "commit -qm one");
            fs::write(file("l"), text).unwrap();
            if text == "f" && line.starts_with("commit") {
                assert_eq!(place.run("r", line).status.code(), Some(1), "{line}");
            } else {
                place.ok("r", line);
            }
            assert_eq!(place.modes(), "100644 f,120000 l,", "{line}");
            assert_eq!(place.ok("r", "cat-file blob :l"), text, "{line}");
        }
    }
}

/// A conflict that is resolved with `add` or `commit -a` keeps the mode of our side; without our
/// side it is that of the base, then theirs.
#[test]
fn a_resolved_conflict_has_the_mode_of_our_side() {
    let cases = [
        (&["100644 1", "100755 2", "100644 3"][..], "100755"),
        (&["100644 1", "100644 2", "100755 3"], "100644"),
        (&["100644 1", "120000 2", "100644 3"], "120000"),
        (&["120000 1", "100644 2", "120000 3"], "100644"),
        (&["100755 1", "100644 3"], "100755"),
        (&["120000 3"], "120000"),
    ];
    for (sides, mode) in cases {
        let place = Place::new();
        place.ok(".", "init -q -b main r");
        place.ok("r", "config core.filemode false");
        place.ok("r", "config core.symlinks false");
        fs::write(place.top.join("r/f"), "text\n").unwrap();
        let id = place.ok("r", "hash-object -w f");
        let list: String = sides
            .iter()
            .map(|side| {
                let (mode, stage) = side.split_once(' ').unwrap();
                format!("{mode} {} {stage}\tf\n", id.trim())
            })
            .collect();
        fs::write(place.top.join("list"), list).unwrap();
        for line in ["add f", "add .", "add -u", "commit -qam one"] {
            let list = fs::File::open(place.top.join("list")).unwrap();
            place.ok("r", "update-index --force-remove f");
            // The stages come from stock git: arks does not read the lines of `ls-files -s` yet.
            let mut unmerged = Command::new("git");
            unmerged.args(["update-index", "--index-info"]);
            let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
            unmerged.env("GIT_CONFIG_GLOBAL", config);
            unmerged.current_dir(place.top.join("r")).stdin(list);
            assert!(unmerged.status().unwrap().success());
            place.ok("r", line);
            assert_eq!(place.modes(), format!("{mode} f,"), "{sides:?} {line}");
        }
    }
}

#[test]
fn a_link_of_another_branch_is_written_as_a_file() {
    let lines = [
        "switch -q other",
        "checkout -q other",
        "merge -q other",
        "merge -q --no-ff -m two other",
        "pull -q --no-rebase . other",
        "rebase -q other",
        "cherry-pick other",
        "cherry-pick -n other",
        "reset -q --keep other",
        "reset -q --merge other",
    ];
    for line in lines {
        let place = Place::new();
        place.ok("src", "config core.symlinks false");
        let id = place.ok("src", "rev-parse HEAD:f");
        let entry = format!("120000,{},l", id.trim());
        place.ok("src", &format!("update-index --add --cacheinfo {entry}"));
        place.ok("src", "commit -qm two");
        place.ok("src", "branch other");
        place.ok("src", "reset -q --hard HEAD~1");
        place.ok("src", line);
        assert_eq!(place.plain_file("src/l"), "1\n", "{line}");
        assert_eq!(place.ok("src", "diff --name-only"), "", "{line}");
    }
}

/// A file that stands for a link has no changes while it holds the target. Commands that move the
/// branch go on then and write such a file again. They refuse an edit that is not committed.
#[test]
fn a_file_that_stands_for_a_link_is_no_change() {
    let lines = [
        ("switch -q other", "other"),
        ("checkout -q other", "other"),
        ("merge -q other", "other"),
        ("pull -q --no-rebase . other", "other"),
        ("rebase -q other", "other"),
        ("cherry-pick other", "other"),
        ("reset -q --keep other", "other"),
    ];
    for (line, target) in lines {
        let place = Place::with_a_link_on_two_branches();
        fs::write(place.top.join("r/l"), "new").unwrap();
        assert!(!place.run("r", line).status.success(), "{line}");
        assert_eq!(fs::read(place.top.join("r/l")).unwrap(), b"new", "{line}");

        fs::write(place.top.join("r/l"), "main").unwrap();
        if line.starts_with("reset") {
            // `reset --keep` may refuse a file for its new time alone.
            place.ok("r", "add l");
        }
        place.ok("r", line);
        assert_eq!(place.target("HEAD"), target, "{line}");
        assert_eq!(place.plain_file("r/l"), target, "{line}");
        assert_eq!(place.modes(), "120000 l,", "{line}");
    }
}

#[test]
fn a_branch_is_left_after_the_commit_of_a_file_that_stands_for_a_link() {
    let place = Place::with_a_link_on_two_branches();
    fs::write(place.top.join("r/l"), "new").unwrap();
    place.ok("r", "commit -qam new");
    place.ok("r", "switch -q other");
    assert_eq!(place.target("HEAD"), "other");
    assert_eq!(place.plain_file("r/l"), "other");
    place.ok("r", "switch -q main");
    assert_eq!(place.target("HEAD"), "new");
    assert_eq!(place.plain_file("r/l"), "new");
    assert_eq!(place.modes(), "120000 l,");
}
