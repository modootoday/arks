//! An index of its own: for a dry run, a copy that takes what the command stages, and
//! for a commit of some paths the one that its `pre-commit` hook sees.
//!
//! Cite: <https://git-scm.com/docs/git-commit> (`--dry-run`).

use crate::error::{CliError, CliResult};
use arks_repo::{IndexStandIn, Repository};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PREFIX: &str = "arks-dry-run-index-";
/// A dry run that was killed leaves its copy behind. A later one removes it
/// when it is this old.
const LEFT_BEHIND: Duration = Duration::from_secs(24 * 60 * 60);

/// While this lives, commands of this process read and write the copy.
pub(super) struct DryRunIndex {
    copy: PathBuf,
    stand_in: Option<IndexStandIn>,
}

/// Git takes `index.lock` for every dry run, and stops when it is there.
pub(super) fn refuse_locked(repo: &Repository) -> CliResult<()> {
    if arks_index::index_lock_path(&repo.index_path()).exists() {
        return Err(index_is_locked(repo));
    }
    Ok(())
}

pub(super) fn index_is_locked(repo: &Repository) -> CliError {
    let lock = arks_index::index_lock_path(&repo.index_path());
    CliError::fatal(crate::index_lock::is_there(lock.display()))
}

impl DryRunIndex {
    pub(super) fn path(&self) -> &Path {
        &self.copy
    }

    /// Keep the file for the hooks; the commands of this process take the index again.
    pub(super) fn set_aside(&mut self) {
        self.stand_in = None;
    }

    pub(super) fn new(repo: &Repository) -> CliResult<Self> {
        remove_left_behind(repo.git_dir());
        Self::named(repo, &format!("{PREFIX}{}", std::process::id()))
    }

    /// The one for the hooks of a commit of some paths, with the name that git gives it.
    pub(super) fn of_paths(repo: &Repository) -> CliResult<Self> {
        let this = Self::named(repo, &format!("next-index-{}.lock", std::process::id()))?;
        arks_index::remove_with_index_locks(this.copy.clone());
        Ok(this)
    }

    fn named(repo: &Repository, name: &str) -> CliResult<Self> {
        let index = repo.index_path();
        let copy = repo.git_dir().join(name);
        let _ = fs::remove_file(&copy);
        let this = Self {
            copy: copy.clone(),
            stand_in: Some(IndexStandIn::new(index.clone(), copy.clone())),
        };
        if index.exists() {
            fs::copy(&index, &copy)?;
            // With the time of the index: young entries are known by it.
            let time = fs::metadata(&index)?.modified()?;
            let file = fs::File::options().write(true).open(&copy)?;
            file.set_modified(time)?;
        }
        Ok(this)
    }
}

impl Drop for DryRunIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(arks_index::index_lock_path(&self.copy));
        let _ = fs::remove_file(&self.copy);
    }
}

fn remove_left_behind(git_dir: &Path) {
    for entry in fs::read_dir(git_dir).into_iter().flatten().flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(PREFIX);
        let time = entry.metadata().and_then(|m| m.created().or(m.modified()));
        let age = time.ok().and_then(|t| t.elapsed().ok());
        if ours && age.is_some_and(|age| age > LEFT_BEHIND) {
            let _ = fs::remove_file(entry.path());
        }
    }
}
