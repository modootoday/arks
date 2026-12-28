//! A ref that a command deletes, wherever it is stored.

use crate::error::{CliError, CliResult};
use arks_refs::RefsError;
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::fs;

/// Delete the ref `name`; it need not exist. Its reflog stays.
///
/// The store takes the lock of `packed-refs` before it reads the file. Without it, the refs
/// that another program packs in between would be lost, because it removes their files.
pub(crate) fn delete_ref_any(repo: &mut Repository, name: &str) -> CliResult<()> {
    let gone = repo.refs_mut().delete(name, None);
    gone.map_err(|e| not_deleted(repo, name, e))
}

/// Why the ref `name` could not be deleted, in the words of git where a lock is the reason.
pub(crate) fn not_deleted(repo: &Repository, name: &str, e: RefsError) -> CliError {
    match e {
        RefsError::LockFailed(why) => {
            let locks = repo.common_dir();
            let packed = locks.join("packed-refs.lock");
            let own = locks.join(format!("{name}.lock"));
            if why.contains("packed-refs.lock") {
                CliError::Msg(format!(
                    "Unable to create '{}': File exists.",
                    packed.display()
                ))
            } else {
                CliError::Msg(format!(
                    "cannot lock ref '{name}': Unable to create '{}': File exists.",
                    own.display()
                ))
            }
        }
        other => other.into(),
    }
}

/// Delete the ref `name` and its reflog, as git does for a ref that the user removes.
pub(crate) fn delete_ref_and_log(repo: &mut Repository, name: &str) -> CliResult<()> {
    delete_ref_any(repo, name)?;
    delete_log(repo, name);
    Ok(())
}

/// Delete the reflog of the ref `name`, which is gone.
pub(crate) fn delete_log(repo: &Repository, name: &str) {
    let logs = repo.common_dir().join("logs");
    let log = logs.join(name);
    if fs::remove_file(&log).is_ok() {
        // Directories that are empty now, up to `logs/refs/<kind>`.
        let kind = name
            .split('/')
            .take(2)
            .fold(logs, |dir, part| dir.join(part));
        let above = log.ancestors().skip(1).take_while(|dir| *dir != kind);
        for dir in above {
            if fs::remove_dir(dir).is_err() {
                break;
            }
        }
    }
}

/// Delete a ref for `fetch --prune` and `remote`, which name a failure so.
pub(crate) fn delete_stale_ref(repo: &mut Repository, name: &str) -> CliResult<()> {
    delete_ref_and_log(repo, name).map_err(not_deleted_stale)
}

/// Delete all of `names`, or none of them when one is locked.
pub(crate) fn delete_stale_refs(repo: &mut Repository, names: &BTreeSet<String>) -> CliResult<()> {
    let gone = repo.refs_mut().delete_all(names);
    gone.map_err(|(name, e)| match not_deleted(repo, &name, e) {
        CliError::Msg(why) if names.len() == 1 => {
            CliError::Msg(format!("could not delete reference {name}: {why}"))
        }
        why => not_deleted_stale(why),
    })?;
    for name in names {
        delete_log(repo, name);
    }
    Ok(())
}

fn not_deleted_stale(e: CliError) -> CliError {
    match e {
        CliError::Msg(why) => CliError::Msg(format!("could not delete references: {why}")),
        other => other,
    }
}

/// Delete the old name of a ref for `remote rename`. Its reflog stays: git moves it to the new
/// name, so it must not be lost.
pub(crate) fn delete_renamed_ref(repo: &mut Repository, name: &str) -> CliResult<()> {
    delete_ref_any(repo, name).map_err(|e| {
        let why = format!("error: renaming remote references failed: {e}");
        CliError::Exit(128, why)
    })
}

/// Delete the ref here that follows a branch which a push has deleted. The push is done, so
/// a failure is only told.
pub(crate) fn delete_followed_ref(repo: &mut Repository, name: &str) {
    if let Err(e) = delete_ref_and_log(repo, name) {
        eprintln!("error: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, script: &str) -> String {
        let out = Command::new("sh")
            .args(["-ec", script])
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "{script}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    const REFS: &str = "git for-each-ref --format='%(refname)'";

    /// `packed-refs` changes while its lock is held by another program, as when
    /// `git pack-refs` runs: the delete waits for the lock and works on the new content.
    #[test]
    fn a_ref_that_is_packed_meanwhile_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path();
        git(
            dir,
            "git init -q -b main .; git commit -q --allow-empty -m c; git branch old; git pack-refs --all; git branch new",
        );
        let mut repo = Repository::discover(dir).unwrap();
        let store = dir.join(".git");
        let lock = store.join("packed-refs.lock");
        fs::write(&lock, "").unwrap();
        std::thread::scope(|threads| {
            let other = threads.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(100));
                // What `pack-refs --all --prune` does under its lock.
                let packed = fs::read_to_string(store.join("packed-refs")).unwrap();
                let new = fs::read_to_string(store.join("refs/heads/new")).unwrap();
                let text = format!("{packed}{} refs/heads/z-new\n", new.trim());
                fs::write(&lock, text).unwrap();
                fs::rename(&lock, store.join("packed-refs")).unwrap();
                fs::remove_file(store.join("refs/heads/new")).unwrap();
            });
            delete_ref_any(&mut repo, "refs/heads/old").unwrap();
            other.join().unwrap();
        });
        assert_eq!(git(dir, REFS), "refs/heads/main\nrefs/heads/z-new\n");
    }

    #[test]
    fn a_ref_is_deleted_wherever_it_is() {
        for format in ["", "--ref-format=reftable"] {
            for pack in ["git pack-refs --all", ":"] {
                let tmp = tempfile::TempDir::new().unwrap();
                let dir = tmp.path();
                if !format.is_empty() && !git(dir, "git init -h 2>&1 || :").contains("ref-format") {
                    continue;
                }
                git(
                    dir,
                    &format!(
                        "git init -q -b main {format} .; git commit -q --allow-empty -m c; git branch d/old; git branch new; {pack}"
                    ),
                );
                let mut repo = Repository::discover(dir).unwrap();
                delete_ref_and_log(&mut repo, "refs/heads/d/old").unwrap();
                delete_ref_and_log(&mut repo, "refs/heads/not-there").unwrap();
                let all = ["refs/heads/d/a", "refs/heads/d/b"].map(String::from);
                git(dir, &format!("git branch d/a; {pack}; git branch d/b"));
                let mut repo = Repository::discover(dir).unwrap();
                delete_stale_refs(&mut repo, &BTreeSet::from(all)).unwrap();
                assert_eq!(git(dir, REFS), "refs/heads/main\nrefs/heads/new\n");
                assert!(!dir.join(".git/logs/refs/heads/d").exists());
                assert!(dir.join(".git/logs/refs/heads").exists() || !format.is_empty());
            }
        }
    }
}
