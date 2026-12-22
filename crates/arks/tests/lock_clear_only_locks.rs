//! `arks lock clear <path>` deletes the named file, so it accepts only a `*.lock` file
//! below the git directory or the common directory of the repository.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-global-config"))
        .env("GIT_AUTHOR_NAME", "Lock Test")
        .env("GIT_AUTHOR_EMAIL", "locktest@example.com")
        .env("GIT_COMMITTER_NAME", "Lock Test")
        .env("GIT_COMMITTER_EMAIL", "locktest@example.com")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn ok_arks(dir: &Path, args: &[&str]) -> String {
    let out = run_arks(dir, args);
    assert!(out.status.success(), "arks {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repository with one commit in `<tmp>/repo`.
fn new_repo(tmp: &TempDir) -> PathBuf {
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("sub")).unwrap();
    ok_arks(&repo, &["init", "-b", "main"]);
    ok_arks(&repo, &["commit", "--allow-empty", "-m", "c1"]);
    repo
}

fn clear(dir: &Path, path: &str) -> Output {
    run_arks(dir, &["lock", "clear", "--stale", "--force-stale", path])
}

fn assert_cleared(dir: &Path, path: &str) {
    let out = clear(dir, path);
    assert!(out.status.success(), "{path}: {out:?}");
    assert!(fs::symlink_metadata(dir.join(path)).is_err(), "{path}");
}

/// The command fails, says that it removed nothing, and `path` is still there.
fn assert_refused(dir: &Path, path: &str, why: &str) {
    let before = fs::read(dir.join(path)).ok();
    let out = clear(dir, path);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "{path} must be refused");
    assert!(err.contains(why), "{path}: {err}");
    assert!(err.contains("nothing was removed"), "{path}: {err}");
    assert!(fs::symlink_metadata(dir.join(path)).is_ok(), "{path}");
    assert_eq!(fs::read(dir.join(path)).ok(), before, "{path}");
}

const NAME: &str = "ends in `.lock`";
const PLACE: &str = "not in the git directory";

#[test]
fn locks_of_the_repository_are_cleared() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = new_repo(&tmp);
    fs::create_dir_all(repo.join(".git/reftable")).unwrap();
    for name in [
        "refs/heads/main.lock",
        "HEAD.lock",
        "packed-refs.lock",
        "index.lock",
        "config.lock",
        "reftable/tables.list.lock",
    ] {
        let lock = repo.join(".git").join(name);
        fs::write(&lock, "").unwrap();
        assert_cleared(&repo, &format!(".git/{name}"));
        fs::write(&lock, "").unwrap();
        assert_cleared(&repo, lock.to_str().unwrap());
        fs::write(&lock, "").unwrap();
        assert_cleared(&repo.join("sub"), &format!("../.git/{name}"));
        fs::write(&lock, "").unwrap();
        assert_cleared(
            lock.parent().unwrap(),
            lock.file_name().unwrap().to_str().unwrap(),
        );
    }
}

#[test]
fn lock_of_a_linked_worktree_is_cleared_from_both_sides() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = new_repo(&tmp);
    let linked = tmp.path().join("linked");
    ok_arks(
        &repo,
        &["worktree", "add", "-b", "side", linked.to_str().unwrap()],
    );
    let lock = repo.join(".git/worktrees/linked/HEAD.lock");
    let shared = repo.join(".git/refs/heads/main.lock");
    for dir in [&linked, &repo] {
        for file in [&lock, &shared] {
            fs::write(file, "").unwrap();
            assert_cleared(dir, file.to_str().unwrap());
        }
    }
}

#[test]
fn files_that_are_not_locks_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = new_repo(&tmp);
    let outside = tmp.path().join("notes.txt");
    fs::write(&outside, "keep").unwrap();
    // A dead process id in the content does not make a file a lock.
    fs::write(repo.join(".git/description"), format!("{}\n", u32::MAX - 1)).unwrap();
    assert_refused(&repo, ".git/HEAD", NAME);
    assert_refused(&repo, ".git/refs/heads/main", NAME);
    assert_refused(&repo, ".git/description", NAME);
    assert_refused(&repo, ".git/refs/heads", NAME);
    assert_refused(&repo, "../notes.txt", NAME);
    assert_refused(&repo, outside.to_str().unwrap(), NAME);

    fs::create_dir(repo.join(".git/dir.lock")).unwrap();
    assert_refused(&repo, ".git/dir.lock", "directory");
}

#[test]
fn lock_files_outside_the_git_directory_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = new_repo(&tmp);
    let outside = tmp.path().join("x.lock");
    fs::write(&outside, "keep").unwrap();
    fs::write(repo.join("Cargo.lock"), "keep").unwrap();
    assert_refused(&repo, "Cargo.lock", PLACE);
    assert_refused(&repo, "../x.lock", PLACE);
    assert_refused(&repo, outside.to_str().unwrap(), PLACE);
    assert_refused(&repo, ".git/../Cargo.lock", PLACE);
    assert_refused(&repo, ".git/refs/../../../x.lock", PLACE);
    // The name of the directory only starts like the git directory.
    fs::create_dir(repo.join(".github")).unwrap();
    fs::write(repo.join(".github/x.lock"), "keep").unwrap();
    assert_refused(&repo, ".github/x.lock", PLACE);
}

#[cfg(unix)]
#[test]
fn symbolic_links_do_not_lead_out_of_the_git_directory() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let repo = new_repo(&tmp);
    let elsewhere = tmp.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("x.lock"), "keep").unwrap();
    symlink(&elsewhere, repo.join(".git/out")).unwrap();
    assert_refused(&repo, ".git/out/x.lock", PLACE);

    // A link that is the lock itself goes; what it points to stays.
    for target in [
        elsewhere.join("x.lock"),
        elsewhere.clone(),
        tmp.path().join("gone"),
    ] {
        symlink(&target, repo.join(".git/x.lock")).unwrap();
        assert_cleared(&repo, ".git/x.lock");
    }
    assert_eq!(fs::read(elsewhere.join("x.lock")).unwrap(), b"keep");
}

#[test]
fn clear_without_a_path_removes_only_lock_files() {
    fn files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = new_repo(&tmp);
    fs::write(repo.join("Cargo.lock"), "keep").unwrap();
    fs::write(repo.join(".git/x.lock.bak"), "keep").unwrap();
    fs::write(repo.join(".git/lock"), "keep").unwrap();
    let mut before = Vec::new();
    files(&repo, &mut before);
    let locks = [".git/HEAD.lock", ".git/refs/heads/main.lock"].map(|l| repo.join(l));
    for lock in &locks {
        fs::write(lock, "").unwrap();
    }
    ok_arks(&repo, &["lock", "clear", "--stale", "--force-stale"]);
    let mut after = Vec::new();
    files(&repo, &mut after);
    before.sort();
    after.sort();
    assert_eq!(before, after);
}
