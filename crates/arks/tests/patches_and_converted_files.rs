//! Commands that work with patches, on files whose line ends a checkout converts, and commands
//! that leave a file alone when the index knows it as unchanged. Compared with git.
//!
//! Cite: <https://git-scm.com/docs/gitattributes> (`eol`), <https://git-scm.com/docs/git-config>
//! (`core.autocrlf`, `core.trustCtime`), <https://git-scm.com/docs/git-apply> (`--index`).

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
const CHANGE: &str = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -3,3 +3,3 @@\n 3\n-4\n+four\n 5\n";
const NEW: &str = "diff --git a/n b/n\nnew file mode 100644\n--- /dev/null\n+++ b/n\n@@ -0,0 +1,2 @@\n+one\n+two\n";
const GONE: &str = "diff --git a/g b/g\ndeleted file mode 100644\n--- a/g\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-1\n-2\n";

fn run(program: &str, dir: &Path, args: &[&str], input: &str) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let mut child = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that asks nothing has ended before it reads this.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code(), text)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    let out = command
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Give `name` a time that is older than the index.
fn make_old(dir: &Path, name: &str, seconds: u64) {
    let file = File::options().write(true).open(dir.join(name)).unwrap();
    let time = UNIX_EPOCH + Duration::from_secs(seconds);
    file.set_modified(time).unwrap();
}

/// A repository with `f` and `g`, checked out with the settings and the attributes.
fn repository(dir: &Path, settings: &[(&str, &str)], attributes: &str) {
    git(dir, &["init", "-q", "-b", "main"]);
    fs::write(dir.join("f"), LINES).unwrap();
    fs::write(dir.join("g"), "1\n2\n").unwrap();
    fs::write(dir.join(".gitattributes"), attributes).unwrap();
    git(dir, &["add", "f", "g", ".gitattributes"]);
    assert_eq!(run("git", dir, &["commit", "-qm", "base"], "").0, Some(0));
    for (name, value) in settings {
        git(dir, &["config", name, value]);
    }
    for name in ["f", "g"] {
        fs::remove_file(dir.join(name)).unwrap();
    }
    git(dir, &["checkout", "-q", "--", "f", "g"]);
    for name in ["f", "g"] {
        make_old(dir, name, 1_600_000_000);
    }
    git(dir, &["update-index", "-q", "--refresh"]);
}

/// The files, the index, what `status` says, and the commit of the last stash.
fn state(dir: &Path) -> Vec<String> {
    let files = ["f", "g", "n"].map(|name| match fs::read(dir.join(name)) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => "none".to_string(),
    });
    let mut all = files.to_vec();
    all.push(git(dir, &["ls-files", "-s"]));
    all.push(git(dir, &["status", "--porcelain", "-uno"]));
    all.push(git(
        dir,
        &["for-each-ref", "--format=%(tree)", "refs/stash"],
    ));
    all
}

fn has_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

type Edit = fn(&Path);

/// Run `args` with both programs, each in a repository of its own, and compare what they leave.
fn compare(
    settings: &[(&str, &str)],
    attributes: &str,
    edit: (&str, Edit),
    args: &[&str],
    input: &str,
) -> Option<String> {
    let [expected, got] = ["git", ARKS].map(|program| {
        let outer = tempfile::tempdir().unwrap();
        let dir = outer.path();
        repository(dir, settings, attributes);
        edit.1(dir);
        let (code, text) = run(program, dir, args, input);
        let words = [
            "does not match index",
            "does not exist in index",
            "does not apply",
        ];
        let said = words.map(|words| text.contains(words));
        (code, said, state(dir))
    });
    let name = format!("{settings:?} {attributes:?}, {}, {args:?}", edit.0);
    (got != expected).then(|| format!("{name}\n   git {expected:?}\n  arks {got:?}"))
}

/// Replace the text of a line and keep its end.
fn replace(dir: &Path, old: &str, new: &str) {
    let text = fs::read_to_string(dir.join("f")).unwrap();
    let changed = text.replacen(old, new, 1);
    assert_ne!(text, changed);
    fs::write(dir.join("f"), changed).unwrap();
}

const EDITS: [(&str, Edit); 4] = [
    ("no edit", |_| ()),
    ("another time", |dir| make_old(dir, "f", 1_500_000_000)),
    ("an edit", |dir| replace(dir, "9", "nine")),
    ("two edits", |dir| {
        replace(dir, "1", "one");
        replace(dir, "9", "nine");
    }),
];

type Setup = (&'static [(&'static str, &'static str)], &'static str);

const SETUPS: [Setup; 4] = [
    (&[], ""),
    (&[("core.autocrlf", "true")], ""),
    (&[("core.autocrlf", "input")], ""),
    (&[], "f text eol=crlf\nn text eol=crlf\n"),
];

#[test]
fn a_patch_is_applied_to_the_file_as_it_is_stored() {
    if !has_git() {
        return;
    }
    let crlf = CHANGE.replace("3\n-4\n+four\n 5\n", "3\r\n-4\r\n+four\r\n 5\r\n");
    let patches = [
        ("change", CHANGE),
        ("change with CRLF", crlf.as_str()),
        ("new file", NEW),
        ("file goes", GONE),
    ];
    let mut wrong = Vec::new();
    for (settings, attributes) in SETUPS {
        for edit in EDITS {
            for (name, patch) in patches {
                for args in [&["apply"][..], &["apply", "--index"], &["apply", "--check"]] {
                    let found = compare(settings, attributes, edit, args, patch);
                    wrong.extend(found.map(|found| format!("{name}: {found}")));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn hunks_are_chosen_from_the_file_as_it_is_stored() {
    if !has_git() {
        return;
    }
    let mut wrong = Vec::new();
    for (settings, attributes) in SETUPS {
        for edit in EDITS {
            for args in [
                &["add", "-p"][..],
                &["checkout", "-p"],
                &["checkout", "-p", "HEAD"],
                &["restore", "-p"],
                &["stash", "push", "-p"],
            ] {
                wrong.extend(compare(settings, attributes, edit, args, "y\ny\ny\n"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// An edit of the same size and time. Without the change time git takes the file as unchanged,
/// and neither writes it nor refuses to.
#[test]
fn a_file_that_looks_unchanged_is_left_alone() {
    if !has_git() {
        return;
    }
    let hidden: (&str, Edit) = ("a hidden edit", |dir| {
        replace(dir, "9", "X");
        make_old(dir, "f", 1_600_000_000);
    });
    let mut wrong = Vec::new();
    for setting in [("core.trustCtime", "false"), ("core.checkStat", "minimal")] {
        for args in [
            &["reset", "-q", "--hard"][..],
            &["checkout", "-q", "--", "f"],
            &["checkout", "-q", "."],
            &["checkout", "-q", "HEAD", "--", "f"],
            &["restore", "f"],
            &["restore", "--staged", "--worktree", "f"],
            &["add", "-p"],
        ] {
            wrong.extend(compare(&[setting], "", hidden, args, "y\n"));
        }
        wrong.extend(compare(
            &[setting],
            "",
            hidden,
            &["apply", "--index"],
            CHANGE,
        ));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A stash with a change of `f` comes back over an edit that does not show.
#[test]
fn a_stash_comes_back_over_a_file_that_looks_unchanged() {
    if !has_git() {
        return;
    }
    let edit: (&str, Edit) = ("a stash and a hidden edit", |dir| {
        replace(dir, "4", "four");
        assert_eq!(run("git", dir, &["stash", "-q"], "").0, Some(0));
        make_old(dir, "f", 1_600_000_000);
        git(dir, &["update-index", "-q", "--refresh"]);
        replace(dir, "9", "X");
        make_old(dir, "f", 1_600_000_000);
    });
    let mut wrong = Vec::new();
    for setting in [("core.trustCtime", "false"), ("core.checkStat", "minimal")] {
        for args in [&["stash", "pop", "-q"][..], &["stash", "apply", "-q"]] {
            wrong.extend(compare(&[setting], "", edit, args, ""));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A patch for a file that another commit has too goes in after a `reset` to that commit.
#[test]
fn a_patch_goes_in_after_a_reset() {
    if !has_git() {
        return;
    }
    let [expected, got] = ["git", ARKS].map(|program| {
        let outer = tempfile::tempdir().unwrap();
        let dir = outer.path();
        repository(dir, &[], "");
        fs::write(dir.join("g"), "1\n2\n3\n").unwrap();
        git(dir, &["add", "g"]);
        assert_eq!(run("git", dir, &["commit", "-qm", "two"], "").0, Some(0));
        let reset = run(program, dir, &["reset", "-q", "HEAD~1"], "").0;
        let apply = run(program, dir, &["apply", "--index"], CHANGE);
        (reset, apply, state(dir))
    });
    assert_eq!(got, expected);
}

/// A file with `working-tree-encoding` stays as it is: `apply` cannot write its encoding yet.
#[test]
fn a_patch_does_not_change_the_encoding_of_a_file() {
    if !has_git() {
        return;
    }
    for args in [["apply", "--index"], ["apply", "--3way"]] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        repository(dir, &[("core.autocrlf", "false")], "");
        let attributes = "f working-tree-encoding=UTF-16LE\n";
        fs::write(dir.join(".gitattributes"), attributes).unwrap();
        fs::remove_file(dir.join("f")).unwrap();
        git(dir, &["checkout", "-q", "--", "f"]);
        make_old(dir, "f", 1_600_000_000);
        git(dir, &["update-index", "-q", "--refresh"]);
        let encoded: Vec<u8> = LINES.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(fs::read(dir.join("f")).unwrap(), encoded);
        let before = state(dir);
        let (code, text) = run(ARKS, dir, &args, CHANGE);
        assert_eq!(code, Some(1), "{args:?}: {text}");
        assert!(text.contains("f: does not match index"), "{args:?}: {text}");
        assert_eq!(fs::read(dir.join("f")).unwrap(), encoded, "{args:?}");
        assert_eq!(state(dir), before, "{args:?}");
    }
}
