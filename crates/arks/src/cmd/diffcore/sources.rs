//! Diff sides read from the index and the work tree.
//!
//! As in git, plumbing (`diff-files`, `diff-index` without `--cached`)
//! does not refresh the index: a work-tree file whose stat data differs
//! from its index entry is reported with the all-zero object id. Porcelain
//! `diff` hashes such files and drops those whose content is unchanged.
//!
//! Primary: <https://git-scm.com/docs/git-diff-files>,
//! <https://git-scm.com/docs/git-diff-index>.

use super::{MODE_GITLINK, MODE_LINK, Side};
use crate::error::CliResult;
use crate::util::read_index;
use arks_index::IndexEntry;
use arks_object::{ObjectKind, RawObject};
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// Stage-0 index entries by path, plus the unmerged paths.
pub fn index_entries(
    repo: &Repository,
) -> CliResult<(BTreeMap<String, IndexEntry>, BTreeSet<String>)> {
    let mut map = BTreeMap::new();
    let mut unmerged = BTreeSet::new();
    for e in read_index(repo)?.entries {
        if e.stage() == 0 {
            map.insert(e.path.clone(), e);
        } else {
            unmerged.insert(e.path.clone());
        }
    }
    Ok((map, unmerged))
}

pub fn index_side(e: &IndexEntry) -> Side {
    Side::blob(&e.path, e.mode, e.oid)
}

/// git `ie_match_stat` (core.checkStat=default).
pub(crate) fn stat_clean(e: &IndexEntry, meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        e.size == meta.len().min(u32::MAX as u64) as u32
            && e.mtime_sec == meta.mtime() as u32
            && e.mtime_nsec == meta.mtime_nsec() as u32
            && e.ctime_sec == meta.ctime() as u32
            && e.ctime_nsec == meta.ctime_nsec() as u32
            && e.ino == meta.ino() as u32
            && e.uid == meta.uid()
            && e.gid == meta.gid()
    }
    #[cfg(not(unix))]
    {
        crate::cmd::shared::index_stat_matches(e, meta)
    }
}

/// git `ie_match_stat` (core.checkStat=default) with optional racy-git guard.
pub(crate) fn stat_clean_with_mtime(
    e: &IndexEntry,
    meta: &fs::Metadata,
    index_mtime: Option<(u32, u32)>,
) -> bool {
    if !stat_clean(e, meta) {
        return false;
    }
    if let Some((idx_s, idx_ns)) = index_mtime {
        if (e.mtime_sec, e.mtime_nsec) >= (idx_s, idx_ns) {
            return false;
        }
    }
    true
}

/// Fast path for index-vs-worktree diff: returns `Ok(None)` when the working-tree
/// entry matches the index entry without allocating `Side` or cloning `e.path`.
/// Returns `Ok(Some(None))` when deleted on disk, or `Ok(Some(Some(side)))` when modified.
pub fn worktree_side_if_changed(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Option<Side>>> {
    let index_mtime = crate::cmd::shared::index_file_mtime(repo);
    worktree_side_if_changed_at(repo, work, false, e, refresh, index_mtime)
}

/// Same as [`worktree_side_if_changed`], using relative `Path::new(&e.path)` when
/// `cwd_is_work` is true to avoid per-entry `PathBuf` allocations and extra VFS lookups.
pub fn worktree_side_if_changed_at(
    repo: &Repository,
    work: &Path,
    cwd_is_work: bool,
    e: &IndexEntry,
    refresh: bool,
    index_mtime: Option<(u32, u32)>,
) -> CliResult<Option<Option<Side>>> {
    let meta = if cwd_is_work {
        fs::symlink_metadata(Path::new(&e.path))
    } else {
        fs::symlink_metadata(work.join(&e.path))
    };
    let Ok(meta) = meta else {
        return Ok(Some(None));
    };
    if e.mode == MODE_GITLINK {
        return Ok(None);
    }
    if meta.is_dir() {
        return Ok(Some(None));
    }
    let mode = if meta.file_type().is_symlink() {
        MODE_LINK
    } else {
        crate::cmd::shared::file_mode(&meta)
    };
    if stat_clean_with_mtime(e, &meta, index_mtime) && mode == e.mode {
        return Ok(None);
    }
    let abs = work.join(&e.path);
    let mut side = Side {
        path: e.path.clone(),
        mode,
        oid: None,
        work: Some(abs.clone()),
    };
    if refresh {
        let bytes = if mode == MODE_LINK {
            fs::read_link(&abs)?
                .to_string_lossy()
                .into_owned()
                .into_bytes()
        } else {
            fs::read(&abs)?
        };
        let oid = RawObject::new(ObjectKind::Blob, bytes).oid(repo.object_format())?;
        if oid == e.oid {
            if mode == e.mode {
                return Ok(None);
            }
            side.oid = Some(oid);
            side.work = None;
        }
    }
    Ok(Some(Some(side)))
}

/// Work-tree side of an index entry (`None`: file gone). With `refresh`,
/// stat-dirty files are hashed and keep the index id when unchanged.
pub fn worktree_side(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Side>> {
    match worktree_side_if_changed(repo, work, e, refresh)? {
        None => Ok(Some(index_side(e))),
        Some(changed) => Ok(changed),
    }
}

/// Flat `Side` map of a tree.
pub fn tree_sides(repo: &Repository, tree: &arks_oid::Oid) -> CliResult<BTreeMap<String, Side>> {
    Ok(super::flat_tree(repo, tree)?
        .into_iter()
        .map(|(p, (m, o))| {
            let s = Side::blob(&p, m, o);
            (p, s)
        })
        .collect())
}
