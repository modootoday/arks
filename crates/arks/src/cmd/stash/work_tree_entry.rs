//! The state of a tracked path in the work tree, as `git stash push` records it.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (DISCUSSION: `W` "records the state of the
//! working tree").

use super::put;
use crate::cmd::attr::EolConfig;
use crate::cmd::file_record::FileRecords;
use crate::cmd::shared::{file_mode, read_link_git_bytes};
use crate::error::{CliError, CliResult};
use arks_index::{CE_INTENT_TO_ADD, IndexEntry};
use arks_object::{ObjectKind, RawObject};
use arks_repo::Repository;
use std::fs;
use std::path::Path;

pub(super) struct Found {
    /// `None` when there is no file.
    pub(super) entry: Option<IndexEntry>,
    /// The index or the work tree differs from `HEAD`.
    pub(super) changed: bool,
    /// The change is only that a file or a link stands in the place of a submodule.
    pub(super) beside: bool,
}

/// `staged_change` says that the entry `e` differs from `HEAD`.
pub(super) fn work_tree_entry(
    repo: &mut Repository,
    work: &Path,
    e: &IndexEntry,
    staged_change: bool,
    eol_cfg: &EolConfig,
    records: FileRecords,
    (check_filemode, check_symlinks): (bool, bool),
) -> CliResult<Found> {
    let found = |entry, changed, beside| {
        Ok(Found {
            entry,
            changed,
            beside,
        })
    };
    let abs = work.join(&e.path);
    let Ok(meta) = fs::symlink_metadata(&abs) else {
        return found(None, true, false);
    };
    let mut ent = e.clone();
    if meta.file_type().is_symlink() {
        let bytes = read_link_git_bytes(&abs)?;
        ent.size = bytes.len().min(u32::MAX as usize) as u32;
        ent.oid = put(repo, ObjectKind::Blob, bytes)?;
        ent.mode = 0o120000;
        let changed = staged_change || ent.oid != e.oid || ent.mode != e.mode;
        return found(Some(ent), changed, e.mode == 0o160000 && !staged_change);
    }
    let file_for_submodule = e.mode == 0o160000
        && meta.is_file()
        && crate::cmd::submodule_state::in_directories(work, &e.path);
    if e.mode == 0o160000 && !file_for_submodule {
        return found(Some(ent), staged_change, false);
    }
    if !meta.is_file() {
        return found(None, false, false);
    }
    let replaced_by_file = file_for_submodule || (check_symlinks && e.mode == 0o120000);
    if replaced_by_file || !records.hold(e, &meta) {
        let raw = fs::read(&abs)?;
        let bytes = if e.mode == 0o120000 && !check_symlinks {
            raw.clone()
        } else {
            eol_cfg
                .normalize_checkin_for_entry(repo, work, &e.path, Some(&e.oid), &raw)
                .into_owned()
        };
        ent.size = raw.len().min(u32::MAX as usize) as u32;
        ent.oid = put(repo, ObjectKind::Blob, bytes)?;
    }
    if replaced_by_file {
        ent.mode = if check_filemode {
            file_mode(&meta)
        } else {
            0o100644
        };
    } else if check_filemode && e.mode != 0o120000 {
        // chmod updates st_mode/ctime without changing mtime or size, so mode
        // must be checked even when the content is not read.
        ent.mode = file_mode(&meta);
    }
    // Other line ends can be the same content: git makes an entry for them too.
    let other_size = FileRecords::has_other_size(e, &meta);
    let changed = staged_change || other_size || ent.oid != e.oid || ent.mode != e.mode;
    found(Some(ent), changed, file_for_submodule && !staged_change)
}

/// An entry for a file that the index does not know, to be read by [`work_tree_entry`].
pub(super) fn new_entry(repo: &Repository, work: &Path, path: &str) -> Option<IndexEntry> {
    let meta = fs::symlink_metadata(work.join(path)).ok()?;
    let empty = RawObject::new(ObjectKind::Blob, Vec::new()).oid(repo.object_format());
    let mut e = crate::cmd::working_tree::stat_entry(path, empty.ok()?, &meta);
    e.mode = 0o100644;
    // Its content has to be read.
    e.mtime_sec = 0;
    e.size = u32::MAX;
    Some(e)
}

/// Git makes no entry while a file is there that `add -N` only announced, selected or not.
/// Measured with git 2.43.0 and 2.56.1.
pub(super) fn refuse_later_files(work: &Path, entries: &[IndexEntry]) -> CliResult<()> {
    let later = |e: &&IndexEntry| e.flags_extended.unwrap_or(0) & CE_INTENT_TO_ADD != 0;
    let there = |e: &&IndexEntry| work.join(&e.path).symlink_metadata().is_ok();
    match entries.iter().filter(later).find(there) {
        Some(e) => Err(CliError::Exit(
            128,
            format!(
                "error: Entry '{}' not uptodate. Cannot merge.\nCannot save the current worktree state",
                e.path
            ),
        )),
        None => Ok(()),
    }
}
