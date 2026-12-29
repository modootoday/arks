//! The names in the header of a patch: `apply` and `am` with names in quotes.
//! Every expected value is what git 2.43.0 and 2.56.1 give for the same commands, but for the
//! copy: git applies it.
//!
//! Cite: <https://git-scm.com/docs/git-config> (`core.quotePath`),
//! <https://git-scm.com/docs/git-apply>

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// A file name that is not ASCII, and how a patch writes it.
const NAME: &str = "\u{65e5}.txt";
const QUOTED: &str = r"\346\227\245.txt";
const TEXT: &str = "1\n2\n3\n4\n5\n";

struct Out {
    code: i32,
    out: String,
    err: String,
}

fn arks(dir: &Path, args: &[&str], stdin: &str) -> Out {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A refused command may end before it has read everything.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let o = child.wait_with_output().unwrap();
    Out {
        code: o.status.code().unwrap(),
        out: String::from_utf8_lossy(&o.stdout).into_owned(),
        err: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

fn ok(dir: &Path, args: &[&str], stdin: &str) -> String {
    let o = arks(dir, args, stdin);
    assert_eq!(o.code, 0, "{args:?}: {}{}", o.out, o.err);
    o.out
}

fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    ok(d, &["init", "-q", "-b", "main"], "");
    ok(d, &["config", "core.autocrlf", "false"], "");
    for (name, text) in files {
        std::fs::write(d.join(name), text).unwrap();
    }
    ok(d, &["add", "-A"], "");
    ok(d, &["commit", "-q", "--allow-empty", "-m", "base"], "");
    t
}

fn read(dir: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(name)).ok()
}

/// Everything in the work tree.
fn files(dir: &Path) -> Vec<String> {
    let names = std::fs::read_dir(dir).unwrap();
    let names = names.map(|e| e.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names.filter(|name| name != ".git").collect();
    names.sort();
    names
}

fn change(old: &str, new: &str) -> String {
    format!("--- {old}\n+++ {new}\n@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n")
}

fn new_file(header: &str, name: &str) -> String {
    format!(
        "diff --git {header}\nnew file mode 100644\nindex 0000000..587be6b\n--- /dev/null\n\
         +++ {name}\n@@ -0,0 +1 @@\n+x\n"
    )
}

#[test]
fn a_change_of_every_kind() {
    let (a, b) = (format!("\"a/{QUOTED}\""), format!("\"b/{QUOTED}\""));
    let changed = TEXT.replace('2', "two");
    let t = repo(&[(NAME, TEXT)]);
    let d = t.path();
    let patch = format!("diff --git {a} {b}\n{}", change(&a, &b));
    for args in [&["apply"][..], &["apply", "--index"]] {
        // The step before may have written the file anew: `--index` stops at another time.
        ok(d, &["update-index", "-q", "--refresh"], "");
        ok(d, args, &patch);
        assert_eq!(read(d, NAME).as_deref(), Some(changed.as_str()));
        ok(d, &[args, &["-R"]].concat(), &patch);
        assert_eq!(read(d, NAME).as_deref(), Some(TEXT));
    }

    let moved = format!(
        "diff --git {a} b/plain\nsimilarity index 100%\nrename from \"{QUOTED}\"\nrename to plain\n"
    );
    ok(d, &["apply", "--index"], &moved);
    assert_eq!(files(d), ["plain"]);
    ok(d, &["apply", "--index", "-R"], &moved);
    assert_eq!(files(d), [NAME]);

    let lines = TEXT.replace('\n', "\n-");
    let lines = lines.trim_end_matches('-');
    let deleted = format!(
        "diff --git {a} {b}\ndeleted file mode 100644\n--- {a}\n+++ /dev/null\n\
         @@ -1,5 +0,0 @@\n-{lines}"
    );
    ok(d, &["apply", "--index"], &deleted);
    assert!(files(d).is_empty());
    ok(d, &["apply", "--index"], &new_file(&format!("{a} {b}"), &b));
    assert_eq!(files(d), [NAME]);
    assert_eq!(ok(d, &["ls-files", "-z"], ""), format!("{NAME}\0"));
}

#[test]
fn directories_and_what_is_shown() {
    let t = repo(&[]);
    let d = t.path();
    let deep = format!("\"x/a/{QUOTED}\" \"x/b/{QUOTED}\"");
    let patch = new_file(&deep, &format!("\"x/b/{QUOTED}\""));
    ok(d, &["apply", "-p2", "--directory=sub", "--index"], &patch);
    assert_eq!(ok(d, &["ls-files", "-z"], ""), format!("sub/{NAME}\0"));

    let shown = |args: &[&str]| ok(d, &[&["apply", "-p2"], args].concat(), &patch);
    assert_eq!(shown(&["--numstat"]), format!("1\t0\t\"{QUOTED}\"\n"));
    assert_eq!(shown(&["--numstat", "-z"]), format!("1\t0\t{NAME}\0"));
    assert!(shown(&["--stat"]).starts_with(&format!(" \"{QUOTED}\" |    1 +\n")));
    let plain = ["-c", "core.quotePath=false", "apply", "-p2", "--numstat"];
    assert_eq!(ok(d, &plain, &patch), format!("1\t0\t{NAME}\n"));
    let summary = shown(&["--summary"]);
    assert_eq!(summary, format!(" create mode 100644 {NAME}\n"));
    ok(d, &["apply", "-p2", &format!("--exclude={NAME}")], &patch);
    assert_eq!(files(d), ["sub"]);
    ok(d, &["apply", "-p2", &format!("--include={NAME}")], &patch);
    assert_eq!(files(d), ["sub", NAME]);
}

#[test]
fn an_empty_directory_counts_as_none() {
    let t = repo(&[]);
    let d = t.path();
    ok(d, &["apply", "--directory="], &new_file("a/n b/n", "b/n"));
    assert_eq!(files(d), ["n"]);
    let mail = "From 0123456789012345678901234567890123456789 Mon Sep 17 00:00:00 2001\n\
                From: A <a@example.com>\nDate: Thu, 1 Jan 2026 00:00:00 +0000\n\
                Subject: [PATCH] m\n\n---\n";
    let mail = mail.to_string() + &new_file("a/m b/m", "b/m");
    ok(d, &["am", "-q", "--directory="], &mail);
    assert_eq!(ok(d, &["ls-files"], ""), "m\n");
}

#[test]
fn one_side_in_quotes_times_and_blanks() {
    let changed = TEXT.replace('2', "two");
    let time = "2026-01-01 00:00:00.000000000 +0000";
    for (name, patch) in [
        (
            NAME,
            change(&format!("a/{NAME}"), &format!("\"b/{QUOTED}\"")),
        ),
        (
            NAME,
            change(
                &format!("\"a/{QUOTED}\"\t{time}"),
                &format!("\"b/{QUOTED}\"\t{time}"),
            ),
        ),
        (
            NAME,
            change(&format!("a/{NAME}\t{time}"), &format!("b/{NAME}\t{time}")),
        ),
        ("a b", change("a/a b\t", "b/a b\t")),
        (
            "a b",
            change(&format!("a/a b\t{time}"), &format!("b/a b\t{time}")),
        ),
    ] {
        let t = repo(&[(name, TEXT)]);
        ok(t.path(), &["apply"], &patch);
        assert_eq!(
            read(t.path(), name).as_deref(),
            Some(changed.as_str()),
            "{patch}"
        );
    }
}

#[test]
fn a_name_that_does_not_fit_is_refused() {
    let t = repo(&[("f", TEXT), ("g", TEXT)]);
    let d = t.path();
    let quoted = format!("\"a/{QUOTED}\" \"b/{QUOTED}\"");
    for patch in [
        // Without the closing quote it is another name than that of the header.
        new_file(&quoted, &format!("\"b/{QUOTED}")),
        new_file("a/n b/n", "b/other"),
        new_file("a/n b/n", "b/n").replace("--- /dev/null", "--- \"/dev/null\""),
        "diff --git a/f b/g\nold mode 100644\nnew mode 100755\n".to_string(),
        "diff --git a/f b/h\nsimilarity index 90%\nrename from f\nrename to h\n".to_string()
            + &change("a/f", "b/i"),
    ] {
        let o = arks(d, &["apply"], &patch);
        assert_eq!(o.code, 128, "{patch}{}", o.err);
        assert_eq!(files(d), ["f", "g"], "{patch}");
    }
}

#[test]
fn a_copy_of_such_a_file_changes_nothing() {
    let t = repo(&[(NAME, TEXT)]);
    let d = t.path();
    let patch = format!(
        "diff --git \"a/{QUOTED}\" b/copy\nsimilarity index 100%\ncopy from \"{QUOTED}\"\n\
         copy to copy\n"
    );
    for args in [&["apply"][..], &["apply", "--index"], &["apply", "--check"]] {
        let o = arks(d, args, &patch);
        assert_eq!(o.code, 1, "{args:?}: {}", o.err);
    }
    assert_eq!(files(d), [NAME]);
    assert_eq!(ok(d, &["status", "--porcelain"], ""), "");
    assert_eq!(ok(d, &["apply", "--numstat"], &patch), "0\t0\tcopy\n");
    ok(d, &["apply", "--exclude=copy"], &patch);
}

#[test]
fn a_mail_with_such_a_name() {
    let t = repo(&[(NAME, TEXT)]);
    let d = t.path();
    let changed = TEXT.replace('2', "two");
    std::fs::write(d.join(NAME), &changed).unwrap();
    ok(d, &["commit", "-qam", "change"], "");
    let mail = ok(d, &["format-patch", "--stdout", "-1"], "");
    // The mail as git writes it.
    let mail = mail.replace(&format!("a/{NAME}"), &format!("\"a/{QUOTED}\""));
    let mail = mail.replace(&format!("b/{NAME}"), &format!("\"b/{QUOTED}\""));
    assert!(mail.contains(&format!("+++ \"b/{QUOTED}\"\n")), "{mail}");
    for args in [&["am", "-q"][..], &["am", "-q", "-3"]] {
        ok(d, &["reset", "-q", "--hard", "HEAD~1"], "");
        ok(d, args, &mail);
        assert_eq!(files(d), [NAME]);
        assert_eq!(read(d, NAME).as_deref(), Some(changed.as_str()));
        assert_eq!(ok(d, &["log", "--format=%s"], ""), "change\nbase\n");
    }
}

#[test]
#[cfg_attr(windows, ignore = "Windows has no files with these names")]
fn own_diff_of_a_name_with_every_escape() {
    let name = "q\"b\\t\tn\nc\x07\x08\x0b\x0c\r\x7f";
    let t = repo(&[(name, TEXT)]);
    let d = t.path();
    let changed = TEXT.replace('2', "two");
    std::fs::write(d.join(name), &changed).unwrap();
    let patch = ok(d, &["diff"], "");
    assert!(
        patch.starts_with(r#"diff --git "a/q\"b\\t\tn\nc\a\b\v\f\r\177" "b/"#),
        "{patch}"
    );
    ok(d, &["checkout", "-q", "--", "."], "");
    // In a pattern the backslash takes the next character as it is.
    ok(d, &["apply", &format!("--include={name}")], &patch);
    assert_eq!(read(d, name).as_deref(), Some(TEXT));
    let pattern = name.replace('\\', "\\\\");
    ok(d, &["apply", &format!("--include={pattern}")], &patch);
    assert_eq!(
        (files(d), read(d, name)),
        (vec![name.to_string()], Some(changed))
    );
}
