//! Tracked files with changes of the user.

use crate::cmd::attr::EolConfig;
use crate::cmd::core::apply_clean_filter;
use crate::cmd::shared::read_link_git_bytes;
use crate::error::CliResult;
use arks_index::IndexEntry;
use arks_object::{ObjectKind, RawObject};
use arks_repo::Repository;
use std::fs;
use std::path::Path;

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
