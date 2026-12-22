//! Merging a stash onto a `HEAD` and an index that changed the same paths.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`apply`, `--index`).

use super::staged::Blob;
use super::{checkout_blob, stash_repo_flags, worktree_differs};
use crate::cmd::attr::EolConfig;
use crate::cmd::merge_driver::{MergedContent, merge_content, merge_mode};
use crate::error::CliResult;
use arks_index::{Index, IndexEntry};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// The content of three versions of a file, merged.
fn merge_blobs(
    repo: &Repository,
    path: &str,
    base: Option<Blob>,
    ours: (Oid, u32),
    theirs: (Oid, u32),
) -> CliResult<MergedContent> {
    let labels = crate::cmd::merge_engine::MergeLabels {
        ours: OURS_LABEL.into(),
        theirs: THEIRS_LABEL.into(),
        ..Default::default()
    };
    let blob = |(oid, _): (Oid, u32)| -> CliResult<Vec<u8>> { Ok(repo.get_object(&oid)?.payload) };
    let base = base.map(blob).transpose()?;
    merge_content(
        repo,
        path,
        base.as_deref(),
        &blob(ours)?,
        &blob(theirs)?,
        &labels,
    )
}

/// Names git gives the two sides when it applies a stash.
const OURS_LABEL: &str = "Updated upstream";
const THEIRS_LABEL: &str = "Stashed changes";

/// One path of a stash merged onto a HEAD that changed it: `base` is the stash's HEAD,
/// `ours` the current HEAD, `theirs` the stashed work tree.
pub(super) struct PathMerge {
    base: Option<Blob>,
    ours: Option<Blob>,
    theirs: Option<Blob>,
    result: PathResult,
}

enum PathResult {
    /// The work tree already holds the result.
    Same,
    /// The merged content and its file mode.
    Content(MergedContent, u32),
    /// One side deleted the path and the other changed it; the changed version stays.
    Deleted { by_us: bool },
}

impl PathMerge {
    fn conflicts(&self) -> bool {
        match &self.result {
            PathResult::Same => false,
            PathResult::Content(c, _) => c.conflict,
            PathResult::Deleted { .. } => true,
        }
    }
}

/// Merge one path. `None` for the shapes that are refused: a symlink or a submodule that
/// both sides changed, and a deleted file whose directory is no directory any more.
pub(super) fn merge_path(
    repo: &Repository,
    work: &Path,
    path: &str,
    base: Option<Blob>,
    ours: Option<Blob>,
    theirs: Option<Blob>,
) -> CliResult<Option<PathMerge>> {
    let regular = |side: Option<Blob>| side.is_none_or(|(_, m)| m & 0o170000 == 0o100000);
    let result = match (ours, theirs) {
        _ if ours == theirs => PathResult::Same,
        (Some(o), Some(t)) if regular(base) && regular(ours) && regular(theirs) => {
            let merged = merge_blobs(repo, path, base, o, t)?;
            PathResult::Content(merged, merge_mode(base.map(|b| b.1), o.1, t.1))
        }
        (None, Some((_, mode))) if mode != 0o160000 && parents_are_directories(work, path) => {
            PathResult::Deleted { by_us: true }
        }
        (Some((_, mode)), None) if mode != 0o160000 => PathResult::Deleted { by_us: false },
        _ => return Ok(None),
    };
    Ok(Some(PathMerge {
        base,
        ours,
        theirs,
        result,
    }))
}

/// Whether every directory above `path` is a directory or missing, so that the file can
/// be written.
fn parents_are_directories(work: &Path, path: &str) -> bool {
    let above = Path::new(path).ancestors().skip(1);
    above
        .filter(|a| !a.as_os_str().is_empty())
        .all(|a| fs::symlink_metadata(work.join(a)).map_or(true, |m| m.is_dir()))
}

/// Write the merged paths to the work tree and tell what happened, as git does. A clean
/// merge leaves the index at `HEAD`; a conflict records the versions there are. Returns
/// whether there was a conflict.
pub(super) fn write_merged(
    repo: &Repository,
    work: &Path,
    merges: &[(String, PathMerge)],
    eol_cfg: &EolConfig,
    quiet: bool,
    index: &mut Index,
) -> CliResult<bool> {
    let mut conflicted = false;
    for (p, m) in merges {
        crate::cmd::switch_tree::verify_no_symlink_ancestors(work, p)?;
        match &m.result {
            PathResult::Same => {}
            PathResult::Content(c, mode) => {
                let abs = work.join(p);
                if c.binary {
                    if !quiet {
                        println!(
                            "warning: Cannot merge binary files: {p} ({OURS_LABEL} vs. {THEIRS_LABEL})"
                        );
                    }
                } else {
                    let out = eol_cfg.normalize_checkout(work, repo.common_dir(), p, &c.bytes);
                    fs::write(&abs, out.as_ref())?;
                }
                if m.ours.is_some_and(|(_, ours)| ours != *mode) {
                    set_file_mode(&abs, *mode)?;
                }
                if c.merged && !quiet {
                    println!("Auto-merging {p}");
                }
                if c.conflict && !quiet {
                    let kind = if m.base.is_some() {
                        "content"
                    } else {
                        "add/add"
                    };
                    println!("CONFLICT ({kind}): Merge conflict in {p}");
                }
            }
            PathResult::Deleted { by_us } => {
                if *by_us {
                    let _ = checkout_blob(repo, work, p, m.theirs, eol_cfg)?;
                }
                if !quiet {
                    let (gone, kept) = if *by_us {
                        (OURS_LABEL, THEIRS_LABEL)
                    } else {
                        (THEIRS_LABEL, OURS_LABEL)
                    };
                    println!(
                        "CONFLICT (modify/delete): {p} deleted in {gone} and modified in {kept}.  Version {kept} of {p} left in tree."
                    );
                }
            }
        }
        if m.conflicts() {
            conflicted = true;
            index.entries.retain(|e| &e.path != p);
            for (stage, side) in [(1u16, m.base), (2, m.ours), (3, m.theirs)] {
                if let Some((oid, mode)) = side {
                    index.entries.push(stage_entry(p, oid, mode, stage));
                }
            }
        }
    }
    Ok(conflicted)
}

/// `--index`: put the staged changes of the stash ([`staged_changes`](super::staged::staged_changes))
/// into the index.
pub(super) fn restore_staged(
    repo: &Repository,
    work: &Path,
    staged: &[(String, Option<Blob>)],
    eol_cfg: &EolConfig,
    index: &mut Index,
) -> CliResult<()> {
    let (check_filemode, check_symlinks) = stash_repo_flags(repo);
    for (p, side) in staged {
        index.entries.retain(|e| &e.path != p);
        let Some((o, mode)) = *side else {
            continue;
        };
        let abs = work.join(p);
        let meta = fs::symlink_metadata(&abs).or_else(|_| fs::metadata(work))?;
        let mut e = crate::cmd::working_tree::stat_entry(p, o, &meta);
        e.mode = mode;
        if worktree_differs(
            repo,
            work,
            p,
            Some((o, mode)),
            eol_cfg,
            check_filemode,
            check_symlinks,
        )? {
            e.mtime_sec = 0;
            e.size = 0;
        }
        index.entries.push(e);
    }
    Ok(())
}

/// Set the permission bits of a regular file from its mode in the index.
pub(super) fn set_file_mode(abs: &Path, mode: u32) -> CliResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perm = if mode == 0o100755 { 0o755 } else { 0o644 };
        fs::set_permissions(abs, fs::Permissions::from_mode(perm))?;
    }
    #[cfg(not(unix))]
    let _ = (abs, mode);
    Ok(())
}

/// An unmerged index entry (`stage` 1 to 3) without stat data.
fn stage_entry(path: &str, oid: Oid, mode: u32, stage: u16) -> IndexEntry {
    IndexEntry {
        ctime_sec: 0,
        ctime_nsec: 0,
        mtime_sec: 0,
        mtime_nsec: 0,
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        size: 0,
        oid,
        flags: ((stage & 3) << 12) | (path.len().min(0x0fff) as u16),
        flags_extended: None,
        path: path.to_owned(),
    }
}
