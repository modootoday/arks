//! `commit --amend` that would leave a commit without a change, and what
//! `commit --amend` says. Git behaviour: <https://git-scm.com/docs/git-commit>, "--amend"
//! and "--allow-empty".
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const REFUSAL: &str = "\
You asked to amend the most recent commit, but doing so would make
it empty. You can repeat your command with --allow-empty, or you can
remove the commit entirely with \"git reset HEAD^\".
";

/// `one` has `f` and `g`, `two` changes `f`, `three` adds `k`.
const SETUP: &str = "set -e; git init -q -b main .
echo a > f; echo x > g; git add f g; git commit -qm one
echo b > f; git commit -qam two; echo c > k; git add k; git commit -qm three";

/// Exit status, standard output and standard error.
type Said = (Option<i32>, String, String);

fn sh(dir: &Path, script: &str) -> Said {
    let mut cmd = Command::new("sh");
    for role in ["AUTHOR", "COMMITTER"] {
        cmd.env(format!("GIT_{role}_NAME"), "n")
            .env(format!("GIT_{role}_EMAIL"), "n@example.invalid")
            .env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let out = cmd
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", ARKS)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn repo(more: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let said = sh(dir.path(), &format!("{SETUP}\n{more}"));
    assert_eq!(said.0, Some(0), "{more}: {said:?}");
    dir
}

fn state(dir: &Path) -> Said {
    sh(
        dir,
        "git rev-parse HEAD; git ls-files -s; git status --porcelain; ls .git | grep lock",
    )
}

#[test]
fn an_amend_that_leaves_nothing_is_refused_and_changes_nothing() {
    for (more, amend) in [
        ("git rm -q --cached k", "--no-edit"),
        ("git rm -q --cached k", "-m x"),
        ("git rm -q --cached k", "-q -m x"),
        ("git rm -q --cached k", "-m ''"),
        ("git rm -q --cached k", "--no-edit --reset-author"),
        ("rm k", "-a --no-edit"),
        ("rm k", "--no-edit k"),
        ("rm k", "--no-edit -i k"),
        ("rm k; echo y > g; git add g", "--no-edit -o k"),
        ("git commit -q --allow-empty -m e", "--no-edit"),
        ("git commit -q --allow-empty -m e", "-m n"),
        (
            "git checkout -q --orphan o; git commit -qm r; git rm -rq --cached .",
            "--no-edit",
        ),
    ] {
        let dir = repo(more);
        let before = state(dir.path());
        let (code, out, err) = sh(dir.path(), &format!("$P commit --amend {amend}"));
        assert_eq!(code, Some(1), "{more}, {amend}: {out}{err}");
        assert_eq!(err, REFUSAL, "{more}, {amend}");
        assert!(out.ends_with("No changes\n"), "{more}, {amend}: {out}");
        assert_eq!(state(dir.path()), before, "{more}, {amend}");
    }
}

#[test]
fn an_amend_that_may_leave_nothing_is_made() {
    let merge = "git checkout -q -b s HEAD~1; echo z > z; git add z; git commit -qm s
git checkout -q main; git merge -q s -m m; git rm -q z";
    let hook = "printf '#!/bin/sh\\ngit rm -q --cached k\\n' > .git/hooks/pre-commit
chmod +x .git/hooks/pre-commit";
    for (more, amend) in [
        ("git rm -q k", "--allow-empty --no-edit"),
        (merge, "--no-edit"),
        (hook, "--no-edit"),
    ] {
        let dir = repo(more);
        let said = sh(dir.path(), &format!("$P commit -q --amend {amend}"));
        assert_eq!(said, (Some(0), String::new(), String::new()), "{more}");
        let (code, ..) = sh(dir.path(), "git diff --quiet HEAD^ HEAD");
        assert_eq!(code, Some(0), "{more}");
    }
}

/// In a clone of depth 1 the parent of the commit is not there: git takes the commit for
/// a first one.
#[test]
fn an_amend_in_a_shallow_clone_answers_as_git() {
    let origin = repo("");
    let url = format!("file://{}", origin.path().display());
    for (more, code, parents) in [
        ("echo 3 > k; git add k", 0, "0\n"),
        ("git rm -rq --cached .", 1, "1\n"),
    ] {
        let run = |program: &str| {
            let dir = tempfile::tempdir().unwrap();
            let made = sh(
                dir.path(),
                &format!("set -e; git clone -q --depth 1 '{url}' .; {more}"),
            );
            assert_eq!(made.0, Some(0), "{more}: {made:?}");
            let before = state(dir.path());
            let (code, _, err) = sh(dir.path(), &format!("{program} commit --amend --no-edit"));
            let after = state(dir.path());
            assert_eq!(code == Some(1), before == after, "{program}: {more}: {err}");
            let kept = sh(dir.path(), "git cat-file commit HEAD | grep -c ^parent");
            let checked = sh(dir.path(), "git fsck --connectivity-only --no-dangling");
            (code, err, after, kept.1, checked)
        };
        let git = run("git");
        assert_eq!((git.0, git.3.as_str()), (Some(code), parents), "{more}");
        assert_eq!(run("$P"), git, "{more}");
    }
}

#[test]
fn what_a_hook_stages_does_not_save_an_amend_that_leaves_nothing() {
    let dir = repo(
        "git rm -q k; printf '#!/bin/sh\\necho h > h; git add h\\n' > .git/hooks/pre-commit
chmod +x .git/hooks/pre-commit",
    );
    let (code, _, err) = sh(dir.path(), "$P commit --amend --no-edit");
    assert_eq!((code, err.as_str()), (Some(1), REFUSAL));
    let (_, log, _) = sh(dir.path(), "git log --format=%s -1");
    assert_eq!(log, "three\n");
}

#[test]
fn a_rebase_that_stops_goes_on_after_the_refusal() {
    let dir = repo(
        "GIT_SEQUENCE_EDITOR='sed -i.x 1s/pick/edit/' git rebase -q -i HEAD~2 2> /dev/null
echo a > f; git add f",
    );
    let (code, _, err) = sh(dir.path(), "$P commit --amend --no-edit");
    assert_eq!((code, err.as_str()), (Some(1), REFUSAL));
    let (code, out, err) = sh(
        dir.path(),
        "$P commit -q --amend --no-edit --allow-empty && $P rebase --continue",
    );
    assert_eq!(code, Some(0), "{out}{err}");
    let (_, log, _) = sh(dir.path(), "git log --format=%s; git status --porcelain");
    assert_eq!(log, "three\ntwo\none\n");
}

#[test]
fn a_dry_run_compares_with_the_parent() {
    let unstage = "  (use \"git restore --source=HEAD^1 --staged <file>...\" to unstage)";
    for (more, args, code, want) in [
        (
            "echo 3 > k; git add k",
            "",
            0,
            format!("On branch main\nChanges to be committed:\n{unstage}\n\tnew file:   k\n\n"),
        ),
        ("echo 3 > f; git add f", "--short", 0, "M  f\nA  k\n".into()),
        ("git rm -q k", "", 1, "On branch main\nNo changes\n".into()),
        (
            "git checkout -q --orphan o; git commit -qm r; git rm -q g k",
            "",
            0,
            "On branch o\n\nInitial commit\n\nChanges to be committed:\n  \
             (use \"git rm --cached <file>...\" to unstage)\n\tnew file:   f\n\n"
                .into(),
        ),
    ] {
        let dir = repo(more);
        let said = sh(dir.path(), &format!("$P commit --amend --dry-run {args}"));
        assert_eq!(said, (Some(code), want, String::new()), "{more}, {args}");
    }
}

#[test]
fn the_summary_has_the_date_that_was_taken_over() {
    let date = " Date: Tue Nov 14 22:13:20 2023 +0000\n";
    for (args, dated) in [
        ("--amend --no-edit", true),
        ("--amend -m x", true),
        ("--amend --no-edit --reset-author", false),
        ("-C HEAD~1", true),
        ("-m x", false),
        ("-m x --date='1700000000 +0000'", true),
    ] {
        let dir = repo("echo 3 > k; git add k");
        let (code, out, err) = sh(dir.path(), &format!("$P commit {args}"));
        assert_eq!(code, Some(0), "{args}: {err}");
        assert_eq!(out.contains(date), dated, "{args}: {out}");
    }
}

#[test]
fn a_name_or_date_that_cannot_be_read_counts_first() {
    let dir = repo("git rm -q k");
    for (args, want) in [
        ("--date=bad", "fatal: invalid date format: bad\n"),
        (
            "--author=bad",
            "fatal: --author 'bad' is not 'Name <email>' and matches no existing author\n",
        ),
    ] {
        let said = sh(dir.path(), &format!("$P commit --amend -m x {args}"));
        assert_eq!(said, (Some(128), String::new(), want.into()), "{args}");
    }
}
