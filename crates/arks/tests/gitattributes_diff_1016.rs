//! End-to-end CLI tests for the `diff` attribute in the classic verbs
//! (#1016): `binary` / `-diff` / `diff` / `diff.<name>.binary` decide
//! whether a path is shown as text, and `diff.<name>.textconv` converts both
//! sides for the patch of the porcelain commands.
//!
//! Git behaviour: gitattributes(5)
//! <https://git-scm.com/docs/gitattributes#_generating_diff_text>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Attr Tester")
        .env("GIT_AUTHOR_EMAIL", "attr@example.com")
        .env("GIT_COMMITTER_NAME", "Attr Tester")
        .env("GIT_COMMITTER_EMAIL", "attr@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_EDITOR")
        .env_remove("EDITOR")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// `a` (20 numbered lines) and `d/t.txt` (`hello`) committed, with
/// `attributes` written (uncommitted) as `.gitattributes`.
fn repo(attributes: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    let a: String = (1..=20).map(|n| format!("{n}\n")).collect();
    fs::write(root.join("a"), a).unwrap();
    fs::write(root.join("d/t.txt"), "hello\n").unwrap();
    out(&root, &["add", "a", "d/t.txt"]);
    out(&root, &["commit", "-qm", "init"]);
    fs::write(root.join(".gitattributes"), attributes).unwrap();
    (dir, root)
}

fn append(root: &Path, path: &str, text: &str) {
    let mut s = fs::read_to_string(root.join(path)).unwrap();
    s.push_str(text);
    fs::write(root.join(path), s).unwrap();
}

#[test]
fn binary_attribute_hides_the_text_diff() {
    for attributes in ["a binary\n", "a -diff\n"] {
        let (_dir, root) = repo(attributes);
        append(&root, "a", "x\n");
        let patch = out(&root, &["diff", "--", "a"]);
        assert!(
            patch.ends_with("Binary files a/a and b/a differ\n"),
            "{attributes}: {patch}"
        );
        assert_eq!(
            out(&root, &["diff", "--stat", "--", "a"]),
            " a | Bin 51 -> 53 bytes\n 1 file changed, 0 insertions(+), 0 deletions(-)\n",
            "{attributes}"
        );
        assert_eq!(
            out(&root, &["diff", "--numstat", "--", "a"]),
            "-\t-\ta\n",
            "{attributes}"
        );
        // `-a` still shows the text.
        assert!(
            out(&root, &["diff", "-a", "--", "a"]).ends_with(" 20\n+x\n"),
            "{attributes}"
        );
    }

    // A named driver marked binary in the configuration.
    let (_dir, root) = repo("a diff=bin\n");
    out(&root, &["config", "diff.bin.binary", "true"]);
    append(&root, "a", "x\n");
    assert!(out(&root, &["diff", "--stat", "--", "a"]).starts_with(" a | Bin 51 -> 53 bytes\n"));
}

#[test]
fn driver_that_is_not_binary_forces_text_for_content_with_nul() {
    let (_dir, root) = repo("b diff=words\n");
    fs::write(root.join("b"), b"x\0y\n").unwrap();
    out(&root, &["add", "b"]);
    out(&root, &["commit", "-qm", "b"]);
    fs::write(root.join("b"), b"x\0z\n").unwrap();
    let stat = |root: &Path| out(root, &["diff", "--numstat", "--", "b"]);
    // A driver without a setting leaves it to the content.
    assert_eq!(stat(&root), "-\t-\tb\n");
    out(&root, &["config", "diff.words.binary", "false"]);
    assert_eq!(stat(&root), "1\t1\tb\n");
    out(&root, &["config", "diff.words.binary", "true"]);
    assert_eq!(stat(&root), "-\t-\tb\n");
}

#[test]
fn diff_attribute_forces_text_for_content_with_nul() {
    let (_dir, root) = repo("b diff\n");
    fs::write(root.join("b"), b"x\0y\n").unwrap();
    out(&root, &["add", "b"]);
    out(&root, &["commit", "-qm", "b"]);
    fs::write(root.join("b"), b"x\0z\n").unwrap();
    let patch = arks(&root, &["diff", "--", "b"]).stdout;
    assert!(
        patch.ends_with(b"@@ -1 +1 @@\n-x\0y\n+x\0z\n"),
        "{}",
        String::from_utf8_lossy(&patch)
    );
}

#[test]
fn textconv_converts_the_patch_of_porcelain_commands() {
    let (_dir, root) = repo("*.txt diff=up\n");
    out(&root, &["config", "diff.up.textconv", "tr a-z A-Z <"]);
    append(&root, "d/t.txt", "more\n");

    assert!(out(&root, &["diff", "--", "d/t.txt"]).ends_with("@@ -1 +1,2 @@\n HELLO\n+MORE\n"));
    // `--no-textconv`, the diffstat and plumbing show the stored content.
    assert!(
        out(&root, &["diff", "--no-textconv", "--", "d/t.txt"])
            .ends_with("@@ -1 +1,2 @@\n hello\n+more\n")
    );
    assert!(out(&root, &["diff", "--stat", "--", "d/t.txt"]).starts_with(" d/t.txt | 1 +\n"));
    assert!(
        out(&root, &["diff-files", "-p", "--", "d/t.txt"])
            .ends_with("@@ -1 +1,2 @@\n hello\n+more\n")
    );
    assert!(
        out(&root, &["diff-files", "-p", "--textconv", "--", "d/t.txt"])
            .ends_with("@@ -1 +1,2 @@\n HELLO\n+MORE\n")
    );

    out(&root, &["add", ".gitattributes", "d/t.txt"]);
    out(&root, &["commit", "-qm", "more"]);
    assert!(
        out(&root, &["show", "--format=", "HEAD", "--", "d/t.txt"])
            .ends_with("@@ -1 +1,2 @@\n HELLO\n+MORE\n")
    );
    assert!(
        out(&root, &["log", "-1", "-p", "--format=", "--", "d/t.txt"])
            .ends_with("@@ -1 +1,2 @@\n HELLO\n+MORE\n")
    );
    // A patch meant to be applied never carries converted text.
    let mail = out(&root, &["format-patch", "-1", "--stdout", "--", "d/t.txt"]);
    assert!(mail.contains("\n hello\n+more\n"), "{mail}");
    assert!(!mail.contains("+MORE"), "{mail}");

    // `stash show` converts only when it is asked to.
    append(&root, "d/t.txt", "new\n");
    out(&root, &["stash", "-q"]);
    let stored = out(&root, &["stash", "show", "-p"]);
    assert!(stored.ends_with(" hello\n more\n+new\n"), "{stored}");
    let converted = out(&root, &["stash", "show", "-p", "--textconv"]);
    assert!(converted.ends_with(" HELLO\n MORE\n+NEW\n"), "{converted}");
}

/// The program can choose by the extension: the last part of the name that it gets is the last
/// part of the path.
#[test]
fn textconv_gets_the_name_of_the_file() {
    let (_dir, root) = repo("*.txt diff=named\n");
    out(
        &root,
        &[
            "config",
            "diff.named.textconv",
            "f() { echo \"${1##*/}\"; cat \"$1\"; }; f",
        ],
    );
    let names = ["two words.txt", "-n.txt", "it's $HOME.txt", "t.txt"];
    for name in names {
        fs::write(root.join("d").join(name), "hello\n").unwrap();
    }
    out(&root, &["add", "d"]);
    out(&root, &["commit", "-qm", "names"]);
    for name in names {
        let path = format!("d/{name}");
        append(&root, &path, "more\n");
        let hunk = format!("@@ -1,2 +1,3 @@\n {name}\n hello\n+more\n");
        let shown = out(&root, &["diff", "--", &path]);
        assert!(shown.ends_with(&hunk), "{shown}");
    }
    out(&root, &["commit", "-qam", "more"]);
    let shown = out(
        &root,
        &["show", "--format=", "HEAD", "--", "d/two words.txt"],
    );
    assert!(
        shown.ends_with(" two words.txt\n hello\n+more\n"),
        "{shown}"
    );
}

/// Each side of a rename has the name and the driver of its own path.
#[test]
fn a_rename_has_the_driver_of_each_side() {
    let (_dir, root) = repo("*.x diff=t\n*.y diff=t\n*.z diff=u\n*.bin -diff\n");
    for name in ["t", "u"] {
        let program = format!("f() {{ echo \"{name} ${{1##*/}}\"; tail -n 1 \"$1\"; }}; f");
        out(
            &root,
            &["config", &format!("diff.{name}.textconv"), &program],
        );
    }
    let renames = [
        ("a.x", "a.y"),
        ("b.x", "b.z"),
        ("c.x", "c.none"),
        ("d.none", "d.x"),
        ("e.x", "e.bin"),
        ("f.none", "f.bin"),
    ];
    let lines = |from: usize| -> String { (from..from + 20).map(|n| format!("{n}\n")).collect() };
    for (n, (old, _)) in renames.iter().enumerate() {
        fs::write(root.join(old), lines((n + 1) * 100)).unwrap();
    }
    out(&root, &["add", "."]);
    out(&root, &["commit", "-qm", "old names"]);
    for (old, new) in renames {
        out(&root, &["mv", old, new]);
        append(&root, new, "more\n");
    }
    out(&root, &["commit", "-qam", "new names"]);

    let patch = |args: &[&str], new: &str| {
        let all = out(&root, args);
        let of_file = all.split("diff --git ").find(|part| {
            let first = part.lines().next().unwrap_or("");
            first.split([' ', '/']).any(|word| word == new)
        });
        of_file.expect(new).to_string()
    };
    let shown = |new: &str| patch(&["show", "-M", "--format=", "HEAD"], new);
    assert!(
        shown("a.y").ends_with("\n-t a.x\n-119\n+t a.y\n+more\n"),
        "{}",
        shown("a.y")
    );
    assert!(
        shown("b.z").ends_with("\n-t b.x\n-219\n+u b.z\n+more\n"),
        "{}",
        shown("b.z")
    );
    let one_side = shown("c.none");
    assert!(one_side.contains("\n-t c.x\n+300\n"), "{one_side}");
    assert!(one_side.ends_with("\n 319\n+more\n"), "{one_side}");
    let one_side = shown("d.x");
    assert!(one_side.contains("\n-400\n"), "{one_side}");
    assert!(one_side.ends_with("\n-419\n+t d.x\n+more\n"), "{one_side}");
    // A side that is binary by its own path makes the pair binary, in both directions.
    for new in ["e.bin", "f.bin"] {
        assert!(shown(new).contains("\nBinary files "), "{}", shown(new));
        let back = patch(&["diff", "-M", "-R", "HEAD^"], new);
        assert!(back.contains("\nBinary files "), "{back}");
    }
}

/// The text of a symbolic link is the name that it holds; no program converts it.
#[cfg(unix)]
#[test]
fn textconv_leaves_a_symbolic_link_as_it_is() {
    let (_dir, root) = repo("*.txt diff=up\n");
    out(&root, &["config", "diff.up.textconv", "tr a-z A-Z <"]);
    std::os::unix::fs::symlink("one", root.join("l.txt")).unwrap();
    out(&root, &["add", "l.txt"]);
    let shown = out(&root, &["diff", "--cached", "--", "l.txt"]);
    assert!(
        shown.ends_with("\n+one\n\\ No newline at end of file\n"),
        "{shown}"
    );
}

#[test]
fn failing_textconv_is_an_error() {
    let (_dir, root) = repo("*.txt diff=bad\n");
    out(&root, &["config", "diff.bad.textconv", "exit 3; cat"]);
    append(&root, "d/t.txt", "more\n");
    let diff = arks(&root, &["diff", "--", "d/t.txt"]);
    assert_eq!(diff.status.code(), Some(128));
    assert!(
        String::from_utf8_lossy(&diff.stderr).contains("unable to read files to diff"),
        "{}",
        String::from_utf8_lossy(&diff.stderr)
    );
    // No temporary file is left in the git directory.
    let left: Vec<String> = fs::read_dir(root.join(".git"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("arks-textconv"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}
