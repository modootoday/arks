//! What the index knows after a merge of the files that the merge writes: the times that they
//! have, so that stock git takes them as unchanged; and an edit still shows. Compared with git.
//! Cite: <https://git-scm.com/docs/racy-git>, <https://git-scm.com/docs/git-reset> (`--keep`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn output(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = output("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn commit(dir: &Path) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "c"]);
}

fn text(third: &str, last: &str) -> String {
    format!("1\n2\n{third}\n4\n5\n6\n7\n8\n{last}\n")
}

/// `side` changes `both` in the last line, `theirs`, `mode` (executable) and `crlf`, removes
/// `gone` and adds `d/new`. `main` changes `both` in the third line, and `other`.
fn repo(outer: &TempDir, name: &str) -> PathBuf {
    let dir = outer.path().join(name);
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("maintenance.auto", "false"),
        ("core.autocrlf", "false"),
        ("core.safecrlf", "false"),
    ] {
        git(&dir, &["config", key, value]);
    }
    let put = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
    put(".gitattributes", "crlf text eol=crlf\n");
    put("both", &text("3", "9"));
    for name in ["theirs", "mode", "crlf", "gone", "other"] {
        put(name, "one\n");
    }
    commit(&dir);
    git(&dir, &["checkout", "-q", "-b", "side"]);
    put("both", &text("3", "side"));
    put("theirs", "two\n");
    put("crlf", "one\ntwo\n");
    fs::remove_file(dir.join("gone")).unwrap();
    fs::create_dir(dir.join("d")).unwrap();
    put("d/new", "new\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["update-index", "--chmod=+x", "mode"]);
    git(&dir, &["commit", "-q", "-m", "side"]);
    git(&dir, &["checkout", "-q", "-f", "main"]);
    put("both", &text("main", "9"));
    commit(&dir);
    put("other", "two\n");
    commit(&dir);
    dir
}

/// Stock git reads the times alone here: `diff-files` names a file without them, and
/// `reset --keep` refuses to write it.
#[test]
fn stock_git_takes_a_written_file_as_unchanged() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let commands: [&[&str]; 6] = [
        &["merge", "-q", "--no-edit", "side"],
        &["pull", "-q", "--no-rebase", "--no-edit", ".", "side"],
        &["cherry-pick", "side"],
        &["revert", "--no-edit", "HEAD~1"],
        &["rebase", "-q", "side"],
        &["rebase", "-q", "--apply", "side"],
    ];
    for (i, args) in commands.iter().enumerate() {
        for setting in [
            "core.trustctime=true",
            "core.trustctime=false",
            "core.checkstat=minimal",
        ] {
            let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
                let dir = repo(&outer, &format!("{name}{i}{setting}"));
                let (key, value) = setting.split_once('=').unwrap();
                git(&dir, &["config", key, value]);
                let code = output(program, &dir, args).status.code();
                let seen = git(&dir, &["diff-files", "--name-only"]);
                let keep = output("git", &dir, &["reset", "-q", "--keep", "HEAD^"]);
                let after = git(&dir, &["status", "--porcelain"]);
                (code, seen, keep.status.code(), after)
            });
            assert_eq!(got, expected, "{args:?} {setting}");
            assert_eq!(got.1, "", "{args:?} {setting}");
            assert_eq!(got.2, Some(0), "{args:?} {setting}");
        }
    }
}

/// A file in conflict has no times, the merged files beside it have them.
#[test]
fn a_conflict_leaves_the_other_files_unchanged() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
        let dir = repo(&outer, name);
        fs::write(dir.join("theirs"), "three\n").unwrap();
        commit(&dir);
        let code = output(program, &dir, &["merge", "--no-edit", "side"]);
        (
            code.status.code(),
            git(&dir, &["diff-files", "--name-only"]),
        )
    });
    assert_eq!(got, expected);
    assert_eq!(got.0, Some(1));
}

/// Stock git gives up what the program under test began. It refuses with 128 when the entry of a
/// file that was written before the conflict does not fit the file.
#[test]
fn stock_git_aborts_what_stopped() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let rows: [(&[&str], &str); 5] = [
        (&["merge", "--no-edit", "side"], "merge"),
        (&["cherry-pick", "side~1", "side"], "cherry-pick"),
        (&["rebase", "side"], "rebase"),
        (&["rebase", "--apply", "side"], "rebase"),
        (&["revert", "--no-edit", "HEAD", "HEAD~2"], "revert"),
    ];
    for (i, (args, ends)) in rows.iter().enumerate() {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let dir = outer.path().join(format!("{name}{i}"));
            fs::create_dir(&dir).unwrap();
            git(&dir, &["init", "-q", "-b", "main"]);
            git(&dir, &["config", "maintenance.auto", "false"]);
            let step = |name: &str, text: &str| {
                fs::write(dir.join(name), text).unwrap();
                commit(&dir);
            };
            step("f", "f\n");
            step("x", "x\n");
            git(&dir, &["checkout", "-q", "-b", "side"]);
            step("f", "side\n");
            step("x", "side\n");
            git(&dir, &["checkout", "-q", "main"]);
            step("x", "one\n");
            step("x", "two\n");
            step("other", "other\n");
            let before = git(&dir, &["rev-parse", "HEAD"]);
            let stopped = output(program, &dir, args).status.code();
            let abort = output("git", &dir, &[ends, "--abort"]).status.code();
            let is_back = git(&dir, &["rev-parse", "HEAD"]) == before;
            let status = git(&dir, &["status", "--porcelain"]);
            (stopped, abort, is_back, status)
        });
        assert_eq!(got, expected, "{args:?}");
        assert_eq!(got, (Some(1), Some(0), true, String::new()), "{args:?}");
    }
}

/// Whether the edit comes while the merge writes the other files or after it, it has to show. It has
/// another size: one of the same size and second can be missed, as after stock git.
#[test]
fn an_edit_beside_the_merge_shows() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "maintenance.auto", "false"]);
    fs::write(dir.join("m"), "m\n").unwrap();
    commit(&dir);
    git(&dir, &["checkout", "-q", "-b", "side"]);
    for i in 0..400 {
        fs::write(dir.join(format!("f{i:03}")), "one\n").unwrap();
    }
    commit(&dir);
    git(&dir, &["checkout", "-q", "main"]);
    fs::write(dir.join("m"), "n\n").unwrap();
    commit(&dir);
    let file = dir.join("f000");
    let editor = std::thread::spawn({
        let file = file.clone();
        move || {
            for _ in 0..10_000 {
                if fs::read(&file).is_ok_and(|text| text == b"one\n") {
                    return fs::write(&file, "three\n").unwrap();
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            panic!("the merge wrote no file");
        }
    });
    let out = output(ARKS, &dir, &["merge", "-q", "--no-edit", "side"]);
    assert!(out.status.success(), "{out:?}");
    editor.join().unwrap();
    for program in ["git", ARKS] {
        let status = output(program, &dir, &["status", "--porcelain"]).stdout;
        assert_eq!(String::from_utf8(status).unwrap(), " M f000\n", "{program}");
    }
}

/// `post-merge` runs after the index was written.
#[cfg(unix)]
#[test]
fn an_edit_by_a_hook_shows() {
    use std::os::unix::fs::PermissionsExt;
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    for (program, name) in [("git", "g"), (ARKS, "a")] {
        let dir = repo(&outer, name);
        let hook = dir.join(".git/hooks/post-merge");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\necho TWO >theirs\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let out = output(program, &dir, &["merge", "-q", "--no-edit", "side"]);
        assert!(out.status.success(), "{out:?}");
        let status = git(&dir, &["status", "--porcelain"]);
        assert_eq!(status, " M theirs\n", "{program}");
    }
}
