//! What `apply --reject` and `am --reject` write into a `.rej` file (#1587), compared with git.
//! Cite: <https://git-scm.com/docs/git-apply> (`--reject`).

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const HEADER: &str = "diff --git a/f b/f\n--- a/f\n+++ b/f\n";
const NONE: &str = "\\ No newline at end of file\n";

fn run(program: &str, dir: &Path, args: &[&str]) -> Option<i32> {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .output()
        .unwrap();
    out.status.code()
}

/// The exit code, `f` and `<reject>` after `args` with `patch` as `../p`.
fn result(
    program: &str,
    patch: &[u8],
    args: &[&str],
    reject: &str,
) -> (Option<i32>, String, Vec<u8>) {
    let outer = TempDir::new().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir(&dir).unwrap();
    assert_eq!(run("git", &dir, &["init", "-q"]), Some(0));
    assert_eq!(
        run("git", &dir, &["config", "core.autocrlf", "false"]),
        Some(0)
    );
    fs::write(dir.join("f"), "a\nb\nc\nd\ne\nf\ng\nh\n").unwrap();
    assert_eq!(run("git", &dir, &["add", "f"]), Some(0));
    assert_eq!(run("git", &dir, &["commit", "-qm", "f"]), Some(0));
    fs::write(outer.path().join("p"), patch).unwrap();
    let code = run(program, &dir, args);
    let text = fs::read_to_string(dir.join("f")).unwrap_or_default();
    (code, text, fs::read(dir.join(reject)).unwrap_or_default())
}

/// What both write for `patch` into `reject`.
fn both(patch: &[u8], args: &[&str], reject: &str) -> Vec<u8> {
    let as_git = result("git", patch, args, reject);
    let ours = result(env!("CARGO_BIN_EXE_arks"), patch, args, reject);
    assert_eq!(ours, as_git, "{args:?}\n{}", patch.escape_ascii());
    as_git.2
}

#[test]
fn a_rejected_hunk_stands_there_as_in_the_patch() {
    let two = "@@ -11,2 +11,3 @@ one\n b\n+B\n c\n@@ -24,3 +25,3 @@ two\n d\n-x\n+y\n f\n";
    let hunks = [
        "@@ -1 +1 @@\n-x\n+y\n".to_owned(),
        "@@ -1,1 +1,1 @@\n-x\n+y\n".to_owned(),
        "@@ -2,2 +2,2 @@ int main(void)\n q\n-x\n+y\n".to_owned(),
        "@@ -1,2 +1,2 @@no space\n a\n-x\n+y\n".to_owned(),
        "@@ -001,02 +001,02 @@\tt\n a\n-x\n+y\n".to_owned(),
        format!("@@ -8 +8 @@\n-x\n{NONE}+y\n"),
        format!("@@ -8 +8 @@ s\n-x\n+y\n{NONE}"),
        "@@ -8 +8 @@ s\n-x\n+y\n\\ No newline at end of file".to_owned(),
        "@@ -8 +8 @@\n-x\n+y\n\\ Kein Zeilenumbruch am Ende\n".to_owned(),
        "@@ -1,2 +1 @@ s\n-x\n-z\n+y\n@@ -7,0 +7,2 @@ two\n+k\n+l\n".to_owned(),
        "@@ -1,2 +1,2 @@ s\r\n a\r\n-x\r\n+y\r\n".to_owned(),
        "@@ -1,3 +1,3 @@\n a\n\n-x\n+y\n".to_owned(),
        two.to_owned(),
    ];
    for hunk in &hunks {
        let patch = format!("{HEADER}{hunk}");
        for options in [&["--reject"][..], &["--reject", "-R"]] {
            let args = [&["apply"][..], options, &["../p"]].concat();
            both(patch.as_bytes(), &args, "f.rej");
        }
    }
    let patch = format!("{HEADER}{two}");
    let text = both(patch.as_bytes(), &["apply", "--reject", "../p"], "f.rej");
    let head = "diff a/f b/f\t(rejected hunks)\n@@ -24,3 +25,3 @@ two\n";
    assert!(text.starts_with(head.as_bytes()), "{}", text.escape_ascii());
}

#[test]
fn options_that_change_a_hunk_do_not_change_the_reject() {
    let wrong_counts = "@@ -1,9 +1,9 @@ s\n a\n-x\n+y\n+z\n c\n@@ -7,7 +7 @@ t\n g\n-q\n";
    let wrong_counts = format!("{HEADER}{wrong_counts}");
    for args in [
        &["apply", "--recount", "--reject", "../p"][..],
        &["apply", "--recount", "-R", "--reject", "../p"],
    ] {
        let text = both(wrong_counts.as_bytes(), args, "f.rej");
        assert!(text.windows(9).any(|w| w == b"-1,9 +1,9"), "{args:?}");
    }
    let blanks = format!("{HEADER}@@ -1,3 +1,3 @@ s\n a\n-x\n+y  \n c\n");
    let args = ["apply", "--whitespace=fix", "--reject", "../p"];
    both(blanks.as_bytes(), &args, "f.rej");
    let args = ["apply", "--no-add", "--reject", "../p"];
    both(blanks.as_bytes(), &args, "f.rej");
    let no_text = [
        HEADER.as_bytes(),
        b"@@ -1,2 +1,2 @@ \xffx\n a\n-x\xfe\n+y\n",
    ]
    .concat();
    both(&no_text, &["apply", "--reject", "../p"], "f.rej");
}

#[test]
fn a_rejected_hunk_of_a_renamed_file_names_the_new_one() {
    let patch = "diff --git a/f b/n\nsimilarity index 50%\nrename from f\nrename to n\n\
                 --- a/f\n+++ b/n\n@@ -1,2 +1,2 @@ s\n a\n-x\n+y\n";
    // Git removes `f` as well, arks does not yet.
    let [text, ours] = ["git", env!("CARGO_BIN_EXE_arks")]
        .map(|program| {
            result(
                program,
                patch.as_bytes(),
                &["apply", "--reject", "../p"],
                "n.rej",
            )
        })
        .map(|(code, _, text)| {
            assert_eq!(code, Some(1));
            text
        });
    assert_eq!(ours, text);
    assert!(text.starts_with(b"diff a/n b/n\t(rejected hunks)\n@@ -1,2 +1,2 @@ s\n"));
}

#[test]
fn am_writes_the_same_reject() {
    let mail = format!(
        "From 1234567890123456789012345678901234567890 Mon Sep 17 00:00:00 2001\n\
         From: A <a@example.com>\nDate: Thu, 1 Jan 2026 10:00:00 +0000\nSubject: s\n\n---\n\
         {HEADER}@@ -4,3 +4,3 @@ two\n d\n-x\n+y\n f\n@@ -8 +8 @@\n-q\n+y\n{NONE}-- \n2.43.0\n"
    );
    let text = both(mail.as_bytes(), &["am", "-q", "--reject", "../p"], "f.rej");
    assert!(text.ends_with(format!("@@ -8 +8 @@\n-q\n+y\n{NONE}").as_bytes()));
}
