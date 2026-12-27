//! Composite working-tree projection, working-tree scanning, `.git/index`
//! synchronization, and isolated tree building for Kinetic Virtual Lanes.

use crate::absorb::{flatten_tree_with_mode, write_flat_tree};
use crate::conflict::{
    ConflictExpr, ConflictManifest, SameChangePolicy, merge_text_three_way, merge_trees_algebraic,
};
use crate::error::KineticError;
use crate::lanes::hunk::{apply_hunks_to_bytes, decompose_file_hunks, project_hunks_onto_base};
use crate::lanes::store::validate_repo_rel_path;
use crate::lanes::{CheckinConvertFn, HunkOwnership, LaneRecord};
use crate::snapshot::ignore::{
    IgnoreRule, append_ignore_file, is_ignored_path, load_initial_ignore_rules,
};
use arks_hash::ObjectFormat;
use arks_index::{Index, IndexEntry, IndexError, IndexLockGuard, sort_entries};
use arks_object::{Commit, ObjectKind, RawObject, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub(crate) struct WtFileEntry {
    pub(crate) mode: TreeMode,
    pub(crate) bytes: Vec<u8>,
    pub(crate) gitlink_oid: Option<Oid>,
    pub(crate) clean_oid: Option<Oid>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct WorkingTreeState {
    pub(crate) wt_files: BTreeMap<String, WtFileEntry>,
    pub(crate) deleted_paths: BTreeSet<String>,
    pub(crate) untracked_paths: BTreeSet<String>,
    pub(crate) modified_paths: BTreeSet<String>,
    pub(crate) binary_or_mode_only_paths: BTreeSet<String>,
    pub(crate) gitlink_changes: BTreeMap<String, (Oid, Oid)>,
    pub(crate) file_hunks: BTreeMap<String, Vec<HunkOwnership>>,
    /// Paths on disk that lanes cannot carry (see `validate_repo_rel_path`) and
    /// that no ignore rule covers; the scan leaves them out (#987).
    pub(crate) unsupported_paths: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct UnassignedChanges {
    pub(crate) files: BTreeSet<String>,
    pub(crate) hunks: Vec<HunkOwnership>,
}

pub(crate) fn oid_kind_for(repo: &Repository) -> OidKind {
    match repo.object_format() {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    }
}

pub(crate) fn commit_tree_oid(repo: &Repository, commit_oid: &Oid) -> Result<Oid, KineticError> {
    let raw = repo.get_object(commit_oid)?;
    let commit = Commit::decode(&raw.payload)?;
    Ok(commit.tree)
}

pub(crate) fn empty_tree_oid(repo: &mut Repository) -> Result<Oid, KineticError> {
    let format = repo.object_format();
    write_flat_tree(repo, format, &BTreeMap::new())
}

/// Compute the composite committed base tree across all currently applied lanes:
/// `anchor + sum_{lane in applied} (lane.head_commit_oid - lane.base_commit_oid)`.
pub(crate) fn composite_committed_tree_with_conflicts(
    repo: &mut Repository,
    applied_lanes: &[&LaneRecord],
) -> Result<(Oid, Option<ConflictManifest>), KineticError> {
    let anchor_commit = match repo.head_oid() {
        Ok(oid) => Some(oid),
        Err(arks_repo::RepoError::Refs(arks_refs::RefsError::NotFound(_))) => applied_lanes
            .first()
            .and_then(|l| Oid::from_hex(&l.base_commit_oid).ok()),
        Err(err) => return Err(err.into()),
    };
    composite_committed_tree_at(repo, anchor_commit, applied_lanes)
}

/// [`composite_committed_tree_with_conflicts`] on top of `anchor_commit`
/// instead of the checked-out `HEAD`.
pub(crate) fn composite_committed_tree_at(
    repo: &mut Repository,
    anchor_commit: Option<Oid>,
    applied_lanes: &[&LaneRecord],
) -> Result<(Oid, Option<ConflictManifest>), KineticError> {
    let base_tree = match anchor_commit {
        Some(coid) => Some(commit_tree_oid(repo, &coid)?),
        None => None,
    };

    let mut expr = ConflictExpr::resolved(base_tree);
    for lane in applied_lanes {
        let lane_base = Oid::from_hex(&lane.base_commit_oid)?;
        let lane_head = Oid::from_hex(&lane.head_commit_oid)?;
        if lane_base == lane_head {
            continue;
        }
        let lane_base_tree = commit_tree_oid(repo, &lane_base)?;
        let lane_head_tree = commit_tree_oid(repo, &lane_head)?;
        if lane_base_tree == lane_head_tree {
            continue;
        }
        expr = ConflictExpr::merge(
            &ConflictExpr::resolved(Some(lane_base_tree)),
            &expr,
            &ConflictExpr::resolved(Some(lane_head_tree)),
        );
    }

    let simplified = expr.simplified(SameChangePolicy::Accept);
    if let Some(resolved_opt) = simplified.as_resolved() {
        let oid = match resolved_opt {
            Some(tree_oid) => *tree_oid,
            None => empty_tree_oid(repo)?,
        };
        return Ok((oid, None));
    }

    let format = repo.object_format();
    let outcome = merge_trees_algebraic(
        repo.store_mut(),
        format,
        &simplified,
        SameChangePolicy::Accept,
        &crate::resolvers::ResolverRegistry::default(),
    )?;
    Ok((outcome.git_tree_oid, outcome.conflict_manifest))
}

pub(crate) fn composite_committed_tree(
    repo: &mut Repository,
    applied_lanes: &[&LaneRecord],
) -> Result<Oid, KineticError> {
    let (tree_oid, _) = composite_committed_tree_with_conflicts(repo, applied_lanes)?;
    Ok(tree_oid)
}

pub(crate) fn read_blob_bytes(
    repo: &Repository,
    flat: &BTreeMap<String, (TreeMode, Oid)>,
    path: &str,
) -> Result<Option<(TreeMode, Vec<u8>)>, KineticError> {
    let Some(&(mode, oid)) = flat.get(path) else {
        return Ok(None);
    };
    if mode == TreeMode::Gitlink {
        return Ok(None);
    }
    let bytes = repo.get_object(&oid)?.payload;
    Ok(Some((mode, bytes)))
}

fn read_symlink_target_bytes(path: &Path) -> Result<Vec<u8>, KineticError> {
    let target = fs::read_link(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(target.as_os_str().as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        Ok(target.to_string_lossy().replace('\\', "/").into_bytes())
    }
}

fn tree_mode_for_regular_file(
    meta: &fs::Metadata,
    base_mode: Option<TreeMode>,
    respect_filemode: bool,
) -> TreeMode {
    if !respect_filemode {
        return match base_mode {
            Some(TreeMode::Executable) => TreeMode::Executable,
            _ => TreeMode::File,
        };
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            TreeMode::Executable
        } else {
            TreeMode::File
        }
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        match base_mode {
            Some(TreeMode::Executable) => TreeMode::Executable,
            _ => TreeMode::File,
        }
    }
}

fn read_respect_filemode(repo: &Repository) -> bool {
    let Some(cfg) = repo.repo_config_text() else {
        return cfg!(unix);
    };
    let mut in_core = false;
    for raw in cfg.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_core = line.eq_ignore_ascii_case("[core]");
            continue;
        }
        if in_core
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("filemode")
        {
            let val = v.trim();
            return !(val.eq_ignore_ascii_case("false")
                || val == "0"
                || val.eq_ignore_ascii_case("no")
                || val.eq_ignore_ascii_case("off"));
        }
    }
    cfg!(unix)
}

fn tree_mode_u32(mode: TreeMode) -> u32 {
    match mode {
        TreeMode::Gitlink => 0o160000,
        TreeMode::Symlink => 0o120000,
        TreeMode::Executable => 0o100755,
        TreeMode::File | TreeMode::Tree => 0o100644,
    }
}

fn stat_tuple_from_meta(meta: &fs::Metadata) -> (u32, u32, u32, u32, u32, u32, u32, u32, u32) {
    let (cs, cn, ms, mn) = meta_times(meta);
    let sz = meta.len().min(u32::MAX as u64) as u32;
    #[cfg(unix)]
    let (d, i, u, g) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev() as u32, meta.ino() as u32, meta.uid(), meta.gid())
    };
    #[cfg(not(unix))]
    let (d, i, u, g) = (0u32, 0u32, 0u32, 0u32);
    (cs, cn, ms, mn, d, i, u, g, sz)
}

fn index_entry_matches_stat(
    meta: &fs::Metadata,
    index_mtime_sec: u32,
    ex: &IndexEntry,
    expected_mode: TreeMode,
    expected_oid: &Oid,
) -> bool {
    if ex.oid != *expected_oid || ex.mode != tree_mode_u32(expected_mode) {
        return false;
    }
    if ex.mtime_sec == 0 || index_mtime_sec == 0 {
        return false;
    }
    let (cs, cn, ms, mn, d, i, u, g, sz) = stat_tuple_from_meta(meta);
    ms < index_mtime_sec
        && ex.ctime_sec == cs
        && ex.ctime_nsec == cn
        && ex.mtime_sec == ms
        && ex.mtime_nsec == mn
        && ex.dev == d
        && ex.ino == i
        && ex.uid == u
        && ex.gid == g
        && ex.size == sz
}

fn normalize_dir_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn collect_registered_worktree_roots(repo: &Repository, current_work_tree: &Path) -> Vec<PathBuf> {
    let cur = normalize_dir_path(current_work_tree);
    let wt_dir = repo.common_dir().join("worktrees");
    let Ok(entries) = fs::read_dir(wt_dir) else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(dir.join("gitdir")) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let raw_path = PathBuf::from(trimmed);
        let abs_gitdir = if raw_path.is_absolute() {
            raw_path
        } else {
            dir.join(raw_path)
        };
        let Some(parent) = abs_gitdir.parent() else {
            continue;
        };
        let norm = normalize_dir_path(parent);
        if norm != cur {
            roots.push(norm);
        }
    }
    roots
}

fn is_registered_worktree_root(path: &Path, roots: &[PathBuf]) -> bool {
    if roots.is_empty() {
        return false;
    }
    let norm = normalize_dir_path(path);
    roots.iter().any(|r| r == &norm)
}

#[allow(clippy::too_many_arguments)]
fn walk_dir_collect(
    repo: &Repository,
    work_root: &Path,
    dir: &Path,
    prefix: &str,
    base_flat: &BTreeMap<String, (TreeMode, Oid)>,
    ignore_rules: &mut Vec<IgnoreRule>,
    parent_ignored: bool,
    respect_filemode: bool,
    respect_symlinks: bool,
    oid_kind: OidKind,
    cached_index: &HashMap<&str, &IndexEntry>,
    index_mtime_sec: u32,
    linked_worktree_roots: &[PathBuf],
    managed_link_paths: &BTreeSet<String>,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
    out: &mut BTreeMap<String, WtFileEntry>,
    unsupported: &mut Vec<String>,
) -> Result<(), KineticError> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);

    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            if validate_repo_rel_path(&rel).is_err() {
                if !(parent_ignored || is_ignored_path(&rel, false, ignore_rules)) {
                    unsupported.push(rel);
                }
                continue;
            }
            if !base_flat.contains_key(&rel)
                && (managed_link_paths.contains(&rel)
                    || parent_ignored
                    || is_ignored_path(&rel, false, ignore_rules))
            {
                continue;
            }
            if respect_symlinks
                && let Some(&(TreeMode::Symlink, base_oid)) = base_flat.get(&rel)
                && cached_index.get(rel.as_str()).is_some_and(|ex| {
                    index_entry_matches_stat(
                        &meta,
                        index_mtime_sec,
                        ex,
                        TreeMode::Symlink,
                        &base_oid,
                    )
                })
            {
                out.insert(
                    rel,
                    WtFileEntry {
                        mode: TreeMode::Symlink,
                        bytes: Vec::new(),
                        gitlink_oid: None,
                        clean_oid: Some(base_oid),
                    },
                );
                continue;
            }
            let bytes = read_symlink_target_bytes(&path)?;
            out.insert(
                rel,
                WtFileEntry {
                    mode: TreeMode::Symlink,
                    bytes,
                    gitlink_oid: None,
                    clean_oid: None,
                },
            );
        } else if ft.is_dir() {
            let base_gitlink_oid = base_flat
                .get(&rel)
                .filter(|(m, _)| *m == TreeMode::Gitlink)
                .map(|(_, oid)| *oid);
            let has_dot_git = path.join(".git").exists();
            if let Some(base_oid) = base_gitlink_oid {
                if validate_repo_rel_path(&rel).is_err() {
                    continue;
                }
                if let Some(sub_oid) =
                    crate::snapshot::resolve_submodule_head(&path, oid_kind).or(Some(base_oid))
                {
                    out.insert(
                        rel,
                        WtFileEntry {
                            mode: TreeMode::Gitlink,
                            bytes: Vec::new(),
                            gitlink_oid: Some(sub_oid),
                            clean_oid: None,
                        },
                    );
                }
                continue;
            }
            if has_dot_git || is_registered_worktree_root(&path, linked_worktree_roots) {
                // Embedded Git repositories and nested linked worktrees must never be
                // attributed to virtual lanes or committed as regular files.
                continue;
            }
            let dir_prefix = format!("{rel}/");
            let has_tracked_descendant = base_flat
                .range(dir_prefix.clone()..)
                .next()
                .is_some_and(|(k, _)| k.starts_with(&dir_prefix));
            if managed_link_paths.contains(&rel) && !has_tracked_descendant {
                // A bound cache directory materialized as a real directory of links.
                continue;
            }
            let dir_ignored = parent_ignored || is_ignored_path(&rel, true, ignore_rules);
            if dir_ignored && !has_tracked_descendant {
                continue;
            }
            let saved_len = ignore_rules.len();
            if !dir_ignored {
                append_ignore_file(&path.join(".gitignore"), &rel, ignore_rules);
            }
            walk_dir_collect(
                repo,
                work_root,
                &path,
                &rel,
                base_flat,
                ignore_rules,
                dir_ignored,
                respect_filemode,
                respect_symlinks,
                oid_kind,
                cached_index,
                index_mtime_sec,
                linked_worktree_roots,
                managed_link_paths,
                checkin_convert,
                out,
                unsupported,
            )?;
            ignore_rules.truncate(saved_len);
        } else if ft.is_file() {
            if validate_repo_rel_path(&rel).is_err() {
                if !(parent_ignored || is_ignored_path(&rel, false, ignore_rules)) {
                    unsupported.push(rel);
                }
                continue;
            }
            if !base_flat.contains_key(&rel)
                && (parent_ignored || is_ignored_path(&rel, false, ignore_rules))
            {
                continue;
            }
            let base_entry = base_flat.get(&rel).copied();
            let base_mode = base_entry.map(|(m, _)| m);
            let mode = tree_mode_for_regular_file(&meta, base_mode, respect_filemode);
            if let Some((b_mode, b_oid)) = base_entry
                && b_mode == mode
                && matches!(mode, TreeMode::File | TreeMode::Executable)
                && cached_index.get(rel.as_str()).is_some_and(|ex| {
                    index_entry_matches_stat(&meta, index_mtime_sec, ex, mode, &b_oid)
                })
            {
                out.insert(
                    rel,
                    WtFileEntry {
                        mode,
                        bytes: Vec::new(),
                        gitlink_oid: None,
                        clean_oid: Some(b_oid),
                    },
                );
                continue;
            }
            let raw = fs::read(&path)?;
            let bytes = if let Some(convert) = checkin_convert {
                convert(
                    repo,
                    work_root,
                    &rel,
                    base_entry.as_ref().map(|(_, oid)| oid),
                    &raw,
                )?
            } else {
                raw
            };
            out.insert(
                rel,
                WtFileEntry {
                    mode,
                    bytes,
                    gitlink_oid: None,
                    clean_oid: None,
                },
            );
        }
    }
    Ok(())
}

/// Scan `work_tree` relative to `base_flat` (the `composite_committed_tree` flat map).
pub(crate) fn scan_working_tree(
    repo: &Repository,
    work_tree: &Path,
    base_flat: &BTreeMap<String, (TreeMode, Oid)>,
) -> Result<WorkingTreeState, KineticError> {
    scan_working_tree_with_converter(repo, work_tree, base_flat, None)
}

/// Scan `work_tree` relative to `base_flat`, running an optional checkin byte converter.
pub(crate) fn scan_working_tree_with_converter(
    repo: &Repository,
    work_tree: &Path,
    base_flat: &BTreeMap<String, (TreeMode, Oid)>,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<WorkingTreeState, KineticError> {
    let mut ignore_rules = load_initial_ignore_rules(repo, work_tree);
    let respect_filemode = read_respect_filemode(repo);
    let respect_symlinks = crate::snapshot::resolve_core_symlinks(repo);
    let oid_kind = oid_kind_for(repo);

    let index_path = repo.index_path();
    let cached_index = Index::read_path(&index_path, oid_kind).ok();
    let index_mtime_sec = if cached_index.is_some() {
        fs::metadata(&index_path)
            .ok()
            .map(|m| meta_times(&m).2)
            .unwrap_or(0)
    } else {
        0
    };
    let mut cached_by_path: HashMap<&str, &IndexEntry> = HashMap::new();
    if let Some(ref idx) = cached_index {
        cached_by_path.reserve(idx.entries.len());
        for entry in &idx.entries {
            if entry.stage() == 0 {
                cached_by_path.insert(entry.path.as_str(), entry);
            }
        }
    }

    let linked_worktree_roots = collect_registered_worktree_roots(repo, work_tree);
    let managed_link_paths =
        crate::cow_ws::collect_managed_link_paths_for_worktree(repo.common_dir(), work_tree, None);
    let mut wt_files = BTreeMap::new();
    let mut unsupported_paths = Vec::new();
    if work_tree.is_dir() {
        walk_dir_collect(
            repo,
            work_tree,
            work_tree,
            "",
            base_flat,
            &mut ignore_rules,
            false,
            respect_filemode,
            respect_symlinks,
            oid_kind,
            &cached_by_path,
            index_mtime_sec,
            &linked_worktree_roots,
            &managed_link_paths,
            checkin_convert,
            &mut wt_files,
            &mut unsupported_paths,
        )?;
    }

    let mut state = WorkingTreeState {
        wt_files,
        unsupported_paths,
        ..WorkingTreeState::default()
    };

    for (path, &(base_mode, base_oid)) in base_flat {
        let Some(wt_entry) = state.wt_files.get(path) else {
            // Outside the sparse cone the file is absent on purpose, not deleted (#981).
            let outside_cone = cached_by_path
                .get(path.as_str())
                .is_some_and(|entry| entry.is_skip_worktree());
            if !outside_cone {
                state.deleted_paths.insert(path.clone());
            }
            continue;
        };
        if base_mode == TreeMode::Gitlink {
            if wt_entry.mode != TreeMode::Gitlink || wt_entry.gitlink_oid != Some(base_oid) {
                state.modified_paths.insert(path.clone());
                state.binary_or_mode_only_paths.insert(path.clone());
                if wt_entry.mode == TreeMode::Gitlink
                    && let Some(new_oid) = wt_entry.gitlink_oid
                {
                    state
                        .gitlink_changes
                        .insert(path.clone(), (base_oid, new_oid));
                }
            }
            continue;
        }
        if wt_entry.mode == TreeMode::Gitlink {
            state.modified_paths.insert(path.clone());
            state.binary_or_mode_only_paths.insert(path.clone());
            continue;
        }
        if wt_entry.clean_oid == Some(base_oid) && wt_entry.mode == base_mode {
            continue;
        }
        let base_bytes = repo.get_object(&base_oid)?.payload;
        if wt_entry.mode != base_mode || wt_entry.bytes != base_bytes {
            state.modified_paths.insert(path.clone());
            if wt_entry.mode != base_mode
                || wt_entry.mode == TreeMode::Symlink
                || base_mode == TreeMode::Symlink
                || base_bytes.contains(&0)
                || wt_entry.bytes.contains(&0)
            {
                state.binary_or_mode_only_paths.insert(path.clone());
            } else {
                let hunks = decompose_file_hunks(path, &base_bytes, &wt_entry.bytes)?;
                if !hunks.is_empty() {
                    state.file_hunks.insert(path.clone(), hunks);
                }
            }
        }
    }

    for path in state.wt_files.keys() {
        if !base_flat.contains_key(path) {
            state.untracked_paths.insert(path.clone());
        }
    }

    Ok(state)
}

/// Compute working-tree files and hunks not yet owned by any applied lane.
pub(crate) fn compute_unassigned_changes(
    applied_lanes: &[&LaneRecord],
    wt: &WorkingTreeState,
) -> UnassignedChanges {
    let mut owned_files: BTreeSet<&str> = BTreeSet::new();
    let mut owned_hunks: Vec<&HunkOwnership> = Vec::new();
    for lane in applied_lanes {
        for f in &lane.owned_files {
            owned_files.insert(f.as_str());
        }
        for h in &lane.owned_hunks {
            owned_hunks.push(h);
        }
    }

    let mut files = BTreeSet::new();
    for p in wt
        .untracked_paths
        .iter()
        .chain(wt.deleted_paths.iter())
        .chain(wt.binary_or_mode_only_paths.iter())
    {
        if !owned_files.contains(p.as_str()) {
            files.insert(p.clone());
        }
    }

    let mut hunks = Vec::new();
    for (path, wt_hunks) in &wt.file_hunks {
        if owned_files.contains(path.as_str()) {
            continue;
        }
        for wh in wt_hunks {
            let claimed = owned_hunks
                .iter()
                .any(|oh| oh.path == wh.path && oh.hunk_hash == wh.hunk_hash);
            if !claimed {
                hunks.push(wh.clone());
            }
        }
    }

    UnassignedChanges { files, hunks }
}

pub(crate) fn put_wt_entry_into_flat(
    repo: &mut Repository,
    format: ObjectFormat,
    flat: &mut BTreeMap<String, (TreeMode, Oid)>,
    path: &str,
    entry: &WtFileEntry,
) -> Result<(), KineticError> {
    if entry.mode == TreeMode::Gitlink {
        let oid = entry.gitlink_oid.ok_or_else(|| {
            KineticError::InvalidFormat(format!("gitlink entry `{path}` missing submodule OID"))
        })?;
        flat.insert(path.to_string(), (TreeMode::Gitlink, oid));
        return Ok(());
    }
    if let Some(clean_oid) = entry.clean_oid {
        flat.insert(path.to_string(), (entry.mode, clean_oid));
        return Ok(());
    }
    let blob_oid = repo.store_mut().put(
        format,
        &RawObject::new(ObjectKind::Blob, entry.bytes.clone()),
    )?;
    flat.insert(path.to_string(), (entry.mode, blob_oid));
    Ok(())
}

/// Build an isolated tree by applying ONLY `owned_files` and `owned_hunks` from `wt`
/// onto `base_flat` (`composite_committed_tree`).
pub(crate) fn extract_pending_tree(
    repo: &mut Repository,
    base_flat: &BTreeMap<String, (TreeMode, Oid)>,
    wt: &WorkingTreeState,
    owned_files: &[String],
    owned_hunks: &[HunkOwnership],
) -> Result<Oid, KineticError> {
    let format = repo.object_format();
    let mut flat = base_flat.clone();
    let file_set: BTreeSet<&str> = owned_files.iter().map(String::as_str).collect();

    for path in &file_set {
        if let Some(entry) = wt.wt_files.get(*path) {
            put_wt_entry_into_flat(repo, format, &mut flat, path, entry)?;
        } else {
            flat.remove(*path);
        }
    }

    let mut hunks_by_path: BTreeMap<&str, Vec<HunkOwnership>> = BTreeMap::new();
    for hunk in owned_hunks {
        if file_set.contains(hunk.path.as_str()) {
            continue;
        }
        hunks_by_path
            .entry(hunk.path.as_str())
            .or_default()
            .push(hunk.clone());
    }

    for (path, hunks) in hunks_by_path {
        let Some(wt_entry) = wt.wt_files.get(path) else {
            return Err(KineticError::NotFound(format!(
                "working-tree file `{path}` for owned hunk is missing"
            )));
        };
        let (mode, base_bytes) = match read_blob_bytes(repo, base_flat, path)? {
            Some((m, b)) => (m, b),
            None => (wt_entry.mode, Vec::new()),
        };
        let patched = apply_hunks_to_bytes(path, &base_bytes, &wt_entry.bytes, &hunks)?;
        let blob_oid = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, patched))?;
        flat.insert(path.to_string(), (mode, blob_oid));
    }

    write_flat_tree(repo, format, &flat)
}

/// Build a tree matching `base_flat` while preserving current working-tree state
/// for `paths` so an unrelated broken sibling lane never blocks another lane's commit.
pub(crate) fn preserve_paths_from_wt_tree(
    repo: &mut Repository,
    base_flat: &BTreeMap<String, (TreeMode, Oid)>,
    wt: &WorkingTreeState,
    paths: &BTreeSet<String>,
) -> Result<Oid, KineticError> {
    let format = repo.object_format();
    let mut flat = base_flat.clone();
    for path in paths {
        if let Some(entry) = wt.wt_files.get(path) {
            put_wt_entry_into_flat(repo, format, &mut flat, path, entry)?;
        } else {
            flat.remove(path);
        }
    }
    write_flat_tree(repo, format, &flat)
}

/// Build the isolated commit tree for `lane` by projecting ONLY `lane`'s `owned_files`
/// and `owned_hunks` onto `lane.head_commit_oid`.
pub(crate) fn build_lane_commit_tree(
    repo: &mut Repository,
    lane: &LaneRecord,
    comp_base_flat: &BTreeMap<String, (TreeMode, Oid)>,
    wt: &WorkingTreeState,
) -> Result<Oid, KineticError> {
    let format = repo.object_format();
    let oid_kind = oid_kind_for(repo);
    let head_oid = Oid::from_hex(&lane.head_commit_oid)?;
    let head_tree_oid = commit_tree_oid(repo, &head_oid)?;
    let mut target_flat = flatten_tree_with_mode(repo, oid_kind, head_tree_oid)?;

    let file_set: BTreeSet<&str> = lane.owned_files.iter().map(String::as_str).collect();
    for path in &file_set {
        if let Some(wt_entry) = wt.wt_files.get(*path) {
            put_wt_entry_into_flat(repo, format, &mut target_flat, path, wt_entry)?;
        } else {
            target_flat.remove(*path);
        }
    }

    let mut hunks_by_path: BTreeMap<&str, Vec<HunkOwnership>> = BTreeMap::new();
    for hunk in &lane.owned_hunks {
        if file_set.contains(hunk.path.as_str()) {
            continue;
        }
        hunks_by_path
            .entry(hunk.path.as_str())
            .or_default()
            .push(hunk.clone());
    }

    for (path, hunks) in hunks_by_path {
        let Some(wt_entry) = wt.wt_files.get(path) else {
            return Err(KineticError::NotFound(format!(
                "working-tree file `{path}` for lane `{}` is missing",
                lane.name
            )));
        };
        let (comp_mode, comp_bytes) = match read_blob_bytes(repo, comp_base_flat, path)? {
            Some((m, b)) => (m, b),
            None => (wt_entry.mode, Vec::new()),
        };
        let comp_with_hunks = apply_hunks_to_bytes(path, &comp_bytes, &wt_entry.bytes, &hunks)?;
        let (target_mode, target_bytes) = match read_blob_bytes(repo, &target_flat, path)? {
            Some((m, b)) => (m, b),
            None => (comp_mode, Vec::new()),
        };
        let projected = project_hunks_onto_base(
            &comp_bytes,
            &target_bytes,
            &comp_with_hunks,
            path,
            &lane.name,
        )?;
        let blob_oid = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, projected))?;
        target_flat.insert(path.to_string(), (target_mode, blob_oid));
    }

    write_flat_tree(repo, format, &target_flat)
}

/// Snapshot all current working-tree tracked + lane-owned files into a Git tree OID.
pub(crate) fn snapshot_composite_wt_tree(
    repo: &mut Repository,
    base_flat: &BTreeMap<String, (TreeMode, Oid)>,
    wt: &WorkingTreeState,
    extra_owned_files: &BTreeSet<String>,
) -> Result<Oid, KineticError> {
    let format = repo.object_format();
    let mut flat = base_flat.clone();
    for path in base_flat.keys() {
        if let Some(entry) = wt.wt_files.get(path) {
            put_wt_entry_into_flat(repo, format, &mut flat, path, entry)?;
        } else {
            flat.remove(path);
        }
    }
    for path in extra_owned_files {
        if let Some(entry) = wt.wt_files.get(path) {
            put_wt_entry_into_flat(repo, format, &mut flat, path, entry)?;
        }
    }
    write_flat_tree(repo, format, &flat)
}

/// Materialize `target_tree_oid` onto `work_tree`, removing only paths in
/// `managed_prev_paths` that are absent in `target_tree_oid` (never deleting
/// unrelated untracked/ignored scratch files).
pub(crate) fn materialize_tree_to_work_tree(
    repo: &Repository,
    work_tree: &Path,
    target_tree_oid: Oid,
    managed_prev_paths: &BTreeSet<String>,
) -> Result<(), KineticError> {
    materialize_tree_to_work_tree_against(
        repo,
        work_tree,
        target_tree_oid,
        None,
        managed_prev_paths,
    )
}

/// Like [`materialize_tree_to_work_tree`], skipping paths whose `(mode, oid)` matches
/// `prev_wt_tree_oid` and whose working-tree entry is already present so untouched sibling
/// files on disk are never needlessly rewritten or re-read.
pub(crate) fn materialize_tree_to_work_tree_against(
    repo: &Repository,
    work_tree: &Path,
    target_tree_oid: Oid,
    prev_wt_tree_oid: Option<Oid>,
    managed_prev_paths: &BTreeSet<String>,
) -> Result<(), KineticError> {
    let oid_kind = oid_kind_for(repo);
    let target_flat = flatten_tree_with_mode(repo, oid_kind, target_tree_oid)?;
    let prev_flat = match prev_wt_tree_oid {
        Some(prev_oid) => Some(flatten_tree_with_mode(repo, oid_kind, prev_oid)?),
        None => None,
    };
    let respect_filemode = read_respect_filemode(repo);
    let respect_symlinks = crate::snapshot::resolve_core_symlinks(repo);
    // Paths a sparse checkout keeps out of the working tree stay out (#981).
    let outside_cone: BTreeSet<String> = Index::read_path(&repo.index_path(), oid_kind)
        .map(|idx| {
            idx.entries
                .iter()
                .filter(|e| e.stage() == 0 && e.is_skip_worktree())
                .map(|e| e.path.clone())
                .collect()
        })
        .unwrap_or_default();

    for prev_path in managed_prev_paths {
        if !target_flat.contains_key(prev_path) {
            let dst = work_tree.join(prev_path);
            if fs::symlink_metadata(&dst).is_ok() {
                remove_file_and_empty_parents(&dst, work_tree)?;
            }
        }
    }

    for (rel, (mode, oid)) in &target_flat {
        let dst = work_tree.join(rel);
        if let Some(ref pf) = prev_flat
            && pf.get(rel).copied() == Some((*mode, *oid))
            && fs::symlink_metadata(&dst).is_ok()
        {
            continue;
        }
        if outside_cone.contains(rel) && fs::symlink_metadata(&dst).is_err() {
            continue;
        }
        if *mode == TreeMode::Gitlink {
            if !dst.is_dir() {
                fs::create_dir_all(&dst)?;
            }
            continue;
        }
        let desired_bytes = repo.get_object(oid)?.payload;
        if let Some(parent) = dst.parent()
            && !parent.is_dir()
        {
            fs::create_dir_all(parent)?;
        }

        if *mode == TreeMode::Symlink && respect_symlinks {
            if let Ok(meta) = fs::symlink_metadata(&dst)
                && meta.file_type().is_symlink()
                && read_symlink_target_bytes(&dst).is_ok_and(|cur| cur == desired_bytes)
            {
                continue;
            }
            remove_existing_path(&dst)?;
            write_symlink(&dst, &desired_bytes)?;
            continue;
        }

        let current_matches = match fs::symlink_metadata(&dst) {
            Ok(meta) if meta.is_file() => {
                let bytes_match = fs::read(&dst).is_ok_and(|cur| cur == desired_bytes);
                let mode_matches =
                    !respect_filemode || tree_mode_for_regular_file(&meta, None, true) == *mode;
                bytes_match && mode_matches
            }
            _ => false,
        };
        if current_matches {
            continue;
        }
        if fs::symlink_metadata(&dst).is_ok_and(|m| m.is_dir() || m.file_type().is_symlink()) {
            remove_existing_path(&dst)?;
        }
        fs::write(&dst, &desired_bytes)?;
        set_executable_mode(&dst, *mode, respect_filemode)?;
    }

    Ok(())
}

fn remove_existing_path(dst: &Path) -> Result<(), KineticError> {
    let Ok(meta) = fs::symlink_metadata(dst) else {
        return Ok(());
    };
    if meta.file_type().is_dir() {
        fs::remove_dir_all(dst)?;
    } else {
        #[cfg(windows)]
        {
            if let Err(err) = fs::remove_file(dst)
                && fs::remove_dir(dst).is_err()
            {
                return Err(err.into());
            }
        }
        #[cfg(not(windows))]
        {
            fs::remove_file(dst)?;
        }
    }
    Ok(())
}

fn remove_file_and_empty_parents(dst: &Path, work_tree: &Path) -> Result<(), KineticError> {
    remove_existing_path(dst)?;
    let mut cur = dst.parent();
    while let Some(dir) = cur {
        if dir == work_tree || !dir.starts_with(work_tree) {
            break;
        }
        match fs::remove_dir(dir) {
            Ok(()) => cur = dir.parent(),
            Err(_) => break,
        }
    }
    Ok(())
}

fn write_symlink(dst: &Path, target_bytes: &[u8]) -> Result<(), KineticError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let target = std::ffi::OsStr::from_bytes(target_bytes);
        std::os::unix::fs::symlink(target, dst)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        let target_str = String::from_utf8_lossy(target_bytes);
        let win_target = target_str.replace('/', "\\");
        let target_is_dir = win_target.ends_with('\\')
            || dst
                .parent()
                .is_some_and(|p| fs::metadata(p.join(&win_target)).is_ok_and(|m| m.is_dir()));
        let res = if target_is_dir {
            std::os::windows::fs::symlink_dir(&win_target, dst)
        } else {
            std::os::windows::fs::symlink_file(&win_target, dst)
        };
        match res {
            Ok(()) => Ok(()),
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) =>
            {
                fs::write(dst, target_bytes)?;
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }
}

fn set_executable_mode(
    dst: &Path,
    mode: TreeMode,
    respect_filemode: bool,
) -> Result<(), KineticError> {
    #[cfg(unix)]
    if respect_filemode {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(if mode == TreeMode::Executable {
            0o755
        } else {
            0o644
        });
        fs::set_permissions(dst, perms)?;
    }
    #[cfg(not(unix))]
    {
        let _ = (dst, mode, respect_filemode);
    }
    Ok(())
}

fn meta_times(meta: &fs::Metadata) -> (u32, u32, u32, u32) {
    let m = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs() as u32, d.subsec_nanos()))
        .unwrap_or((0, 0));
    #[cfg(unix)]
    let c = {
        use std::os::unix::fs::MetadataExt;
        (meta.ctime() as u32, meta.ctime_nsec().max(0) as u32)
    };
    #[cfg(not(unix))]
    let c = m;
    (c.0, c.1, m.0, m.1)
}

fn disk_matches_blob(repo: &Repository, full: &Path, mode: TreeMode, oid: &Oid) -> bool {
    let bytes = if mode == TreeMode::Symlink {
        let Ok(b) = read_symlink_target_bytes(full) else {
            return false;
        };
        b
    } else {
        let Ok(b) = fs::read(full) else {
            return false;
        };
        b
    };
    arks_hash::hash_object(repo.object_format(), "blob", &bytes)
        .map(|d| d.as_bytes() == oid.as_bytes())
        .unwrap_or(false)
}

/// Whether an attributes file above `rel` names a filter or an encoding. The
/// patterns are not matched here: a file that may be under a filter keeps its
/// index entry, because a wrong mark would show it as modified for good.
fn may_have_filter(repo: &Repository, work: &Path, rel: &str) -> bool {
    let above = Path::new(rel).ancestors().skip(1);
    above
        .map(|dir| work.join(dir).join(".gitattributes"))
        .chain([repo.common_dir().join("info/attributes")])
        .filter_map(|file| fs::read_to_string(file).ok())
        .any(|text| text.contains("filter=") || text.contains("working-tree-encoding="))
}

/// Whether the file of `e`, whose stat data are those of the entry, has its
/// content. A file that may be under a filter counts as unchanged.
fn no_hidden_edit(repo: &Repository, work_tree: Option<&Path>, e: &IndexEntry) -> bool {
    let Some(work) = work_tree else {
        return false;
    };
    let mode = if e.mode == 0o120000 {
        TreeMode::Symlink
    } else {
        TreeMode::File
    };
    disk_matches_blob(repo, &work.join(&e.path), mode, &e.oid)
        || may_have_filter(repo, work, &e.path)
}

/// Synchronize `.git/index` atomically to `tree_oid` using `arks_index::Index`
/// while marking modified working-tree entries dirty (`0` stat cache) so sibling
/// applied lanes' uncommitted changes remain visible to `git`/`arks status`.
///
/// When `tree_oid` is the `HEAD` tree, an existing entry that differs from it
/// is the user's staging and is kept: a staged modification or new file stays
/// in the index and a staged deletion stays absent (#907). Any other target
/// (unborn `HEAD`, `undo` restoring a recorded index tree) is synced exactly.
pub(crate) fn sync_index_to_tree(
    repo: &Repository,
    work_tree: Option<&Path>,
    tree_oid: Oid,
) -> Result<(), KineticError> {
    if repo.is_bare() {
        return Ok(());
    }
    let oid_kind = oid_kind_for(repo);
    let flat = flatten_tree_with_mode(repo, oid_kind, tree_oid)?;
    let index_path = repo.index_path();
    let existing_index = Index::read_path(&index_path, oid_kind).ok();
    let index_mtime_sec = if existing_index.is_some() {
        fs::metadata(&index_path)
            .ok()
            .map(|m| meta_times(&m).2)
            .unwrap_or(0)
    } else {
        0
    };
    let mut existing_by_path: HashMap<&str, &IndexEntry> = HashMap::new();
    if let Some(ref idx) = existing_index {
        existing_by_path.reserve(idx.entries.len());
        for entry in &idx.entries {
            if entry.stage() == 0 {
                existing_by_path.insert(entry.path.as_str(), entry);
            }
        }
    }

    // Paths a lane applied with conflicts holds as unmerged entries (#982).
    let conflict_stages = crate::lanes::apply_conflict::recorded_conflict_stages(repo)?;
    // Unmerged-only paths of the current index: no stage-0 entry, not staging.
    let unmerged_only: std::collections::HashSet<&str> = existing_index
        .as_ref()
        .map(|idx| {
            idx.entries
                .iter()
                .filter(|e| e.stage() != 0 && !existing_by_path.contains_key(e.path.as_str()))
                .map(|e| e.path.as_str())
                .collect()
        })
        .unwrap_or_default();

    let keep_staging = existing_index.is_some()
        && repo
            .head_oid()
            .ok()
            .and_then(|h| commit_tree_oid(repo, &h).ok())
            == Some(tree_oid);
    let mut entries = Vec::with_capacity(flat.len());
    let mut staged_new: Vec<IndexEntry> = Vec::new();
    if keep_staging && let Some(ref idx) = existing_index {
        staged_new.extend(
            idx.entries
                .iter()
                .filter(|e| {
                    e.stage() == 0
                        && !flat.contains_key(e.path.as_str())
                        && !conflict_stages.contains_key(e.path.as_str())
                })
                .cloned(),
        );
    }

    for (rel, (mode, oid)) in flat {
        let mode_u32 = tree_mode_u32(mode);
        if conflict_stages.contains_key(rel.as_str()) {
            continue;
        }
        if keep_staging {
            match existing_by_path.get(rel.as_str()) {
                // A path left unmerged by a finished or aborted lane conflict
                // goes back to the target entry.
                None if unmerged_only.contains(rel.as_str()) => {}
                // Staged deletion: the path stays out of the index.
                None => continue,
                // Staged content: keep the user's entry as it is.
                Some(ex) if ex.mode != mode_u32 || ex.oid != oid => {
                    entries.push((*ex).clone());
                    continue;
                }
                Some(_) => {}
            }
        }
        let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec, dev, ino, uid, gid, size) =
            if mode == TreeMode::Gitlink {
                (0, 0, 0, 0, 0, 0, 0, 0, 0)
            } else if let Some(root) = work_tree {
                let full = root.join(&rel);
                if let Ok(meta) = fs::symlink_metadata(&full) {
                    let cached_stat_clean = existing_by_path.get(rel.as_str()).is_some_and(|ex| {
                        index_entry_matches_stat(&meta, index_mtime_sec, ex, mode, &oid)
                    });
                    if cached_stat_clean || disk_matches_blob(repo, &full, mode, &oid) {
                        stat_tuple_from_meta(&meta)
                    } else {
                        (0, 0, 0, 0, 0, 0, 0, 0, 0)
                    }
                } else {
                    (0, 0, 0, 0, 0, 0, 0, 0, 0)
                }
            } else {
                (0, 0, 0, 0, 0, 0, 0, 0, 0)
            };

        let mut flags = (rel.len().min(0x0fff)) as u16;
        // A sparse checkout marks the entries outside its cone with the
        // skip-worktree bit; a rewritten index keeps it, or those paths show
        // up as deleted in `git status` (#981).
        let flags_extended = existing_by_path
            .get(rel.as_str())
            .filter(|ex| ex.is_skip_worktree())
            .and_then(|ex| ex.flags_extended);
        if flags_extended.is_some() {
            flags |= arks_index::CE_EXTENDED;
        }
        entries.push(IndexEntry {
            ctime_sec,
            ctime_nsec,
            mtime_sec,
            mtime_nsec,
            dev,
            ino,
            mode: mode_u32,
            uid,
            gid,
            size,
            oid,
            flags,
            flags_extended,
            path: rel,
        });
    }

    entries.append(&mut staged_new);
    for (rel, stages) in &conflict_stages {
        for (stage, mode, oid) in stages {
            entries.push(IndexEntry {
                ctime_sec: 0,
                ctime_nsec: 0,
                mtime_sec: 0,
                mtime_nsec: 0,
                dev: 0,
                ino: 0,
                mode: tree_mode_u32(*mode),
                uid: 0,
                gid: 0,
                size: 0,
                oid: *oid,
                flags: (rel.len().min(0x0fff)) as u16 | (stage << 12),
                flags_extended: None,
                path: rel.clone(),
            });
        }
    }
    sort_entries(&mut entries);
    let version = if entries
        .iter()
        .any(|e| e.path.len() >= 0x0fff || e.flags_extended.is_some())
    {
        3
    } else {
        2
    };
    if existing_index.as_ref().is_some_and(|ex| {
        ex.version == version && ex.extensions.is_empty() && ex.entries == entries
    }) {
        return Ok(());
    }
    let index = Index {
        version,
        entries,
        extensions: Vec::new(),
    };
    let unchanged = |e: &IndexEntry| no_hidden_edit(repo, work_tree, e);
    wait_for_index_lock(&index_path)
        .and_then(|_lock| index.write_path_checked(&index_path, oid_kind, None, &unchanged))
        .map_err(|err| KineticError::Io(format!("sync index: {err}")))
}

/// Take `index.lock` for a Kinetic command that has moved a branch or files already: another
/// writer gets up to five seconds to finish. An earlier look at the index does not count any more.
pub fn wait_for_index_lock(index_path: &Path) -> Result<IndexLockGuard, IndexError> {
    let started = Instant::now();
    let mut attempt = 0u64;
    loop {
        match arks_index::hold_index_lock(index_path) {
            Err(IndexError::LockFailed(_)) if started.elapsed() < Duration::from_secs(5) => {
                attempt = attempt.saturating_add(1);
                let jitter = (attempt * 19) % 45;
                std::thread::sleep(Duration::from_millis((20 + jitter).min(90)));
            }
            lock => return lock,
        }
    }
}

/// Recompute `lane.owned_hunks` against `new_comp_tree` after a sibling lane
/// shifted line numbers in `old_comp_tree`.
pub(crate) fn refresh_lane_hunks_after_base_shift(
    repo: &Repository,
    lane: &mut LaneRecord,
    old_comp_flat: &BTreeMap<String, (TreeMode, Oid)>,
    new_comp_flat: &BTreeMap<String, (TreeMode, Oid)>,
    old_lane_pending_flat: &BTreeMap<String, (TreeMode, Oid)>,
) -> Result<bool, KineticError> {
    let owned_file_set: BTreeSet<&str> = lane.owned_files.iter().map(String::as_str).collect();
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for h in &lane.owned_hunks {
        if !owned_file_set.contains(h.path.as_str()) {
            paths.insert(h.path.clone());
        }
    }
    if paths.is_empty() {
        return Ok(false);
    }

    let mut updated_hunks = Vec::new();
    let mut changed = false;
    for path in paths {
        let old_bytes = read_blob_bytes(repo, old_comp_flat, &path)?
            .map(|(_, b)| b)
            .unwrap_or_default();
        let new_bytes = read_blob_bytes(repo, new_comp_flat, &path)?
            .map(|(_, b)| b)
            .unwrap_or_default();
        let pending_bytes = read_blob_bytes(repo, old_lane_pending_flat, &path)?
            .map(|(_, b)| b)
            .unwrap_or_default();

        if old_bytes == new_bytes {
            updated_hunks.extend(lane.owned_hunks.iter().filter(|h| h.path == path).cloned());
            continue;
        }

        let rebased_bytes = if pending_bytes == old_bytes {
            new_bytes.clone()
        } else {
            let merged = merge_text_three_way(&old_bytes, &new_bytes, &pending_bytes);
            if merged.has_conflicts {
                return Err(KineticError::LaneConflict(format!(
                    "committed change on `{path}` conflicts with sibling lane `{}`",
                    lane.name
                )));
            }
            merged.bytes
        };
        let new_hunks = decompose_file_hunks(&path, &new_bytes, &rebased_bytes)?;
        updated_hunks.extend(new_hunks);
        changed = true;
    }

    if changed {
        lane.owned_hunks = updated_hunks;
    }
    Ok(changed)
}
