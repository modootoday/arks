//! `am --skip` and `--abort` give up what is staged.
//!
//! Cite: <https://git-scm.com/docs/git-am>.

use crate::cmd::merge_engine::edited;
use crate::cmd::merge_reset::{Asks, merge_reset_tree};
use crate::cmd::working_tree::stat_entry;
use crate::error::CliResult;
use crate::util::{read_index, write_index};
use arks_index::IndexEntry;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// The index becomes `target`, and so do the files that differ. An edit in one of these is
/// refused before anything changes; the other edits stay.
pub(crate) fn clean_index(repo: &Repository, work: &Path, target: &Oid) -> CliResult<()> {
    let _lock = crate::index_lock::keep(repo)?;
    refresh(repo, work)?;
    merge_reset_tree(repo, work, target, Asks::Merge, "failed to clean index")
}

/// Unlike `reset --merge`, `am` looks first whether a file with another time is really edited.
/// Measured with git 2.43.0 and 2.56.1.
fn refresh(repo: &Repository, work: &Path) -> CliResult<()> {
    let mut index = read_index(repo)?;
    let mut is_new = false;
    for e in &mut index.entries {
        if e.stage() != 0 || e.mode == 0o160000 || e.is_skip_worktree() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(work.join(&e.path)) else {
            continue;
        };
        let fresh = IndexEntry {
            mode: e.mode,
            flags: e.flags,
            flags_extended: e.flags_extended,
            ..stat_entry(&e.path, e.oid, &meta)
        };
        if fresh != *e && !meta.is_dir() && !edited(repo, work, e)? {
            *e = fresh;
            is_new = true;
        }
    }
    if is_new {
        write_index(repo, &index)?;
    }
    Ok(())
}
