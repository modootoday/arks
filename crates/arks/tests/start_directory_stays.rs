//! A command keeps the directory it was started in. When a file has to be in its place, the
//! command is refused before anything is changed.
//! Compared with git: the exit code, the files, the directories, the index and the commit.
//! Cite: <https://git-scm.com/docs/git-reset>, <https://git-scm.com/docs/git-switch>, release
//! notes of git 2.35.0.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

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
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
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

/// Files with their text and directories below `dir`, without `.git`.
fn tree(top: &Path, dir: &Path, out: &mut Vec<String>) {
    let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries.iter().filter(|e| e.file_name() != ".git") {
        let path = entry.path();
        let name = path.strip_prefix(top).unwrap().display().to_string();
        let name = name.replace(std::path::MAIN_SEPARATOR, "/");
        if path.is_dir() {
            out.push(format!("{name}/"));
            tree(top, &path, out);
        } else {
            out.push(format!("{name}={}", fs::read_to_string(&path).unwrap()));
        }
    }
}

fn state(dir: &Path) -> (Vec<String>, String, String) {
    let mut files = Vec::new();
    tree(dir, dir, &mut files);
    let index = git(dir, &["ls-files", "-s"]);
    (files, index, git(dir, &["log", "-1", "--format=%s %D"]))
}

/// `d/x` and `d/e/y` are tracked on `main`. On `file` a file `d` is in their place, on `gone`
/// there is no `d`.
fn repository(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    write(dir, "a", "a\n");
    write(dir, "d/x", "x\n");
    write(dir, "d/e/y", "y\n");
    commit(dir, "one");
    for side in ["file", "gone"] {
        git(dir, &["checkout", "-qb", side, "main"]);
        git(dir, &["rm", "-rq", "d"]);
        if side == "file" {
            write(dir, "d", "file\n");
        }
        write(dir, "side", "side\n");
        commit(dir, side);
    }
    git(dir, &["checkout", "-qb", "other", "main"]);
    write(dir, "other", "other\n");
    commit(dir, "other");
    git(dir, &["checkout", "-q", "main"]);
}

/// Run `args` started in `start` with git and with arks. Both have to end in the same state.
fn same(start: &str, args: &[&str], prepare: impl Fn(&Path)) -> (Option<i32>, Vec<String>) {
    let [stock, ours] = ["git", ARKS].map(|program| {
        let temp = TempDir::new().unwrap();
        repository(temp.path());
        prepare(temp.path());
        let (code, _) = run(program, &temp.path().join(start), args);
        // 128 with git 2.43.0 and 1 with 2.56.1.
        let code = match code {
            Some(128) if args.contains(&"--apply") => Some(1),
            code => code,
        };
        (code, state(temp.path()))
    });
    assert_eq!(stock, ours, "{args:?} started in {start}");
    (ours.0, ours.1.0)
}

fn edit(dir: &Path) {
    write(dir, "d/x", "edit\n");
}

const FORCED: [&[&str]; 5] = [
    &["reset", "-q", "--hard", "file"],
    &["checkout", "-q", "-f", "file"],
    &["switch", "-q", "--discard-changes", "file"],
    &["reset", "-q", "--merge", "file"],
    &["reset", "-q", "--keep", "file"],
];

const CLEAN: [&[&str]; 10] = [
    &["checkout", "-q", "file"],
    &["switch", "-q", "file"],
    &["merge", "-q", "file"],
    &["merge", "-q", "--no-ff", "-m", "m", "file"],
    &["merge", "-q", "--squash", "file"],
    &["cherry-pick", "file"],
    &["cherry-pick", "-n", "file"],
    &["rebase", "-q", "file"],
    &["rebase", "-q", "--apply", "file"],
    &["rebase", "-q", "file", "other"],
];

/// The same command for the branch without `d`.
fn to_gone(args: &[&'static str]) -> Vec<&'static str> {
    let gone = |arg: &&'static str| if *arg == "file" { "gone" } else { *arg };
    args.iter().map(gone).collect()
}

#[test]
fn an_edit_below_the_start_directory_stays() {
    for args in FORCED {
        let (code, files) = same("d", args, edit);
        assert_eq!(code, Some(128), "{args:?}");
        assert!(files.contains(&"d/x=edit\n".to_owned()), "{args:?}");
    }
}

#[test]
fn a_file_does_not_replace_the_start_directory() {
    for args in FORCED.iter().chain(&CLEAN) {
        let (code, files) = same("d", args, |_| {});
        assert_ne!(code, Some(0), "{args:?}");
        assert!(files.contains(&"d/e/y=y\n".to_owned()), "{args:?}");
    }
}

/// The start directory is below the place of the file.
#[test]
#[cfg_attr(windows, ignore = "a directory in use cannot be removed there")]
fn a_start_directory_two_levels_below() {
    // Not `--keep`: from the top too it is refused for a directory that becomes a file.
    for args in FORCED.iter().filter(|args| args[2] != "--keep") {
        same("d/e", args, |_| {});
    }
}

#[test]
fn an_empty_start_directory_stays() {
    for start in ["d", "d/e"] {
        for args in FORCED.iter().chain(&CLEAN) {
            let args = to_gone(args);
            let (code, files) = same(start, &args, |_| {});
            assert_eq!(code, Some(0), "{args:?} in {start}");
            assert!(files.contains(&format!("{start}/")), "{args:?} in {start}");
        }
        for args in [&["rm", "-rq", "."][..], &["rm", "-rqf", "."]] {
            let (_, files) = same(start, args, |_| {});
            assert!(files.contains(&format!("{start}/")), "{args:?} in {start}");
        }
    }
}

#[test]
fn nothing_empty_stays_from_the_top() {
    for args in FORCED.iter().chain(&CLEAN) {
        let args = to_gone(args);
        let (code, files) = same(".", &args, |_| {});
        assert_eq!(code, Some(0), "{args:?}");
        assert!(!files.contains(&"d/".to_owned()), "{args:?}: {files:?}");
    }
}

/// The start directory holds nothing but an ignored file, which gives way everywhere else.
#[test]
fn an_ignored_file_in_the_start_directory_stays() {
    let ignored = |dir: &Path| {
        git(dir, &["checkout", "-q", "gone"]);
        write(dir, ".git/info/exclude", "in\n");
        write(dir, "d/in", "mine\n");
    };
    for args in FORCED.iter().chain(&CLEAN) {
        if args.contains(&"other") || args.contains(&"--apply") {
            continue;
        }
        let (code, files) = same("d", args, ignored);
        assert_ne!(code, Some(0), "{args:?}");
        assert!(files.contains(&"d/in=mine\n".to_owned()), "{args:?}");
    }
}

/// `stash` saves the change and gives up the directory.
#[test]
#[cfg_attr(windows, ignore = "a directory in use cannot be removed there")]
fn stash_does_not_keep_the_start_directory() {
    let staged = |branch: &'static str| {
        move |dir: &Path| {
            git(dir, &["checkout", "-q", branch]);
            if branch == "file" {
                git(dir, &["rm", "-q", "d"]);
            }
            write(dir, "d/new", "new\n");
            git(dir, &["add", "d/new"]);
        }
    };
    for args in [&["stash"][..], &["stash", "push", "-u"], &["stash", "-u"]] {
        let (code, files) = same("d", args, staged("gone"));
        assert_eq!(code, Some(0), "{args:?}");
        assert!(!files.contains(&"d/".to_owned()), "{args:?}");
        let (code, files) = same("d", args, staged("file"));
        assert_eq!(code, Some(0), "{args:?}");
        assert!(files.contains(&"d=file\n".to_owned()), "{args:?}");
    }
}

/// `d/x` goes, and a file `d` comes.
const FILE_FOR_D: &str = "\
diff --git a/d/x b/d/x
deleted file mode 100644
--- a/d/x
+++ /dev/null
@@ -1 +0,0 @@
-x
diff --git a/d b/d
new file mode 100644
--- /dev/null
+++ b/d
@@ -0,0 +1 @@
+file
";

/// A patch that has a file in the place of the start directory, or of one above it. git leaves out
/// what is not below the start directory: nothing of this patch in `d/e`, and the new file in `d`.
/// arks does not do that yet and refuses the patch.
#[test]
fn apply_changes_nothing_where_the_start_directory_is_in_the_way() {
    for start in ["d/e", "d"] {
        for option in [None, Some("--index"), Some("--3way"), Some("--reject")] {
            let beside = TempDir::new().unwrap();
            write(beside.path(), "p", FILE_FOR_D);
            let patch = beside.path().join("p").display().to_string();
            let [stock, ours] = ["git", ARKS].map(|program| {
                let temp = TempDir::new().unwrap();
                repository(temp.path());
                let before = state(temp.path());
                let mut args = vec!["apply"];
                args.extend(option);
                args.push(&patch);
                let (code, _) = run(program, &temp.path().join(start), &args);
                (code, before == state(temp.path()))
            });
            let what = format!("apply {option:?} started in {start}");
            assert_eq!(stock, (Some(0), start == "d/e"), "{what}");
            assert_eq!(ours, (Some(128), true), "{what}");
        }
    }
}
