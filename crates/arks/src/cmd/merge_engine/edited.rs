//! Tracked files with changes of the user, in the way of a merge result.

use super::WorkOp;
use crate::cmd::attr::EolConfig;
use crate::cmd::core::apply_clean_filter;
use crate::cmd::shared::{index_file_mtime, index_stat_matches_clean, read_link_git_bytes};
use crate::error::{CliError, CliResult};
use arks_index::IndexEntry;
use arks_object::{ObjectKind, RawObject};
use arks_repo::Repository;
use std::collections::BTreeSet;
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
    let changed: BTreeSet<&str> = ops
        .iter()
        .filter_map(|op| match op {
            WorkOp::Write { ours, .. } if keep && *ours => None,
            WorkOp::Remove(path)
            | WorkOp::Merged { path, .. }
            | WorkOp::ConflictText { path, .. }
            | WorkOp::Conflict { path, .. }
            | WorkOp::Write { path, .. } => Some(path.as_str()),
        })
        .collect();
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
    let mut list = String::new();
    for e in &crate::util::read_index(repo)?.entries {
        if e.stage() == 0
            && changed.contains(e.path.as_str())
            && !stays(e)
            && touched(repo, work, e)?
        {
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

/// As `edited`, but a file with the size and time of its entry is not read.
pub(crate) fn touched(repo: &Repository, work: &Path, e: &IndexEntry) -> CliResult<bool> {
    let current = fs::symlink_metadata(work.join(&e.path)).is_ok_and(|m| {
        let same_mode = !mode_counts(repo) || crate::cmd::shared::file_mode(&m) == e.mode;
        m.is_file() && same_mode && index_stat_matches_clean(e, &m, index_file_mtime(repo))
    });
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
    if meta.is_dir() || (cfg!(unix) && link != (e.mode == 0o120000)) {
        return Ok(true);
    }
    if !link
        && e.mode != 0o120000
        && mode_counts(repo)
        && crate::cmd::shared::file_mode(&meta) != e.mode
    {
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
    let stored = EolConfig::load(repo.common_dir()).worktree_blob_oid(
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
    cfg!(unix)
        && arks_config::ConfigSet::load(Some(repo.common_dir()))
            .get_bool("core.filemode")
            .unwrap_or(true)
}
