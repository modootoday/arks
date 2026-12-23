//! End-to-end CLI tests: `arks am` never discards uncommitted edits (#1000).
//! It stops when a file the patch touches has local changes, and
//! `am --skip` / `am --abort` keep edits in files the series never touched.
//!
//! Git behaviour: git-am(1) ("<path>: does not match index"), git-reset(1)
//! `--merge` for skip and abort.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Am Tester")
        .env("GIT_AUTHOR_EMAIL", "am@example.com")
        .env("GIT_COMMITTER_NAME", "Am Tester")
        .env("GIT_COMMITTER_EMAIL", "am@example.com")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn out(root: &Path, args: &[&str]) -> String {
    ok(&run_arks(root, args), &args.join(" "))
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel))
        .unwrap()
        .replace("\r\n", "\n")
}

fn subject(root: &Path) -> String {
    out(root, &["log", "-1", "--format=%s"]).trim().to_string()
}

fn in_progress(root: &Path) -> bool {
    root.join(".git/rebase-apply").exists()
}

/// `side` has two commits: one appends to `c`, one changes line 2 of `a`.
/// `main` changes the same line of `a` when `conflict` is set. Returns the
/// repository and the path of a two-patch mailbox made from `side`.
fn repo_and_series(conflict: bool) -> (TempDir, PathBuf, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), "a1\na2\na3\na4\na5\na6\na7\na8\n").unwrap();
    fs::write(root.join("c"), "c1\n").unwrap();
    fs::write(root.join("other"), "o1\n").unwrap();
    out(&root, &["add", "a", "c", "other"]);
    out(&root, &["commit", "-m", "init"]);
    out(&root, &["switch", "-c", "side"]);
    fs::write(root.join("c"), "c1\nside-c\n").unwrap();
    out(&root, &["commit", "-am", "side: c"]);
    fs::write(root.join("a"), "a1\nside\na3\na4\na5\na6\na7\na8\n").unwrap();
    out(&root, &["commit", "-am", "side: a"]);
    out(&root, &["switch", "main"]);
    if conflict {
        fs::write(root.join("a"), "a1\nmain\na3\na4\na5\na6\na7\na8\n").unwrap();
        out(&root, &["commit", "-am", "main: a"]);
    }
    let mbox = dir.path().join("series.patch");
    let patches = out(&root, &["format-patch", "-2", "side", "--stdout"]);
    fs::write(&mbox, patches).unwrap();
    (dir, root, mbox)
}

#[test]
fn am_stops_when_a_patched_file_has_local_changes() {
    let (_dir, root, mbox) = repo_and_series(false);
    // Line 8 is far from the patched line 2.
    let edited = "a1\na2\na3\na4\na5\na6\na7\nwip\n";
    fs::write(root.join("a"), edited).unwrap();

    let am = run_arks(&root, &["am", mbox.to_str().unwrap()]);
    assert_eq!(am.status.code(), Some(128));
    let stderr = String::from_utf8_lossy(&am.stderr);
    assert!(
        stderr.contains("error: a: does not match index"),
        "{stderr}"
    );
    assert_eq!(read(&root, "a"), edited, "the local edit stays");
    assert_eq!(
        subject(&root),
        "side: c",
        "the first patch landed, the second did not"
    );
    assert!(in_progress(&root), "the am session waits for the user");

    out(&root, &["am", "--abort"]);
    assert!(!in_progress(&root));
    assert_eq!(subject(&root), "init");
    assert_eq!(read(&root, "a"), edited, "abort keeps the edit as well");
}

#[test]
fn am_applies_when_only_an_unrelated_file_has_local_changes() {
    let (_dir, root, mbox) = repo_and_series(false);
    fs::write(root.join("other"), "o1\nwip\n").unwrap();

    out(&root, &["am", mbox.to_str().unwrap()]);
    assert_eq!(subject(&root), "side: a");
    assert_eq!(read(&root, "other"), "o1\nwip\n");
    assert_eq!(
        out(&root, &["status", "--porcelain"]).trim_end(),
        " M other"
    );
}

#[test]
fn am_skip_and_abort_keep_an_unrelated_local_edit() {
    for verb in ["--skip", "--abort"] {
        let (_dir, root, mbox) = repo_and_series(true);
        fs::write(root.join("other"), "o1\nwip\n").unwrap();

        let am = run_arks(&root, &["am", mbox.to_str().unwrap()]);
        assert!(!am.status.success(), "the second patch does not apply");
        assert_eq!(subject(&root), "side: c");

        out(&root, &["am", verb]);
        assert!(!in_progress(&root), "am {verb} ends the session");
        assert_eq!(
            read(&root, "other"),
            "o1\nwip\n",
            "am {verb} keeps the edit"
        );
        let (want_subject, want_c) = if verb == "--skip" {
            ("side: c", "c1\nside-c\n")
        } else {
            ("main: a", "c1\n")
        };
        assert_eq!(subject(&root), want_subject, "am {verb}");
        assert_eq!(read(&root, "c"), want_c, "am {verb}");
        assert_eq!(
            out(&root, &["status", "--porcelain"]).trim_end(),
            " M other"
        );
    }
}

/// As in Git, a patched file that is missing is written back and patched.
#[test]
fn am_writes_a_missing_file_back() {
    let (_dir, root, mbox) = repo_and_series(false);
    fs::remove_file(root.join("a")).unwrap();
    out(&root, &["am", mbox.to_str().unwrap()]);
    assert_eq!(subject(&root), "side: a");
    assert_eq!(read(&root, "a"), "a1\nside\na3\na4\na5\na6\na7\na8\n");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}

/// The state after `script`, with exit status. `P` is arks or stock git.
#[cfg(unix)]
fn after(root: &Path, program: &str, script: &str) -> (Option<i32>, String) {
    let state = "cat a c other; ls; git ls-files -s; git log --format=%s; git status --porcelain
ls -d .git/rebase-apply";
    let out = Command::new("sh")
        .args(["-c", &format!("{script}\nr=$?; {state}; exit $r")])
        .current_dir(root)
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Am Tester")
        .env("GIT_AUTHOR_EMAIL", "am@example.com")
        .env("GIT_COMMITTER_NAME", "Am Tester")
        .env("GIT_COMMITTER_EMAIL", "am@example.com")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

#[cfg(unix)]
#[test]
fn matches_stock_git() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for edit in [
        "echo wip >> a",
        "echo wip >> c",
        "echo wip >> other",
        "echo wip >> a; echo wip >> other",
        "chmod +x a",
        "rm a",
        "touch a",
        "rm other",
        "rm other; mkdir other; echo wip > other/f",
        "rm other; ln -s a other",
        "rm other; ln -s nowhere other",
    ] {
        for am in ["am", "am -3"] {
            for then in ["--abort", "--skip", "--quit"] {
                let run = |program: &str| {
                    let (_dir, root, mbox) = repo_and_series(false);
                    let start = format!("{edit}; $P {am} -q {} > .git/out 2>&1", mbox.display());
                    let stopped = after(&root, program, &start);
                    let end = format!("$P am {then} > .git/out 2>&1");
                    (stopped, after(&root, program, &end))
                };
                let (git, arks) = (run("git"), run(env!("CARGO_BIN_EXE_arks")));
                assert_eq!(arks, git, "{edit}; {am}; {then}");
            }
        }
    }
}
