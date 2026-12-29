//! `branch -m` and `branch -c` where another work tree has the branch: the `HEAD` of every work
//! tree, the reflogs and the settings are those that stock Git leaves, also after a failure half
//! way.
//! Cite: <https://git-scm.com/docs/git-branch>, <https://git-scm.com/docs/git-worktree>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const STOCK_GIT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");

fn run(program: &str, dir: &Path, args: &[&str]) -> (i32, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", STOCK_GIT)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    let all = [out.stdout, out.stderr].concat();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&all).replace('\\', "/"),
    )
}

fn git(dir: &Path, args: &[&str]) {
    let (code, said) = run("git", dir, args);
    assert_eq!(code, 0, "git {args:?}: {said}");
}

/// `r` with two commits on `main` and `l`, which the work trees `w` and `v` have, each with a
/// section of settings.
fn repository() -> TempDir {
    let temp = TempDir::new().unwrap();
    let r = temp.path().join("r");
    fs::create_dir(&r).unwrap();
    git(&r, &["init", "-q", "-b", "main"]);
    for text in ["one\n", "two\n"] {
        fs::write(r.join("f"), text).unwrap();
        git(&r, &["add", "f"]);
        git(&r, &["commit", "-q", "-m", text.trim()]);
    }
    git(&r, &["branch", "l"]);
    git(&r, &["branch", "other", "HEAD~1"]);
    for tree in ["w", "v"] {
        let at = format!("../{tree}");
        git(&r, &["worktree", "add", "-q", "--force", &at, "l"]);
    }
    for name in ["main", "l", "u"] {
        git(&r, &["config", &format!("branch.{name}.remote"), "o"]);
    }
    temp
}

/// What the lines of every reflog say, every `HEAD`, every branch and every section of a branch.
fn left(root: &Path) -> Vec<String> {
    let dir = root.join("r/.git");
    let mut all = vec![
        run("git", &root.join("r"), &["for-each-ref"]).1,
        run(
            "git",
            &root.join("r"),
            &["config", "--get-regexp", "^branch"],
        )
        .1,
    ];
    for of in ["", "worktrees/v/", "worktrees/w/"] {
        for file in ["HEAD", "logs/HEAD"] {
            let text = fs::read_to_string(dir.join(of).join(file));
            all.push(format!("{of}{file}\n{}", text.unwrap_or_default()));
        }
    }
    for name in [
        "main", "l", "other", "new", "l2/new", "l/new", "main/x", "a",
    ] {
        let text = fs::read_to_string(dir.join("logs/refs/heads").join(name));
        all.push(format!("{name}\n{}", text.unwrap_or_default()));
    }
    all
}

/// Every row of `rows`, a directory and what `branch` gets, after `before`: exit code and
/// everything that is left are those of git. The messages are returned.
fn as_git(before: impl Fn(&Path), rows: &[(&str, &[&str])]) -> Vec<String> {
    let mut messages = Vec::new();
    for (tree, args) in rows {
        let args = [&["branch"], *args].concat();
        let [arks, git] = [ARKS, "git"].map(|program| {
            let temp = repository();
            before(temp.path());
            let (code, said) = run(program, &temp.path().join(tree), &args);
            ((code, left(temp.path())), said)
        });
        assert_eq!(arks.0, git.0, "{args:?} in {tree}: {}", arks.1);
        messages.push(arks.1);
    }
    messages
}

const ROWS: &[(&str, &[&str])] = &[
    ("r", &["-m", "l", "new"]),
    ("r", &["-m", "l", "l2/new"]),
    ("r", &["-M", "l", "other"]),
    ("r", &["-M", "l", "l"]),
    ("r", &["-m", "main", "new"]),
    ("r", &["-m", "new"]),
    ("w", &["-m", "new"]),
    ("w", &["-m", "main", "new"]),
    ("r", &["-c", "l", "new"]),
    ("r", &["-C", "l", "other"]),
    ("r", &["-C", "l", "l"]),
    ("r", &["-m", "l", "l/new"]),
    ("w", &["-m", "l/new"]),
    ("r", &["-m", "main", "main/x"]),
    ("r", &["-c", "l", "l/new"]),
];

#[test]
fn every_head_that_has_the_branch_goes_with_it() {
    as_git(|_| (), ROWS);
}

#[test]
fn a_reflog_is_made_where_the_setting_asks_for_it() {
    let set = |value: &'static str| {
        move |root: &Path| {
            let r = root.join("r");
            git(&r, &["config", "core.logAllRefUpdates", value]);
            fs::remove_file(r.join(".git/logs/refs/heads/l")).unwrap();
            fs::remove_file(r.join(".git/worktrees/w/logs/HEAD")).unwrap();
        }
    };
    for value in ["false", "true", "always"] {
        as_git(set(value), &[ROWS[0], ROWS[2], ROWS[4], ROWS[8], ROWS[9]]);
    }
}

#[test]
fn a_branch_without_a_commit_is_renamed_in_its_work_tree() {
    let in_w = |root: &Path| git(&root.join("w"), &["symbolic-ref", "HEAD", "refs/heads/u"]);
    let rows: &[(&str, &[&str])] = &[
        ("r", &["-m", "u", "new"]),
        ("w", &["-m", "new"]),
        ("r", &["-M", "u", "other"]),
        ("r", &["-m", "u", "other"]),
        ("r", &["-c", "u", "new"]),
        ("r", &["-m", "none", "new"]),
    ];
    let said = as_git(in_w, rows);
    assert_eq!(said[4], "fatal: no commit on branch 'u' yet\n");
}

#[test]
fn a_locked_head_keeps_its_branch_and_the_settings_stay() {
    let lock = |root: &Path| fs::write(root.join("r/.git/worktrees/w/HEAD.lock"), "").unwrap();
    for said in as_git(lock, &ROWS[..2]) {
        assert!(said.contains("error: cannot lock ref 'HEAD': "), "{said}");
        assert!(said.contains("/w is not updated\nfatal: branch renamed to "));
        assert!(said.ends_with(", but HEAD is not updated\n"), "{said}");
    }
}

#[test]
fn a_rename_that_cannot_be_done_leaves_everything() {
    for file in ["refs/heads/main", "refs/heads/new"] {
        let lock = format!("r/.git/{file}.lock");
        let lock = |root: &Path| fs::write(root.join(&lock), "").unwrap();
        for said in as_git(lock, &[("r", &["-m", "main", "new"])]) {
            assert!(said.ends_with("\nfatal: branch rename failed\n"), "{said}");
        }
    }
}

#[test]
fn a_locked_configuration_stops_only_the_settings() {
    let lock = |root: &Path| fs::write(root.join("r/.git/config.lock"), "").unwrap();
    as_git(lock, &ROWS[..5]);
}

#[test]
fn a_branch_that_is_rebased_or_bisected_is_not_renamed_or_copied() {
    let rebased = |root: &Path| {
        let w = root.join("w");
        git(&w, &["checkout", "-q", "other"]);
        fs::write(w.join("f"), "three\n").unwrap();
        git(&w, &["commit", "-q", "-a", "-m", "three"]);
        assert_eq!(run("git", &w, &["rebase", "-q", "main"]).0, 1);
    };
    let bisected = |root: &Path| {
        let w = root.join("w");
        git(&w, &["checkout", "-q", "other"]);
        git(&w, &["bisect", "start"]);
        git(&w, &["checkout", "-q", "--detach", "main"]);
    };
    let rows = ON_OTHER;
    let said = as_git(rebased, rows);
    assert!(said[1].starts_with("fatal: branch refs/heads/other is being rebased at "));
    let said = as_git(bisected, rows);
    assert!(said[1].starts_with("fatal: branch refs/heads/other is being bisected at "));
    assert!(said[4].ends_with("' for bisect\n"), "{}", said[4]);

    // Measured: with a branch in `HEAD` the branch of the rebase is free, but not to be deleted.
    let left = |root: &Path| {
        rebased(root);
        git(&root.join("w"), &["checkout", "-q", "-f", "-b", "third"]);
    };
    let started = |root: &Path| {
        git(&root.join("w"), &["checkout", "-q", "other"]);
        git(&root.join("w"), &["bisect", "start"]);
        git(&root.join("w"), &["bisect", "good", "HEAD"]);
    };
    as_git(left, rows);
    as_git(started, rows);
}

const ON_OTHER: &[(&str, &[&str])] = &[
    ("r", &["-m", "other", "new"]),
    ("r", &["-c", "other", "new"]),
    ("w", &["-C", "other", "new"]),
    ("r", &["-M", "other", "other"]),
    ("r", &["-D", "other"]),
];

/// git 2.43.0 deletes the branch and writes it again, with a line in the reflog of `HEAD`;
/// 2.56.1 leaves everything.
#[test]
fn a_lock_that_the_deletion_needs_stops_the_rename() {
    for file in ["HEAD", "packed-refs"] {
        let temp = repository();
        fs::write(temp.path().join(format!("r/.git/{file}.lock")), "").unwrap();
        let before = left(temp.path());
        let args = ["branch", "-m", "main", "new"];
        let (code, said) = run(ARKS, &temp.path().join("r"), &args);
        assert_eq!((code, left(temp.path())), (128, before), "{file}: {said}");
        let end = "\nerror: unable to delete old refs/heads/main\nfatal: branch rename failed\n";
        assert!(said.ends_with(end), "{file}: {said}");
    }
}

#[test]
fn a_replaced_branch_stays_when_the_rename_fails() {
    let lock = |root: &Path| fs::write(root.join("r/.git/packed-refs.lock"), "").unwrap();
    for said in as_git(lock, &[ROWS[0], ROWS[2]]) {
        assert!(said.contains("/packed-refs.lock': File exists."), "{said}");
        assert!(said.contains("\nerror: unable to delete old refs/heads/l\n"));
    }
}

#[test]
fn one_name_can_be_a_directory_of_the_other() {
    let branches = |more: &'static [&'static [&'static str]]| {
        move |root: &Path| more.iter().for_each(|args| git(&root.join("r"), args))
    };
    let row: &[(&str, &[&str])] = &[("r", &["-m", "a/b", "a"])];
    as_git(branches(&[&["branch", "a/b"]]), row);
    as_git(
        branches(&[&["branch", "a/b"], &["pack-refs", "--all"]]),
        row,
    );
    // Another branch stands in the way, and the old one comes back.
    let said = as_git(branches(&[&["branch", "a/b"], &["branch", "a/c"]]), row);
    assert!(
        said[0].ends_with("\nfatal: branch rename failed\n"),
        "{}",
        said[0]
    );
}

#[test]
fn a_symbolic_ref_is_not_renamed_and_the_branch_behind_it_is() {
    let symbolic = |root: &Path| {
        git(
            &root.join("r"),
            &["symbolic-ref", "refs/heads/s", "refs/heads/l"],
        );
    };
    let rows: &[(&str, &[&str])] = &[("r", &["-m", "s", "new"]), ("r", &["-c", "s", "new"])];
    let said = as_git(symbolic, rows);
    let [rename, copy] = ["renaming", "copying"]
        .map(|what| format!("error: refname refs/heads/s is a symbolic ref, {what} it is not"));
    assert!(said[0].starts_with(&rename), "{}", said[0]);
    assert!(said[1].starts_with(&copy), "{}", said[1]);
    let on_it = |root: &Path| {
        symbolic(root);
        fs::write(root.join("r/.git/HEAD"), "ref: refs/heads/s\n").unwrap();
    };
    as_git(on_it, &[("r", &["-m", "new"])]);
}

#[test]
fn a_ref_that_cannot_be_read_is_no_branch_without_a_commit() {
    let broken = |root: &Path| fs::write(root.join("r/.git/refs/heads/l"), "x\n").unwrap();
    let rows = &[("r", &["-m", "l", "new"][..]), ("r", &["-c", "l", "new"])];
    for said in as_git(broken, rows) {
        assert_eq!(said, "fatal: no branch named 'l'\n");
    }
    let said = as_git(broken, &[("w", &["-m", "new"])]);
    assert_eq!(said[0], "fatal: failed to resolve HEAD as a valid ref\n");
}

#[test]
fn a_work_tree_that_is_not_known_keeps_its_head() {
    let lost = |root: &Path| {
        let admin = root.join("r/.git/worktrees/v");
        fs::remove_file(admin.join("gitdir")).unwrap();
        fs::write(admin.join("HEAD.lock"), "").unwrap();
    };
    as_git(lost, &ROWS[..1]);
}

#[test]
fn a_name_that_begins_like_a_ref_is_taken_as_it_is() {
    let twice = |root: &Path| {
        git(&root.join("r"), &["branch", "refs/heads/l"]);
        git(
            &root.join("r"),
            &["config", "branch.refs/heads/l.remote", "q"],
        );
    };
    let rows: &[(&str, &[&str])] = &[
        ("r", &["-D", "refs/heads/l"]),
        ("r", &["-D", "refs/heads/other"]),
        ("r", &["-D", "refs/heads/refs/heads/l"]),
        ("r", &["-m", "refs/heads/l", "new"]),
        ("r", &["-m", "refs/heads/other", "new"]),
        ("r", &["-c", "l", "refs/heads/other"]),
        ("r", &["refs/heads/other"]),
        ("r", &["-f", "refs/heads/l", "other"]),
    ];
    let said = as_git(twice, rows);
    assert_eq!(said[1], "error: branch 'refs/heads/other' not found\n");
}
