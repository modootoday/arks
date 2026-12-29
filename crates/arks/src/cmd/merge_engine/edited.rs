//! Tracked files with changes of the user, in the way of a merge result.

use super::WorkOp;
use crate::cmd::attr::EolConfig;
use crate::cmd::core::apply_clean_filter;
use crate::cmd::entry_mode::stands_for_a_link;
use crate::cmd::file_record::FileRecords;
use crate::cmd::shared::read_link_git_bytes;
use crate::cmd::switch_tree::TreeFile;
use crate::error::{CliError, CliResult};
use arks_index::IndexEntry;
use arks_object::{ObjectKind, RawObject};
use arks_repo::Repository;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

/// Refuse, before anything is changed, to write over or remove a file that the
/// user edited.
/// Cite: <https://git-scm.com/docs/git-merge#_pre_merge_checks>
pub(super) fn refuse_edited(
    repo: &Repository,
    work: &Path,
    ops: &[WorkOp],
    keep: bool,
) -> CliResult<()> {
    let changed = super::records::paths_written(ops, keep);
    // A submodule that moves or goes: a directory or a file in its place is no edit of it.
    let moved: BTreeSet<&str> = ops
        .iter()
        .filter_map(|op| match op {
            WorkOp::Remove(path) => Some(path.as_str()),
            WorkOp::Write { path, side, .. } if side.mode == 0o160000 => Some(path.as_str()),
            _ => None,
        })
        .collect();
    let stays = |e: &IndexEntry| {
        let place = fs::symlink_metadata(work.join(&e.path));
        e.mode == 0o160000
            && moved.contains(e.path.as_str())
            && place.is_ok_and(|m| m.is_dir() || m.is_file())
    };
    // A file takes the place of a submodule: only something else above it is in the way.
    let files: BTreeSet<&str> = ops
        .iter()
        .filter_map(|op| match op {
            WorkOp::Write { path, side, .. } if side.mode != 0o160000 => Some(path.as_str()),
            _ => None,
        })
        .collect();
    let becomes_file = |e: &IndexEntry| e.mode == 0o160000 && files.contains(e.path.as_str());
    let is_blocked =
        |e: &IndexEntry| crate::cmd::replay_room::non_directory_parent(work, &e.path).is_some();
    let records = FileRecords::load(repo)?;
    let mut list = String::new();
    for e in &crate::util::read_index(repo)?.entries {
        if e.stage() != 0 || !changed.contains(&e.path) || stays(e) {
            continue;
        }
        let is_edited = match becomes_file(e) {
            true => is_blocked(e),
            false => {
                crate::cmd::marked::is_assumed_and_touched(repo, work, e, records)
                    || touched(repo, work, e, records)?
            }
        };
        if is_edited {
            list.push_str(&format!("\t{}\n", e.path));
        }
    }
    if list.is_empty() {
        return Ok(());
    }
    Err(CliError::Exit(
        1,
        format!(
            "error: Your local changes to the following files would be overwritten by merge:\n{list}Please commit your changes or stash them before you merge.\nAborting"
        ),
    ))
}

/// Does a merge leave the file at `path` alone? `sides` are the base, ours and theirs. It does
/// where their side has no change, and where they deleted a file that we changed; our version
/// stays in that conflict. An edit there is not in the way. Renames are not looked at:
/// [`refuse_edited`] sees what the merge writes.
pub(crate) fn stays(work: &Path, path: &str, sides: [&HashMap<String, TreeFile>; 3]) -> bool {
    let [base, ours, theirs] = sides.map(|side| side.get(path));
    if base == theirs && theirs.is_some() {
        return true;
    }
    if fs::symlink_metadata(work.join(path)).is_err() {
        return false;
    }
    if base == theirs {
        return true;
    }
    theirs.is_none() && ours.is_some_and(|ours| ours.mode != 0o160000) && ours != base
}

/// Do both sides change the file, each in its own way? `sides` are as for [`stays`]. The merge of
/// the lines can still give our version, which leaves an edit alone: only [`refuse_edited`] knows.
pub(crate) fn is_merged_by_lines(path: &str, sides: [&HashMap<String, TreeFile>; 3]) -> bool {
    let [base, ours, theirs] = sides.map(|side| side.get(path));
    let is_file = |side: Option<&TreeFile>| side.is_some_and(|f| f.mode & 0o170000 == 0o100000);
    [base, ours, theirs].into_iter().all(is_file) && base != ours && base != theirs
}

/// As `edited`, but a file that is unchanged by its record is not read.
pub(crate) fn touched(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    files: FileRecords,
) -> CliResult<bool> {
    let current = fs::symlink_metadata(work.join(&e.path))
        .is_ok_and(|m| m.is_file() && files.same_mode(e, &m) && files.hold(e, &m));
    Ok(!current && edited(repo, work, e)?)
}

/// Does the file differ from its entry, in content or mode? A file that is not
/// there does not. The file is read: its times do not count.
pub(crate) fn edited(repo: &Repository, work: &Path, e: &IndexEntry) -> CliResult<bool> {
    let abs = work.join(&e.path);
    let Ok(meta) = fs::symlink_metadata(&abs) else {
        return Ok(false);
    };
    if e.mode == 0o160000 {
        return Ok(!meta.is_dir());
    }
    let link = meta.file_type().is_symlink();
    if meta.is_dir()
        || (cfg!(unix) && link != (e.mode == 0o120000) && !stands_for_a_link(repo, e, &meta))
    {
        return Ok(true);
    }
    if !link
        && e.mode != 0o120000
        && mode_counts(repo)
        && crate::cmd::shared::file_mode(&meta) != e.mode
    {
        return Ok(true);
    }
    if FileRecords::has_other_size(e, &meta) {
        return Ok(true);
    }
    let differs = |bytes: Vec<u8>| -> CliResult<bool> {
        Ok(RawObject::new(ObjectKind::Blob, bytes).oid(repo.object_format())? != e.oid)
    };
    if link {
        return differs(read_link_git_bytes(&abs)?);
    }
    let raw = fs::read(&abs)?;
    let filtered = apply_clean_filter(work, &e.path, &raw)?;
    let stored = EolConfig::load(repo.git_dir()).worktree_blob_oid(
        repo,
        work,
        &e.path,
        Some(&e.oid),
        filtered.as_deref().unwrap_or(&raw),
    )?;
    // A merge writes the file as it is stored.
    Ok(stored != e.oid && differs(raw)?)
}

/// Does the mode of a work-tree file count (`core.fileMode`)?
pub(crate) fn mode_counts(repo: &Repository) -> bool {
    crate::cmd::shared::trust_filemode(repo)
}
