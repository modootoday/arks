//! `am` beside what an earlier command left in `.git`: a `rebase-apply` without a session, and a
//! rebase that has stopped.
//!
//! The expected values are those of git 2.43.0 and 2.56.1; the first test also asks the git at
//! hand. Primary: <https://git-scm.com/docs/git-am>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Exit code, standard output and standard error.
fn all(program: &str, root: &Path, args: &[&str]) -> (i32, String, String) {
    let mut command = Command::new(program);
    command.args(args).current_dir(root);
    let who = ["AUTHOR", "COMMITTER"];
    for role in who {
        command.env(format!("GIT_{role}_NAME"), "a");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let out = command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let code = out.status.code().unwrap_or(-1);
    (code, text(&out.stdout), text(&out.stderr))
}

fn git(root: &Path, args: &[&str]) -> String {
    let (code, out, err) = all("git", root, args);
    assert_eq!(code, 0, "git {args:?}: {err}");
    out
}

/// `main` and `clash` change `a`; `p.patch`, from `side`, changes `c`.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join(".git/info/exclude"), "p.patch\n").unwrap();
    let commit = |file: &str, content: &str, subject: &str| {
        fs::write(root.join(file), content).unwrap();
        git(root, &["add", file]);
        git(root, &["commit", "-qm", subject]);
    };
    commit("a", "a\n", "one");
    commit("c", "c\n", "base");
    git(root, &["checkout", "-q", "-b", "side"]);
    commit("c", "c\ntheirs\n", "theirs");
    let patch = git(root, &["format-patch", "-1", "--stdout"]);
    fs::write(root.join("p.patch"), patch).unwrap();
    git(root, &["checkout", "-q", "-b", "clash", "main"]);
    commit("a", "a\nother\n", "other");
    git(root, &["checkout", "-q", "main"]);
    commit("a", "a\nours\n", "ours");
    dir
}

fn log(root: &Path) -> String {
    git(root, &["log", "--format=%s"]).replace('\n', ",")
}

#[test]
fn a_leftover_directory_is_refused_until_abort() {
    let stray =
        "fatal: Stray .git/rebase-apply directory found.\nUse \"git am --abort\" to remove it.\n";
    for program in ["git", ARKS] {
        for file in [None, Some("last"), Some("next")] {
            let dir = repository();
            let root = dir.path();
            let state = root.join(".git/rebase-apply");
            fs::create_dir(&state).unwrap();
            if let Some(file) = file {
                fs::write(state.join(file), "1\n").unwrap();
            }
            for args in [
                &["am", "p.patch"][..],
                &["am", "--continue"],
                &["am", "--skip"],
                &["am", "--show-current-patch"],
            ] {
                let (code, out, err) = all(program, root, args);
                let said = (code, out.as_str(), err.as_str());
                assert_eq!(said, (128, "", stray), "{program} {args:?} {file:?}");
                assert!(state.is_dir());
            }
            assert_eq!(all(program, root, &["am", "--abort"]).0, 0);
            assert!(!state.exists());
            assert_eq!(log(root), "ours,base,one,");
            assert_eq!(all(program, root, &["am", "p.patch"]).0, 0);
            assert_eq!(log(root), "theirs,ours,base,one,");
        }
    }
}

#[test]
fn mails_do_not_end_our_own_rebase_apply() {
    let dir = repository();
    let root = dir.path();
    assert_ne!(all(ARKS, root, &["rebase", "--apply", "clash"]).0, 0);
    git(root, &["reset", "-q", "--hard"]);
    let refused =
        "fatal: previous rebase directory .git/rebase-apply still exists but mbox given.\n";
    let (code, _, err) = all(ARKS, root, &["am", "p.patch"]);
    assert_eq!((code, err.as_str()), (128, refused));
    assert_eq!(all(ARKS, root, &["am", "--abort"]).0, 128);
    let (code, _, err) = all(ARKS, root, &["rebase", "--abort"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(log(root), "ours,base,one,");
}

#[test]
fn a_mail_is_applied_while_a_rebase_has_stopped() {
    for (last, commits) in [
        ("--continue", "theirs,other,base,one,"),
        ("--skip", "theirs,other,base,one,"),
        ("--abort", "ours,base,one,"),
    ] {
        let dir = repository();
        let root = dir.path();
        assert_ne!(all(ARKS, root, &["rebase", "clash"]).0, 0);
        git(root, &["reset", "-q", "--hard"]);
        let (code, out, err) = all(ARKS, root, &["am", "p.patch"]);
        let said = (code, out.as_str(), err.as_str());
        assert_eq!(said, (0, "Applying: theirs\n", ""));
        assert!(root.join(".git/rebase-merge").is_dir());
        assert_eq!(log(root), "theirs,other,base,one,");
        let (code, _, err) = all(ARKS, root, &["rebase", last]);
        assert_eq!(code, 0, "{last}: {err}");
        assert_eq!(log(root), commits, "{last}");
        assert!(!root.join(".git/rebase-merge").exists());
        assert_eq!(git(root, &["status", "--porcelain"]), "");
    }
}

#[test]
fn a_mail_does_not_go_over_a_conflict_of_a_rebase() {
    let dir = repository();
    let root = dir.path();
    assert_ne!(all(ARKS, root, &["rebase", "clash"]).0, 0);
    let before = fs::read(root.join("a")).unwrap();
    let (code, out, err) = all(ARKS, root, &["am", "p.patch"]);
    let expected = "fatal: Dirty index: cannot apply patches (dirty: a)\n";
    assert_eq!((code, err.as_str()), (128, expected));
    assert_eq!(out, "a: needs merge\n");
    assert_eq!(git(root, &["status", "--porcelain"]), "UU a\n");
    assert_eq!(fs::read(root.join("a")).unwrap(), before);
    assert_eq!(all(ARKS, root, &["am", "--quit"]).0, 0);
    assert_eq!(all(ARKS, root, &["rebase", "--abort"]).0, 0);
    assert_eq!(log(root), "ours,base,one,");
}
