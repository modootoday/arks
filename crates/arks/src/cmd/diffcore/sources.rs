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
use std::path::{Path, PathBuf};

/// Cached repository work-tree configuration shared across diff source checks.
#[derive(Clone, Debug)]
pub struct WorktreeSourceCtx {
    pub work: PathBuf,
    pub eol_cfg: crate::cmd::attr::EolConfig,
    pub check_filemode: bool,
    pub check_symlinks: bool,
    pub index_mtime: Option<(u32, u32)>,
}

impl WorktreeSourceCtx {
    pub fn load(repo: &Repository, work: &Path) -> Self {
        let common_dir = repo.common_dir();
        let eol_cfg = crate::cmd::attr::EolConfig::load(common_dir);
        let repo_cfg = arks_config::ConfigSet::load(Some(common_dir));
        let check_filemode = cfg!(unix) && repo_cfg.get_bool("core.filemode").unwrap_or(true);
        let check_symlinks = repo_cfg.get_bool("core.symlinks").unwrap_or(true);
        let index_mtime = crate::cmd::shared::index_file_mtime(repo);
        Self {
            work: work.to_path_buf(),
            eol_cfg,
            check_filemode,
            check_symlinks,
            index_mtime,
        }
    }
}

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
#[allow(dead_code)]
pub fn worktree_side_if_changed(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Option<Side>>> {
    let ctx = WorktreeSourceCtx::load(repo, work);
    worktree_side_if_changed_at_with_ctx(repo, &ctx, false, e, refresh, ctx.index_mtime)
}

/// Same as [`worktree_side_if_changed`], using relative `Path::new(&e.path)` when
/// `cwd_is_work` is true to avoid per-entry `PathBuf` allocations and extra VFS lookups.
#[allow(dead_code)]
pub fn worktree_side_if_changed_at(
    repo: &Repository,
    work: &Path,
    cwd_is_work: bool,
    e: &IndexEntry,
    refresh: bool,
    index_mtime: Option<(u32, u32)>,
) -> CliResult<Option<Option<Side>>> {
    let ctx = WorktreeSourceCtx::load(repo, work);
    worktree_side_if_changed_at_with_ctx(repo, &ctx, cwd_is_work, e, refresh, index_mtime)
}

/// Same as [`worktree_side_if_changed_at`], reusing a preloaded [`WorktreeSourceCtx`].
pub fn worktree_side_if_changed_at_with_ctx(
    repo: &Repository,
    ctx: &WorktreeSourceCtx,
    cwd_is_work: bool,
    e: &IndexEntry,
    refresh: bool,
    index_mtime: Option<(u32, u32)>,
) -> CliResult<Option<Option<Side>>> {
    let meta = if cwd_is_work {
        fs::symlink_metadata(Path::new(&e.path))
    } else {
        fs::symlink_metadata(ctx.work.join(&e.path))
    };
    let Ok(meta) = meta else {
        return Ok(Some(None));
    };
    if e.mode == MODE_GITLINK {
        return Ok(None);
    }
    let ft = meta.file_type();
    if meta.is_dir() || (!ft.is_file() && !ft.is_symlink()) {
        return Ok(Some(None));
    }
    let is_link = ft.is_symlink();
    let fallback_plain_link =
        !ctx.check_symlinks && e.mode == MODE_LINK && !is_link && ft.is_file();
    let mode = if is_link || fallback_plain_link {
        MODE_LINK
    } else if !ctx.check_filemode && e.mode != MODE_LINK && e.mode != MODE_GITLINK {
        e.mode
    } else {
        crate::cmd::shared::file_mode(&meta)
    };
    if stat_clean_with_mtime(e, &meta, index_mtime) && mode == e.mode {
        return Ok(None);
    }
    let abs = ctx.work.join(&e.path);
    let mut side = Side {
        path: e.path.clone(),
        mode,
        oid: None,
        work: Some(abs.clone()),
    };
    if refresh {
        let bytes = if is_link {
            crate::cmd::shared::read_link_git_bytes(&abs)?
        } else {
            let raw = fs::read(&abs)?;
            if mode == MODE_LINK {
                raw
            } else {
                ctx.eol_cfg
                    .normalize_checkin_for_entry(repo, &ctx.work, &e.path, Some(&e.oid), &raw)
                    .into_owned()
            }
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

/// Work-tree side of an index entry (`None`: file gone), reusing a preloaded [`WorktreeSourceCtx`].
pub fn worktree_side_with_ctx(
    repo: &Repository,
    ctx: &WorktreeSourceCtx,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Side>> {
    match worktree_side_if_changed_at_with_ctx(repo, ctx, false, e, refresh, ctx.index_mtime)? {
        None => Ok(Some(index_side(e))),
        Some(changed) => Ok(changed),
    }
}

/// Work-tree side of an index entry (`None`: file gone). With `refresh`,
/// stat-dirty files are hashed and keep the index id when unchanged.
#[allow(dead_code)]
pub fn worktree_side(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Side>> {
    let ctx = WorktreeSourceCtx::load(repo, work);
    worktree_side_with_ctx(repo, &ctx, e, refresh)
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
