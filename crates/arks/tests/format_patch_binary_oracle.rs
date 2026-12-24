//! `format-patch` writes the binary contents of a binary file: the full blob
//! ids on the `index` line and a `GIT binary patch` section, so that the
//! patch applies with `git am` (issue #972).
//!
//! Primary: <https://git-scm.com/docs/git-format-patch> (`--no-binary`),
//! <https://git-scm.com/docs/git-diff> (`--binary`, `--full-index`).
//!
//! Stock git is the oracle only: it builds the fixture, writes the reference
//! patch and applies the arks patch. The test is skipped when `git` is not on
//! PATH.

use std::path::Path;
use std::process::Command;

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run(dir: &Path, prog: &str, args: &[&str]) -> (i32, Vec<u8>, String) {
    let out = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("GIT_PAGER", "cat")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn");
    (
        out.status.code().unwrap_or(-1),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, out, err) = run(dir, "git", args);
    assert_eq!(code, 0, "git {args:?}: {err}");
    String::from_utf8_lossy(&out).into_owned()
}

fn commit(dir: &Path, paths: &[&str], message: &str) {
    let mut add = vec!["add", "--"];
    add.extend_from_slice(paths);
    git(dir, &add);
    git(dir, &["commit", "-q", "-m", message]);
}

/// One commit per shape: added, modified, mixed text + binary, deleted.
fn fixture(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main", "."]);
    git(dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    commit(dir, &["a.txt"], "init");
    std::fs::write(dir.join("blob.dat"), b"bin\0ary\n").unwrap();
    commit(dir, &["blob.dat"], "add-bin");
    std::fs::write(dir.join("blob.dat"), b"bin\0ary\nmore\0bytes\n").unwrap();
    commit(dir, &["blob.dat"], "mod-bin");
    std::fs::write(dir.join("a.txt"), "a\nb\n").unwrap();
    std::fs::write(dir.join("two.bin"), b"\0\x01\x02\x03mixed\n").unwrap();
    commit(dir, &["a.txt", "two.bin"], "mixed");
    git(dir, &["rm", "-q", "blob.dat"]);
    git(dir, &["commit", "-q", "-m", "del-bin"]);
}

/// The diff of a mail: from the first `diff --git` up to the signature.
fn diff_part(mail: &[u8]) -> String {
    let text = String::from_utf8_lossy(mail);
    let start = text.find("diff --git ").expect("a diff in the patch");
    let end = text[start..]
        .find("\n-- \n")
        .map_or(text.len(), |i| start + i + 1);
    text[start..end].to_string()
}

/// The diff with the base85 data lines of each binary hunk dropped, so the
/// comparison does not depend on the deflate stream of the oracle's zlib.
fn skeleton(diff: &str) -> String {
    let mut out = String::new();
    let mut in_data = false;
    for line in diff.lines() {
        if in_data {
            if !line.is_empty() {
                continue;
            }
            in_data = false;
        } else if line.starts_with("literal ") || line.starts_with("delta ") {
            in_data = true;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[test]
fn format_patch_writes_the_binary_section_and_git_am_applies_it() {
    if !git_available() {
        eprintln!("skip: git is not on PATH");
        return;
    }
    let arks = env!("CARGO_BIN_EXE_arks");
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("ws");
    std::fs::create_dir(&dir).unwrap();
    fixture(&dir);

    // main~3 = add-bin, main~2 = mod-bin, main~1 = mixed, main = del-bin.
    for (rev, name) in [
        ("main~3", "add-bin"),
        ("main~2", "mod-bin"),
        ("main~1", "mixed"),
        ("main", "del-bin"),
    ] {
        let (gc, expected, gerr) = run(&dir, "git", &["format-patch", "-1", "--stdout", rev]);
        assert_eq!(gc, 0, "{name}: git format-patch: {gerr}");
        let (ac, actual, aerr) = run(&dir, arks, &["format-patch", "-1", "--stdout", rev]);
        assert_eq!(ac, 0, "{name}: arks format-patch: {aerr}");
        let (want, got) = (diff_part(&expected), diff_part(&actual));
        assert!(
            got.contains("\nGIT binary patch\nliteral "),
            "{name}: no binary section:\n{got}"
        );
        // Each fixture blob is far too small for a delta to win, so the
        // oracle writes literals too and the two layouts are the same.
        assert_eq!(skeleton(&got), skeleton(&want), "{name}: diff layout");

        // Stock git applies the arks patch on the parent and gets the tree.
        let patch = tmp.path().join(format!("{name}.patch"));
        std::fs::write(&patch, &actual).unwrap();
        git(&dir, &["checkout", "-q", "--detach", &format!("{rev}~1")]);
        let (code, _, err) = run(&dir, "git", &["am", "-q", patch.to_str().unwrap()]);
        assert_eq!(code, 0, "{name}: git am: {err}");
        assert_eq!(
            git(&dir, &["rev-parse", "HEAD^{tree}"]),
            git(&dir, &["rev-parse", &format!("{rev}^{{tree}}")]),
            "{name}: tree after git am"
        );
        git(&dir, &["checkout", "-q", "main"]);
    }
}

#[test]
fn format_patch_no_binary_writes_the_notice_like_git() {
    if !git_available() {
        eprintln!("skip: git is not on PATH");
        return;
    }
    let arks = env!("CARGO_BIN_EXE_arks");
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("ws");
    std::fs::create_dir(&dir).unwrap();
    fixture(&dir);

    let args = ["format-patch", "-1", "--stdout", "--no-binary", "main~1"];
    let (gc, expected, gerr) = run(&dir, "git", &args);
    assert_eq!(gc, 0, "git format-patch --no-binary: {gerr}");
    let (ac, actual, aerr) = run(&dir, arks, &args);
    assert_eq!(ac, 0, "arks format-patch --no-binary: {aerr}");
    let got = diff_part(&actual);
    assert!(got.contains("Binary files /dev/null and b/two.bin differ"));
    assert!(!got.contains("GIT binary patch"));
    assert_eq!(got, diff_part(&expected));
}
