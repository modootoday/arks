//! `am` of a mail whose patch is damaged, compared with git: nothing is committed, and the mail
//! can be skipped or the whole run given up (#1505).
//! Cite: <https://git-scm.com/docs/git-am> (`--empty`, `--skip`, `--abort`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const HEADER: &str = "diff --git a/f b/f\n--- a/f\n+++ b/f\n";
const HUNK: &str = "@@ -1,2 +1,2 @@\n-1\n+x\n 2\n";
const SECOND_FILE: &str = "diff --git a/g b/g\n--- a/g\n+++ b/g\n";
/// How `format-patch` ends a mail.
const END: &str = "-- \n2.43.0\n\n";

/// The exit code and the output of `program`, without the configuration of the machine.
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

/// A directory with a repository `r` of `f` (lines 1 to 9), `g` and `last` (no line end);
/// `None` without git.
fn repository() -> Option<(TempDir, PathBuf)> {
    Command::new("git").arg("--version").output().ok()?;
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    fs::write(dir.join("f"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n").unwrap();
    fs::write(dir.join("g"), "g\n").unwrap();
    fs::write(dir.join("last"), "1\n2").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "base"]);
    git(&dir, &["tag", "base"]);
    Some((outer, dir))
}

/// The mail of a commit with `body` as its text.
fn mail(subject: &str, body: &str, patch: &str) -> String {
    format!(
        "From 1234567890123456789012345678901234567890 Mon Sep 17 00:00:00 2001\n\
         From: B <b@example.com>\nDate: Thu, 1 Jan 2026 10:00:00 +0000\nSubject: {subject}\n\n\
         {body}---\n{patch}"
    )
}

/// The commits, the index, the changed files and how far `am` is.
fn state(dir: &Path) -> BTreeMap<&'static str, String> {
    let of_am = |name: &str| fs::read_to_string(dir.join(".git/rebase-apply").join(name));
    BTreeMap::from([
        ("log", git(dir, &["log", "--format=%an|%ad|%B|%T"])),
        ("index", git(dir, &["ls-files", "-s"])),
        ("status", git(dir, &["status", "--porcelain"])),
        ("next", of_am("next").unwrap_or_default()),
        ("last", of_am("last").unwrap_or_default()),
        ("patch", of_am("patch").unwrap_or_default()),
    ])
}

type Seen = Vec<(Option<i32>, BTreeMap<&'static str, String>)>;

/// The repository after `program` ran each of `commands` in it.
fn after(program: &str, dir: &Path, commands: &[&[&str]]) -> Seen {
    let _ = fs::remove_dir_all(dir.join(".git/rebase-apply"));
    git(dir, &["reset", "-q", "--hard", "base"]);
    git(dir, &["clean", "-fdq"]);
    let commands = commands.iter();
    commands
        .map(|args| (run(program, dir, args).0, state(dir)))
        .collect()
}

fn check(dir: &Path, what: &str, commands: &[&[&str]]) -> Seen {
    let as_git = after("git", dir, commands);
    assert_eq!(after(ARKS, dir, commands), as_git, "{commands:?} {what}");
    as_git
}

/// The patches that git refuses to read.
fn damaged_patches() -> Vec<String> {
    vec![
        format!("{HEADER}@@ -1,4 +1,4 @@\n-1\n+x\n 2\n"),
        format!("{HEADER}@@ -1,3 +1,2 @@\n-1\n+x\n 2\n"),
        format!("{HEADER}@@ -1,2 +1,3 @@\n-1\n+x\n 2\n"),
        format!("{HEADER}@@ -1,2 +1,2 @@\n-1\n+x\n"),
        format!("{HEADER}{HUNK}text\n@@ -5,2 +5,2 @@\n 5\n-6\n+y\n"),
        format!("{HEADER}{HUNK}\n@@ -5,2 +5,2 @@\n 5\n-6\n+y\n"),
        format!("{HEADER}{HUNK}@@ -5,3 +5,3 @@\n 5\n-6\n"),
        format!("{HEADER}@@ -1,2 +1,2 @@\n 1\n 2\n"),
        format!("{HEADER}@@ -1,2 +1,2\n-1\n+x\n 2\n"),
        format!("{HEADER}@@ -1,3 +1,3 @@\n-1\n+x\nother\n 2\n 3\n"),
        format!("{HEADER}{HUNK}{SECOND_FILE}@@ -1,2 +1,2 @@\n-g\n+h\n"),
        format!("{HEADER}{HUNK}{SECOND_FILE}"),
        "diff --git a/g b/g\ndeleted file mode 100644\n--- a/g\n+++ /dev/null\n\
         @@ -1,2 +0,0 @@\n-g\n"
            .to_owned(),
        "diff --git a/n b/n\nnew file mode 100644\n--- /dev/null\n+++ b/n\n\
         @@ -0,0 +1,2 @@\n+n\n"
            .to_owned(),
        HEADER.to_owned(),
        "diff --git a/f b/f\n".to_owned(),
        "diff --git a/f b/f\nindex 1..2 100644\n".to_owned(),
        format!("diff --git a/f b/f\n--- a/f\n{HUNK}"),
        HUNK.to_owned(),
        String::new(),
        " f | 2 +-\n 1 file changed\n\n".to_owned(),
    ]
}

/// A mail that can be applied to `g`.
fn second_mail() -> String {
    let patch = format!("{SECOND_FILE}@@ -1 +1 @@\n-g\n+second\n{END}");
    mail("second", "", &patch)
}

#[test]
fn a_damaged_patch_is_not_committed() {
    let Some((outer, dir)) = repository() else {
        return;
    };
    for patch in damaged_patches() {
        for end in ["", END] {
            let damaged = mail("first", "", &format!("{patch}{end}"));
            fs::write(outer.path().join("m"), &damaged).unwrap();
            for options in [
                &[][..],
                &["-q"],
                &["-3"],
                &["--reject"],
                &["--empty=drop"],
                &["--empty=keep"],
            ] {
                let am = [&["am"][..], options, &["../m"]].concat();
                let as_git = check(&dir, &damaged, &[&am]);
                assert_eq!(as_git[0].0, Some(128), "{damaged}");
                assert!(!as_git[0].1["log"].contains("first"), "{damaged}");
            }
            // The mail after it waits.
            let both = damaged + &second_mail();
            fs::write(outer.path().join("m"), &both).unwrap();
            for then in ["--abort", "--skip", "--quit"] {
                check(&dir, &both, &[&["am", "../m"], &["am", then]]);
            }
        }
    }
}

#[test]
fn a_mail_that_ends_inside_a_line_is_damaged() {
    let Some((outer, dir)) = repository() else {
        return;
    };
    let whole = mail("first", "", &format!("{HEADER}{HUNK}"));
    fs::write(outer.path().join("m2"), second_mail()).unwrap();
    for cut in 1..4 {
        fs::write(outer.path().join("m"), &whole[..whole.len() - cut]).unwrap();
        check(&dir, "cut", &[&["am", "../m"], &["am", "--skip"]]);
        check(&dir, "cut", &[&["am", "../m", "../m2"], &["am", "--skip"]]);
        check(&dir, "cut", &[&["am", "../m2", "../m"], &["am", "--abort"]]);
    }
}

#[test]
fn a_whole_patch_is_committed() {
    let Some((outer, dir)) = repository() else {
        return;
    };
    let whole = format!("{HEADER}{HUNK}{END}");
    let patches = [
        whole.clone(),
        format!(" f | 2 +-\n 1 file changed\n\n{whole}"),
        format!("{HEADER}{HUNK} 3\n{END}"),
        "diff --git a/last b/last\n--- a/last\n+++ b/last\n@@ -1,2 +1,2 @@\n 1\n-2\n\
         \\ No newline at end of file\n+x\n\\ No newline at end of file\n-- \n2.43.0\n"
            .to_owned(),
        "diff --git a/f b/n\nsimilarity index 100%\nrename from f\nrename to n\n".to_owned(),
        "diff --git a/n b/n\nnew file mode 100644\nindex 0000000..e69de29\n".to_owned(),
    ];
    let bodies = [
        "",
        "text\n@@ -1,2 +1,2 @@\nmore\n\n",
        "text\n---more\n\n",
        // Here the message ends, and the patch begins.
        "text\nIndex: g\nmore\n\n",
        "text\ndiff -r g\nmore\n\n",
        "text\n--- a/g\n+++ b/g\nmore\n\n",
        "text\n--- \nmore\n\n",
    ];
    for patch in &patches {
        for body in bodies {
            let text = mail("first", body, patch);
            fs::write(outer.path().join("m"), &text).unwrap();
            for options in [&["-q"][..], &["-3"], &["--empty=drop"]] {
                let am = [&["am"][..], options, &["../m"]].concat();
                let as_git = check(&dir, &text, &[&am]);
                assert_eq!(as_git[0].0, Some(0), "{text}");
            }
        }
    }
}

#[test]
fn a_removal_takes_the_whole_file() {
    let Some((outer, dir)) = repository() else {
        return;
    };
    let removal = "diff --git a/f b/f\ndeleted file mode 100644\n--- a/f\n+++ /dev/null\n";
    for hunk in ["", "@@ -1 +0,0 @@\n-1\n", "@@ -1,2 +0,0 @@\n-1\n-x\n"] {
        let text = mail("first", "", &format!("{removal}{hunk}{END}"));
        fs::write(outer.path().join("m"), &text).unwrap();
        for options in [&[][..], &["-3"], &["--reject"], &["-q"]] {
            let am = [&["am"][..], options, &["../m"]].concat();
            let as_git = check(&dir, &text, &[&am]);
            assert_eq!(as_git[0].0, Some(128), "{text}");
        }
    }
}

#[test]
fn the_message_is_cleaned() {
    let Some((outer, dir)) = repository() else {
        return;
    };
    for subject in ["first", "first \t", ""] {
        for body in [
            "a \n-- \nb\n\n\n\nc\n\n",
            "\n\n  lead\t\n#x\n\n\n",
            "a\u{3000}\n",
            " \n",
        ] {
            let text = mail(subject, body, &format!("{HEADER}{HUNK}{END}"));
            fs::write(outer.path().join("m"), &text).unwrap();
            for option in ["-q", "-k", "-s", "-m"] {
                let as_git = check(&dir, &text, &[&["am", option, "../m"]]);
                assert_eq!(as_git[0].0, Some(0), "{text}");
            }
        }
    }
}

#[test]
fn the_mails_of_format_patch_are_whole() {
    let Some((outer, dir)) = repository() else {
        return;
    };
    fs::write(dir.join("f"), "1\n2").unwrap();
    git(&dir, &["commit", "-qam", "no line end"]);
    git(&dir, &["mv", "g", "n"]);
    git(&dir, &["commit", "-qm", "rename"]);
    git(&dir, &["commit", "-qm", "nothing", "--allow-empty"]);
    fs::write(dir.join("f"), "").unwrap();
    git(&dir, &["commit", "-qam", "empty file"]);
    git(&dir, &["branch", "side"]);
    git(&dir, &["reset", "-q", "--hard", "base"]);
    // A mail of `--always` for a commit without a change is the same as one without it.
    let programs = [
        ("git", "-k"),
        ("git", "--always"),
        (ARKS, "-k"),
        (ARKS, "-N"),
    ];
    for (program, option) in programs {
        let command = ["format-patch", "--stdout", option, "base..side"];
        let (code, mails) = run(program, &dir, &command);
        assert_eq!(code, Some(0));
        fs::write(outer.path().join("m"), &mails).unwrap();
        for empty in ["--empty=keep", "--empty=drop"] {
            let as_git = check(&dir, &mails, &[&["am", empty, "../m"]]);
            assert_eq!(as_git[0].0, Some(0), "{mails}");
        }
        check(&dir, &mails, &[&["am", "../m"], &["am", "--skip"]]);
    }
}

#[test]
fn a_rebase_with_apply_takes_every_commit() {
    let Some((_outer, dir)) = repository() else {
        return;
    };
    fs::write(dir.join("f"), "1\n2").unwrap();
    git(&dir, &["commit", "-qam", "no line end"]);
    let bytes: Vec<u8> = (0..=255).collect();
    fs::write(dir.join("binary"), bytes).unwrap();
    git(&dir, &["add", "binary"]);
    git(&dir, &["commit", "-qm", "binary"]);
    git(&dir, &["mv", "g", "n"]);
    git(&dir, &["commit", "-qm", "rename"]);
    git(&dir, &["update-index", "--chmod=+x", "last"]);
    git(&dir, &["commit", "-qm", "mode"]);
    git(&dir, &["reset", "-q", "--hard"]);
    git(&dir, &["branch", "side"]);
    git(&dir, &["checkout", "-q", "-b", "other", "base"]);
    fs::write(dir.join("o"), "o\n").unwrap();
    git(&dir, &["add", "o"]);
    git(&dir, &["commit", "-qm", "other"]);
    let rebased = |program: &str| {
        git(&dir, &["checkout", "-q", "-B", "work", "side"]);
        let (code, _) = run(program, &dir, &["rebase", "--apply", "other"]);
        (code, state(&dir))
    };
    let as_git = rebased("git");
    assert_eq!(as_git.0, Some(0));
    assert_eq!(rebased(ARKS), as_git);
}

#[cfg(unix)]
#[test]
fn the_hook_runs_before_the_patch_is_read() {
    use std::os::unix::fs::PermissionsExt;
    let Some((_outer, dir)) = repository() else {
        return;
    };
    let hook = dir.join(".git/hooks/applypatch-msg");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let damaged = mail("one", "", &damaged_patches()[0]);
    fs::write(dir.with_file_name("mail"), damaged).unwrap();
    for (ends, expected) in [(0, 128), (1, 1)] {
        fs::write(
            &hook,
            format!("#!/bin/sh\necho ran >>.git/ran\nexit {ends}\n"),
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let seen = check(
            &dir,
            "with a hook",
            &[&["am", "../mail"], &["am", "--abort"]],
        );
        assert_eq!(seen[0].0, Some(expected));
        let ran = fs::read_to_string(dir.join(".git/ran")).unwrap();
        assert_eq!(ran.lines().count(), 2, "once in git and once in arks");
        fs::remove_file(dir.join(".git/ran")).unwrap();
    }
}
