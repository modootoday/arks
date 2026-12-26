//! Three-way tree merge for M15 Fs-2 (diverged histories).
//!
//! Cite: <https://git-scm.com/docs/git-merge>, <https://git-scm.com/docs/git-merge-base>
//! Paths changed on both sides get a line-level three-way content merge;
//! conflicted paths land as index stages 1/2/3 + worktree conflict markers.

mod base_tree;
mod check;
mod edited;
mod plan;
pub(super) mod records;
mod removed;
mod renames;
mod untracked;

pub(crate) use base_tree::{merge_base_tree, tree_of_bases};
pub(crate) use check::may_merge_in_worktree;
pub(crate) use edited::{edited, is_merged_by_lines, mode_counts, stays, touched};
pub(crate) use untracked::{
    ignored_in_the_way, in_the_place_of, is_tracked_by_other_case, refused_as, untracked_in_the_way,
};

use crate::cmd::attr::EolConfig;
use crate::cmd::merge_driver::{MARKER, merge_content, merge_mode};
use crate::cmd::merge_helpers::set_exec;
use crate::cmd::written_file::{entry_of_written, record_written};
use crate::error::{CliError, CliResult};
use crate::util::write_index;
use crate::write_tree::write_tree_from_index;
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::{Commit, ObjectKind, RawObject, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use plan::plan_trees;
pub(crate) use renames::Renames;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

#[derive(Clone, PartialEq)]
struct Side {
    mode: u32,
    oid: Oid,
}

/// The files of a tree by path.
type Files = BTreeMap<String, Side>;

#[derive(Default)]
pub(crate) struct MergeResult {
    pub tree: Option<Oid>,
    pub conflicts: Vec<String>,
    /// Paths that went through a content merge (git prints `Auto-merging`).
    pub auto_merged: Vec<String>,
    /// What to say about a conflicted path in place of the usual line: where it was renamed.
    /// About another path: what to say after the usual line.
    pub words: BTreeMap<String, Vec<String>>,
    /// The conflicted paths that the base, our side and their side have.
    pub stages: BTreeMap<String, [bool; 3]>,
    /// Files that are not text, or are marked so: our version stays.
    pub binary: Vec<String>,
}

impl MergeResult {
    /// Which of the base, our side and their side has `path`, after the renames.
    pub(crate) fn has(&self, path: &str) -> [bool; 3] {
        self.stages.get(path).copied().unwrap_or_default()
    }

    /// The paths that the merge says something about, in their order: both sides changed them.
    pub(crate) fn spoken_of(&self) -> std::collections::BTreeSet<&String> {
        self.auto_merged.iter().chain(&self.conflicts).collect()
    }

    /// What to say about a path that both sides changed and that is no conflict.
    pub(crate) fn merged_lines(&self, path: &str) -> Vec<String> {
        let more = self.words.get(path).cloned().unwrap_or_default();
        let first = format!("Auto-merging {path}");
        std::iter::once(first).chain(more).collect()
    }
}

/// One file of an in-memory re-merge (`log --remerge-diff`): its mode and
/// either an existing blob or merged bytes (with conflict markers).
pub(crate) struct RemergeFile {
    pub mode: u32,
    pub oid: Option<Oid>,
    pub bytes: Option<Vec<u8>>,
}

/// Files of a re-merge by path and its conflict messages.
pub(crate) type Remerged = (BTreeMap<String, RemergeFile>, Vec<(String, String)>);

/// Re-merge three trees without touching the object store, the index or
/// the work tree: the resulting files by path, and the conflict messages
/// (`(path, "CONFLICT (content): Merge conflict in <path>")`).
pub(crate) fn remerge_files(
    repo: &Repository,
    base: &Oid,
    ours: &Oid,
    theirs: &Oid,
    labels: &MergeLabels,
) -> CliResult<Remerged> {
    let plan = plan_trees(repo, base, ours, theirs, labels)?;
    let mut files = BTreeMap::new();
    let mut msgs = Vec::new();
    for (path, words) in &plan.words {
        let words = words.iter().filter(|line| line.starts_with("CONFLICT "));
        msgs.extend(words.map(|line| (path.clone(), line.clone())));
    }
    for op in plan.ops {
        match op {
            WorkOp::Write { path, side, .. } => {
                let bytes = plan.made.get(&side.oid).cloned();
                files.insert(
                    path,
                    RemergeFile {
                        mode: side.mode,
                        oid: bytes.is_none().then_some(side.oid),
                        bytes,
                    },
                );
            }
            WorkOp::Remove(_) => {}
            WorkOp::Merged { path, bytes, mode } | WorkOp::ConflictText { path, bytes, mode } => {
                if plan.conflicts.contains(&path) && !plan.words.contains_key(&path) {
                    msgs.push((
                        path.clone(),
                        format!("CONFLICT (content): Merge conflict in {path}"),
                    ));
                }
                files.insert(
                    path,
                    RemergeFile {
                        mode,
                        oid: None,
                        bytes: Some(bytes),
                    },
                );
            }
            WorkOp::Conflict { path, ours, theirs } => {
                let kind = match (&ours, &theirs) {
                    (Some(_), None) | (None, Some(_)) => "modify/delete",
                    _ => "add/add",
                };
                msgs.push((
                    path.clone(),
                    format!("CONFLICT ({kind}): Merge conflict in {path}"),
                ));
                if let Some(side) = ours.or(theirs) {
                    files.insert(
                        path,
                        RemergeFile {
                            mode: side.mode,
                            oid: Some(side.oid),
                            bytes: None,
                        },
                    );
                }
            }
        }
    }
    Ok((files, msgs))
}

/// Three-way merge of commit tips (base = their merge base) into the index
/// and work tree, with conflict marker labels.
pub(crate) fn merge_three_way_labeled(
    repo: &mut Repository,
    work: &Path,
    ours: &Oid,
    theirs: &Oid,
    ours_checked_out: bool,
    labels: &MergeLabels,
) -> CliResult<MergeResult> {
    // Without a common commit everything was added on its side: `--allow-unrelated-histories`,
    // which the caller has asked for.
    let base = match merge_base_tree(repo, ours, theirs)? {
        Some(base) => base,
        None => crate::cmd::merge_strategies::empty_tree(repo)?,
    };
    let ours_c = load_commit(repo, ours)?;
    let theirs_c = load_commit(repo, theirs)?;
    merge_trees_worktree(
        repo,
        work,
        &base,
        &ours_c.tree,
        &theirs_c.tree,
        ours_checked_out,
        labels,
    )
}

/// Three-way merge of trees with an explicit base (cherry-pick / revert use
/// the picked commit's parent, or the commit itself) into the index and work
/// tree; the index is rebuilt from the merge result.
pub(crate) fn merge_trees_worktree(
    repo: &mut Repository,
    work: &Path,
    base_tree: &Oid,
    ours_tree: &Oid,
    theirs_tree: &Oid,
    ours_checked_out: bool,
    labels: &MergeLabels,
) -> CliResult<MergeResult> {
    let _lock = crate::index_lock::keep(repo)?;
    let keep = ours_checked_out;
    let eol = EolConfig::load(repo.git_dir());
    let merged_eol = (!labels.merged_as_stored).then_some(&eol);
    let mut plan = plan_trees(repo, base_tree, ours_tree, theirs_tree, labels)?;
    untracked::refuse_outside(repo, work, &plan.ops, keep, labels.writes_outside)?;
    let (outside, texts) = match labels.writes_outside {
        true => Default::default(),
        false => untracked::leave_outside(repo, work, &mut plan.ops, keep)?,
    };
    let mut entries = plan.entries;
    let conflicts = plan.conflicts;
    let auto_merged = plan.auto_merged;
    let words = plan.words;
    let binary = plan.binary;
    edited::refuse_edited(repo, work, &plan.ops, keep)?;
    untracked::refuse_untracked(repo, work, &plan.ops, keep)?;
    for text in plan.made.into_values().chain(texts) {
        let format = repo.object_format();
        repo.store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, text))?;
    }
    // Remove deleted paths before writing so replaced symlinks are unlinked first.
    let files = crate::cmd::file_record::FileRecords::load(repo)?;
    let before = crate::util::read_index(repo)?;
    let written = records::paths_written(&plan.ops, keep);
    let records = records::Records::new(repo, work, &before, files, &written);
    let deferred = removed::remove(work, plan.ops, &before);
    let mut room = crate::cmd::replay_room::Room::new(work, |_: &str| false);
    for op in &deferred {
        match op {
            WorkOp::Merged { path, .. }
            | WorkOp::ConflictText { path, .. }
            | WorkOp::Conflict { path, .. } => {
                room.make(path, false);
                crate::cmd::switch_tree::verify_no_symlink_ancestors(work, path)?;
            }
            WorkOp::Write { path, side, ours } if !(keep && *ours) => {
                room.make(path, side.mode == 0o160000);
                crate::cmd::switch_tree::verify_no_symlink_ancestors(work, path)?;
            }
            _ => {}
        }
    }
    let mut fresh = Vec::new();
    for op in deferred {
        match op {
            WorkOp::Merged { path, bytes, mode } => {
                let format = repo.object_format();
                let oid = repo
                    .store_mut()
                    .put(format, &RawObject::new(ObjectKind::Blob, bytes.clone()))?;
                write_text(repo, work, &path, (mode, &bytes), merged_eol)?;
                fresh.push(entry_of_written(work, &path, oid, mode)?);
            }
            WorkOp::ConflictText { path, bytes, mode } => {
                write_text(repo, work, &path, (mode, &bytes), merged_eol)?;
            }
            WorkOp::Write { path, side, ours } => {
                if !(keep && ours) {
                    let is_free = side.mode != 0o160000
                        || crate::cmd::switch_tree::clear_moved(
                            repo, work, &path, &side.oid, &before,
                        )?;
                    if is_free {
                        write_blob(repo, work, &eol, &path, &side)?;
                    }
                    if side.mode != 0o160000 {
                        fresh.push(entry_of_written(work, &path, side.oid, side.mode)?);
                    }
                }
            }
            WorkOp::Remove(_) => {}
            // Ours stays: also with the user's edit in it.
            WorkOp::Conflict {
                ours: Some(ours),
                theirs: None,
                ..
            } if keep && ours.mode != 0o160000 => {}
            WorkOp::Conflict { path, ours, theirs } => {
                write_conflict_file(repo, work, &eol, &path, ours.as_ref(), theirs.as_ref())?;
            }
        }
    }

    records.keep(&mut entries);
    record_written(&mut entries, fresh);
    let version = crate::cmd::marked::keep(repo, before.entries, &mut entries);
    for e in entries.iter_mut().filter(|e| outside.contains(&e.path)) {
        crate::cmd::sparse_checkout::set_skip_worktree(e, true);
    }
    sort_entries(&mut entries);
    let index = Index {
        version,
        entries,
        extensions: Vec::new(),
    };
    write_index(repo, &index)?;

    if !conflicts.is_empty() {
        let mut stages: BTreeMap<String, [bool; 3]> = BTreeMap::new();
        for entry in index.entries.iter().filter(|e| e.stage() > 0) {
            stages.entry(entry.path.clone()).or_default()[usize::from(entry.stage()) - 1] = true;
        }
        return Ok(MergeResult {
            tree: None,
            conflicts,
            auto_merged,
            words,
            stages,
            binary,
        });
    }

    let tree = if index.entries.is_empty() {
        let obj = RawObject::new(ObjectKind::Tree, Vec::new());
        let format = repo.object_format();
        repo.store_mut().put(format, &obj)?
    } else {
        let format = repo.object_format();
        write_tree_from_index(repo.store_mut(), &index.entries, format)?
    };
    Ok(MergeResult {
        tree: Some(tree),
        conflicts,
        auto_merged,
        words,
        ..Default::default()
    })
}

/// Work-tree side effect of a planned three-way merge.
enum WorkOp {
    /// Write `side` at `path`; `ours` = the result equals our version.
    Write {
        path: String,
        side: Side,
        ours: bool,
    },
    Remove(String),
    Conflict {
        path: String,
        ours: Option<Side>,
        theirs: Option<Side>,
    },
    /// A clean content merge: store the blob and write it.
    Merged {
        path: String,
        bytes: Vec<u8>,
        mode: u32,
    },
    /// A conflicted content merge: write the file with markers.
    ConflictText {
        path: String,
        bytes: Vec<u8>,
        mode: u32,
    },
}

/// Pure three-way tree merge plan: result index entries (stage 0 or 1/2/3),
/// conflicted paths and the work-tree operations a checkout merge applies.
#[derive(Default)]
struct MergePlan {
    entries: Vec<IndexEntry>,
    conflicts: Vec<String>,
    ops: Vec<WorkOp>,
    auto_merged: Vec<String>,
    words: BTreeMap<String, Vec<String>>,
    binary: Vec<String>,
    /// Texts that are not in the repository yet.
    made: HashMap<Oid, Vec<u8>>,
}

#[allow(clippy::too_many_arguments)]
fn merge_path_sides(
    repo: &Repository,
    labels: &MergeLabels,
    path: &str,
    b: Option<&Side>,
    o: Option<&Side>,
    t: Option<&Side>,
    ours_at_target: bool,
    plan: &mut MergePlan,
) -> CliResult<()> {
    let take = |entries: &mut Vec<IndexEntry>, path: &str, s: &Side, ours: bool| {
        entries.push(stage0(path, s));
        WorkOp::Write {
            path: path.to_string(),
            side: s.clone(),
            ours: ours && ours_at_target,
        }
    };
    match (b, o, t) {
        (None, None, None) => {}
        // A change of the file mode alone is a change too.
        (_, Some(y), Some(z)) if y == z => {
            plan.ops.push(take(&mut plan.entries, path, y, true));
        }
        (Some(x), Some(y), Some(z)) if x == y => {
            // unchanged in ours -> take theirs
            plan.ops.push(take(&mut plan.entries, path, z, false));
        }
        (Some(x), Some(y), Some(z)) if x == z => {
            // unchanged in theirs -> take ours
            plan.ops.push(take(&mut plan.entries, path, y, true));
        }
        (None, Some(y), None) => plan.ops.push(take(&mut plan.entries, path, y, true)),
        (None, None, Some(z)) => plan.ops.push(take(&mut plan.entries, path, z, false)),
        // deleted in both, or deleted on one side and unchanged on the other
        (Some(_), None, None) => plan.ops.push(WorkOp::Remove(path.to_string())),
        (Some(x), Some(y), None) if x == y => {
            plan.ops.push(WorkOp::Remove(path.to_string()));
        }
        (Some(x), None, Some(z)) if x == z => {
            plan.ops.push(WorkOp::Remove(path.to_string()));
        }
        (_, Some(y), Some(z))
            if y.mode != 0o160000
                && z.mode != 0o160000
                && (y.mode == 0o120000 || z.mode == 0o120000) =>
        {
            // The target of a link is not merged line by line, nor with a file: ours stays.
            plan.conflicts.push(path.to_string());
            if let Some(x) = b {
                plan.entries.push(stage_n(path, x, 1));
            }
            plan.entries.push(stage_n(path, y, 2));
            plan.entries.push(stage_n(path, z, 3));
            plan.ops.push(WorkOp::Write {
                path: path.to_string(),
                side: y.clone(),
                ours: ours_at_target,
            });
        }
        // One side changed the mode, the other the text.
        (Some(x), Some(y), Some(z)) if y.oid == z.oid || y.oid == x.oid || z.oid == x.oid => {
            let side = Side {
                mode: merge_mode(Some(x.mode), y.mode, z.mode),
                oid: if y.oid == x.oid { z.oid } else { y.oid },
            };
            plan.ops
                .push(take(&mut plan.entries, path, &side, side == *y));
        }
        (_, Some(y), Some(z)) if y.mode != 0o160000 && z.mode != 0o160000 => {
            // Both sides changed the content: line-level three-way merge.
            let blob = |s: &Side| match plan.made.get(&s.oid) {
                Some(text) => CliResult::Ok(text.clone()),
                None => Ok(repo.get_object(&s.oid)?.payload),
            };
            let base = b.map(blob).transpose()?;
            let m = merge_content(repo, path, base.as_deref(), &blob(y)?, &blob(z)?, labels)?;
            if m.merged {
                plan.auto_merged.push(path.to_string());
            }
            if m.binary {
                plan.binary.push(path.to_string());
            }
            let mode = merge_mode(b.map(|x| x.mode), y.mode, z.mode);
            // Added on both sides with different modes: git records a conflict.
            let conflicted = m.conflict || (b.is_none() && y.mode != z.mode);
            let merged = m.bytes;
            if !conflicted {
                let oid =
                    RawObject::new(ObjectKind::Blob, merged.clone()).oid(repo.object_format())?;
                let side = Side { mode, oid };
                if ours_at_target && side == *y && !labels.merged_as_stored {
                    // Git does not touch the file then, also with an edit in it. `resolve` does.
                    plan.ops.push(take(&mut plan.entries, path, y, true));
                    return Ok(());
                }
                plan.entries.push(stage0(path, &side));
                plan.ops.push(WorkOp::Merged {
                    path: path.to_string(),
                    bytes: merged,
                    mode,
                });
                return Ok(());
            }
            plan.conflicts.push(path.to_string());
            if let Some(x) = b {
                plan.entries.push(stage_n(path, x, 1));
            }
            plan.entries.push(stage_n(path, y, 2));
            plan.entries.push(stage_n(path, z, 3));
            plan.ops.push(WorkOp::ConflictText {
                path: path.to_string(),
                bytes: merged,
                mode,
            });
        }
        _ => {
            // Conflict: stages 1/2/3 + markers
            plan.conflicts.push(path.to_string());
            if let Some(x) = b {
                plan.entries.push(stage_n(path, x, 1));
            }
            if let Some(y) = o {
                plan.entries.push(stage_n(path, y, 2));
            }
            if let Some(z) = t {
                plan.entries.push(stage_n(path, z, 3));
            }
            plan.ops.push(WorkOp::Conflict {
                path: path.to_string(),
                ours: o.cloned(),
                theirs: t.cloned(),
            });
        }
    }
    Ok(())
}

/// Merge three trees in memory (git-merge-tree): writes result tree objects
/// only — never the index or the work tree. Returns the result tree when
/// conflict-free, else the conflicted paths.
/// Cite: <https://git-scm.com/docs/git-merge-tree>
pub(crate) fn merge_trees_in_memory(
    repo: &mut Repository,
    base: &Oid,
    ours: &Oid,
    theirs: &Oid,
) -> CliResult<MergeResult> {
    let mut plan = plan_trees(repo, base, ours, theirs, &MergeLabels::default())?;
    if !plan.conflicts.is_empty() {
        return Ok(MergeResult {
            tree: None,
            conflicts: plan.conflicts,
            auto_merged: plan.auto_merged,
            words: plan.words,
            ..Default::default()
        });
    }
    sort_entries(&mut plan.entries);
    let format = repo.object_format();
    for text in plan.made.into_values() {
        repo.store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, text))?;
    }
    for op in &plan.ops {
        if let WorkOp::Merged { bytes, .. } = op {
            repo.store_mut()
                .put(format, &RawObject::new(ObjectKind::Blob, bytes.clone()))?;
        }
    }
    let tree = if plan.entries.is_empty() {
        let obj = RawObject::new(ObjectKind::Tree, Vec::new());
        repo.store_mut().put(format, &obj)?
    } else {
        write_tree_from_index(repo.store_mut(), &plan.entries, format)?
    };
    Ok(MergeResult {
        tree: Some(tree),
        conflicts: Vec::new(),
        auto_merged: plan.auto_merged,
        words: plan.words,
        ..Default::default()
    })
}

fn load_commit(repo: &Repository, oid: &Oid) -> CliResult<Commit> {
    let obj = repo.get_object(oid)?;
    if obj.kind != ObjectKind::Commit {
        return Err(CliError::Msg(format!("{} is not a commit", oid.to_hex())));
    }
    let mut commit = Commit::decode(&obj.payload)?;
    if repo.is_shallow_commit(oid) {
        commit.parents.clear();
    }
    Ok(commit)
}

fn blob_sides(repo: &Repository, tree: &Oid) -> CliResult<BTreeMap<String, Side>> {
    let mut out = BTreeMap::new();
    walk_tree(repo, tree, "", &mut out)?;
    Ok(out)
}

fn walk_tree(
    repo: &Repository,
    tree_oid: &Oid,
    prefix: &str,
    out: &mut BTreeMap<String, Side>,
) -> CliResult<()> {
    let obj = repo.get_object(tree_oid)?;
    if obj.kind != ObjectKind::Tree {
        return Err(CliError::Msg(format!("not a tree {}", tree_oid.to_hex())));
    }
    let tree = arks_object::Tree::decode(&obj.payload, repo.oid_kind())?;
    for e in tree.entries {
        let path = if prefix.is_empty() {
            e.name.clone()
        } else {
            format!("{prefix}/{}", e.name)
        };
        match e.mode {
            TreeMode::Tree => walk_tree(repo, &e.oid, &path, out)?,
            TreeMode::Gitlink => {
                // Treat gitlink as opaque blob-like for merge (no recurse).
                out.insert(
                    path,
                    Side {
                        mode: 0o160000,
                        oid: e.oid,
                    },
                );
            }
            TreeMode::File | TreeMode::Executable | TreeMode::Symlink => {
                let mode = match e.mode {
                    TreeMode::Executable => 0o100755,
                    TreeMode::Symlink => 0o120000,
                    _ => 0o100644,
                };
                out.insert(path, Side { mode, oid: e.oid });
            }
        }
    }
    Ok(())
}

fn stage0(path: &str, s: &Side) -> IndexEntry {
    stage_n(path, s, 0)
}

fn stage_n(path: &str, s: &Side, stage: u16) -> IndexEntry {
    let flags = ((stage & 3) << 12) | ((path.len().min(0x0fff)) as u16);
    IndexEntry {
        ctime_sec: 0,
        ctime_nsec: 0,
        mtime_sec: 0,
        mtime_nsec: 0,
        dev: 0,
        ino: 0,
        mode: s.mode,
        uid: 0,
        gid: 0,
        size: 0,
        oid: s.oid,
        flags,
        flags_extended: None,
        path: path.to_owned(),
    }
}

/// Write one version of the file at `path` with the bytes that are stored.
pub(crate) fn write_version(
    repo: &Repository,
    work: &Path,
    path: &str,
    (mode, oid): (u32, Oid),
) -> CliResult<()> {
    let eol = EolConfig::load(repo.git_dir());
    write_blob(repo, work, &eol, path, &Side { mode, oid })
}

fn write_blob(
    repo: &Repository,
    work: &Path,
    eol: &EolConfig,
    path: &str,
    s: &Side,
) -> CliResult<()> {
    crate::cmd::switch_tree::ensure_safe_parent_dir(work, path)?;
    let abs = work.join(path);
    if s.mode == 0o160000 {
        fs::create_dir_all(&abs)?;
        return Ok(());
    }
    let obj = repo.get_object(&s.oid)?;
    if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_dir()) {
        return Err(CliError::Msg(format!("{path}: directory in the way")));
    }
    if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = fs::remove_file(&abs);
    }
    if s.mode == 0o120000 {
        let _ = fs::remove_file(&abs);
        crate::cmd::entry_mode::write_link(repo, &abs, &obj.payload)?;
    } else {
        write_text(repo, work, path, (s.mode, &obj.payload), Some(eol))?;
    }
    Ok(())
}

/// Write a file, with `eol` with the line ends that a checkout writes.
fn write_text(
    repo: &Repository,
    work: &Path,
    path: &str,
    (mode, bytes): (u32, &[u8]),
    eol: Option<&EolConfig>,
) -> CliResult<()> {
    crate::cmd::switch_tree::ensure_safe_parent_dir(work, path)?;
    let abs = work.join(path);
    if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = fs::remove_file(&abs);
    }
    match eol {
        Some(eol) => eol.write_file(repo, work, path, bytes)?,
        None => fs::write(&abs, bytes)?,
    }
    set_exec(&abs, mode)
}

fn write_conflict_file(
    repo: &Repository,
    work: &Path,
    eol: &EolConfig,
    path: &str,
    ours: Option<&Side>,
    theirs: Option<&Side>,
) -> CliResult<()> {
    // Modify/delete: the surviving version is left in the tree as it is,
    // without markers (git-merge(1), "deleted in ... Version ... left in tree").
    if let (Some(kept), None) | (None, Some(kept)) = (ours, theirs)
        && kept.mode != 0o160000
    {
        if kept.mode == 0o120000 {
            return write_blob(repo, work, eol, path, kept);
        }
        let blob = repo.get_object(&kept.oid)?;
        return write_text(repo, work, path, (kept.mode, &blob.payload), Some(eol));
    }
    let mut body = String::new();
    body.push_str("<<<<<<< ours\n");
    if let Some(o) = ours
        && o.mode != 0o160000
    {
        let obj = repo.get_object(&o.oid)?;
        body.push_str(&String::from_utf8_lossy(&obj.payload));
        if !body.ends_with('\n') {
            body.push('\n');
        }
    }
    body.push_str("=======\n");
    if let Some(t) = theirs
        && t.mode != 0o160000
    {
        let obj = repo.get_object(&t.oid)?;
        body.push_str(&String::from_utf8_lossy(&obj.payload));
        if !body.ends_with('\n') {
            body.push('\n');
        }
    }
    body.push_str(">>>>>>> theirs\n");
    crate::cmd::switch_tree::ensure_safe_parent_dir(work, path)?;
    let abs = work.join(path);
    if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = fs::remove_file(&abs);
    }
    Ok(eol.write_file(repo, work, path, body.as_bytes())?)
}

/// Conflict marker labels and style for content merges.
#[derive(Clone, Debug)]
pub(crate) struct MergeLabels {
    pub ours: String,
    pub base: String,
    pub theirs: String,
    /// `merge.conflictStyle=diff3` / `--conflict=diff3`: show the base too.
    pub diff3: bool,
    /// `-X ours` / `-X theirs` / `-X union`: resolve conflicting hunks.
    pub favor: Favor,
    /// `-X no-renames`, `-X find-renames`.
    pub renames: Renames,
    /// The number of characters in a conflict marker.
    pub marker: usize,
    /// `-s resolve`: merged contents go into the work tree with the line ends that are stored.
    pub merged_as_stored: bool,
    /// `stash`: new files outside of the sparse patterns are written, too.
    pub writes_outside: bool,
}

/// Side taken for conflicting hunks of a content merge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Favor {
    #[default]
    None,
    Ours,
    Theirs,
    Union,
}

impl Default for MergeLabels {
    fn default() -> Self {
        Self {
            ours: "ours".into(),
            base: "base".into(),
            theirs: "theirs".into(),
            diff3: false,
            favor: Favor::None,
            renames: Renames::default(),
            marker: MARKER,
            merged_as_stored: false,
            writes_outside: false,
        }
    }
}

/// Line-level three-way merge, the one of `merge-file`. Returns the merged bytes and
/// whether any conflict was written.
/// Cite: <https://git-scm.com/docs/git-merge-file> (behaviour, not code).
pub(crate) fn merge_text(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
    labels: &MergeLabels,
) -> (Vec<u8>, bool) {
    merge_text_with(base, ours, theirs, labels, labels.marker)
}

/// The same with conflict markers of `marker` characters.
pub(crate) fn merge_text_with(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
    labels: &MergeLabels,
    marker: usize,
) -> (Vec<u8>, bool) {
    use crate::cmd::plumbing_ext::{MergeFavor, MergeStyle, merge_three};
    let style = if labels.diff3 {
        MergeStyle::Diff3
    } else {
        MergeStyle::Merge
    };
    let favor = match labels.favor {
        Favor::None => MergeFavor::None,
        Favor::Ours => MergeFavor::Ours,
        Favor::Theirs => MergeFavor::Theirs,
        Favor::Union => MergeFavor::Union,
    };
    let names = [&*labels.ours, &*labels.base, &*labels.theirs];
    let (merged, conflicts) = merge_three(base, ours, theirs, names, style, favor, marker);
    (merged, conflicts > 0)
}

#[cfg(test)]
mod line_merge_tests {
    use super::*;

    #[test]
    fn clean_and_conflicting_merges() {
        let l = MergeLabels::default();
        let (m, c) = merge_text(b"1\n2\n3\n", b"ONE\n2\n3\n", b"1\n2\n3\n4\n", &l);
        assert!(!c);
        assert_eq!(m, b"ONE\n2\n3\n4\n");
        let (m, c) = merge_text(b"1\n2\n3\n", b"1\n2\nX\n", b"1\n2\nY\n", &l);
        assert!(c);
        assert_eq!(
            m,
            b"1\n2\n<<<<<<< ours\nX\n=======\nY\n>>>>>>> theirs\n".to_vec()
        );
    }

    /// Distant changes in a file too large for one table are merged; a large range without
    /// a line to hold on to is one change, so it conflicts.
    #[test]
    fn large_files() {
        let l = MergeLabels::default();
        let text = |change: &dyn Fn(usize) -> Option<&'static str>| -> Vec<u8> {
            (0..9000)
                .map(|k| match change(k) {
                    Some(line) => format!("{line}\n"),
                    None if k % 3 == 0 => "}\n".into(),
                    None => format!("line {k}\n"),
                })
                .collect::<String>()
                .into_bytes()
        };
        let edit =
            |at: [usize; 2], line: &'static str| text(&move |k| at.contains(&k).then_some(line));
        let (base, ours, theirs) = (text(&|_| None), edit([1, 8998], "O"), edit([4, 8995], "T"));
        let (merged, conflict) = merge_text(&base, &ours, &theirs, &l);
        assert!(!conflict);
        let both = |k: usize| match k {
            1 | 8998 => Some("O"),
            4 | 8995 => Some("T"),
            _ => None,
        };
        assert!(merged == text(&both));

        let two = |swap: bool| -> Vec<u8> {
            (0..60_000usize)
                .flat_map(|k| {
                    if (k * k / 7) % 2 == usize::from(swap) {
                        *b"a\n"
                    } else {
                        *b"b\n"
                    }
                })
                .collect()
        };
        let mut ours = two(true);
        ours.extend(b"c\n");
        let (_, conflict) = merge_text(&two(false), &ours, b"d\n", &l);
        assert!(conflict);
    }
}
