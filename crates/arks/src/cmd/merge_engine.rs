//! Three-way tree merge for M15 Fs-2 (diverged histories).
//!
//! Cite: <https://git-scm.com/docs/git-merge>, <https://git-scm.com/docs/git-merge-base>
//! Paths changed on both sides get a line-level three-way content merge;
//! conflicted paths land as index stages 1/2/3 + worktree conflict markers.

mod base_tree;
mod check;
mod edited;
mod records;
mod removed;
mod untracked;

pub(crate) use base_tree::{merge_base_tree, tree_of_bases};
pub(crate) use check::may_merge_in_worktree;
pub(crate) use edited::{edited, mode_counts, touched};
pub(crate) use untracked::{
    ignored_in_the_way, in_the_place_of, refused_as, untracked_in_the_way, would_be_overwritten,
};

use crate::cmd::merge_driver::{merge_content, merge_mode};
use crate::cmd::merge_helpers::set_exec;
use crate::error::{CliError, CliResult};
use crate::util::write_index;
use crate::write_tree::write_tree_from_index;
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::{Commit, ObjectKind, RawObject, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Clone, PartialEq)]
struct Side {
    mode: u32,
    oid: Oid,
}

#[derive(Default)]
pub(crate) struct MergeResult {
    pub tree: Option<Oid>,
    pub conflicts: Vec<String>,
    /// Paths that went through a content merge (git prints `Auto-merging`).
    pub auto_merged: Vec<String>,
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
    for op in plan.ops {
        match op {
            WorkOp::Write { path, side, .. } => {
                files.insert(
                    path,
                    RemergeFile {
                        mode: side.mode,
                        oid: Some(side.oid),
                        bytes: None,
                    },
                );
            }
            WorkOp::Remove(_) => {}
            WorkOp::Merged { path, bytes, mode } | WorkOp::ConflictText { path, bytes, mode } => {
                if plan.conflicts.contains(&path) {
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
    let base = merge_base_tree(repo, ours, theirs)?
        .ok_or_else(|| CliError::Msg("merge: no common ancestor".into()))?;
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
    let keep = ours_checked_out;
    let plan = plan_trees(repo, base_tree, ours_tree, theirs_tree, labels)?;
    let mut entries = plan.entries;
    let conflicts = plan.conflicts;
    let auto_merged = plan.auto_merged;
    edited::refuse_edited(repo, work, &plan.ops, keep)?;
    untracked::refuse_untracked(repo, work, &plan.ops, keep)?;
    // Remove deleted paths before writing so replaced symlinks are unlinked first.
    let files = crate::cmd::file_record::FileRecords::load(repo)?;
    let before = crate::util::read_index(repo)?;
    let written = records::paths_written(&plan.ops, keep);
    let records = records::Records::new(repo, work, &before, files, &written);
    let deferred = removed::remove(work, plan.ops, &before);
    for op in &deferred {
        match op {
            WorkOp::Merged { path, .. }
            | WorkOp::ConflictText { path, .. }
            | WorkOp::Conflict { path, .. } => {
                crate::cmd::switch_tree::verify_no_symlink_ancestors(work, path)?;
            }
            WorkOp::Write { path, ours, .. } if !(keep && *ours) => {
                crate::cmd::switch_tree::verify_no_symlink_ancestors(work, path)?;
            }
            _ => {}
        }
    }
    for op in deferred {
        match op {
            WorkOp::Merged { path, bytes, mode } => {
                let format = repo.object_format();
                repo.store_mut()
                    .put(format, &RawObject::new(ObjectKind::Blob, bytes.clone()))?;
                crate::cmd::switch_tree::ensure_safe_parent_dir(work, &path)?;
                let abs = work.join(&path);
                if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
                    let _ = fs::remove_file(&abs);
                }
                fs::write(&abs, bytes)?;
                set_exec(&abs, mode)?;
            }
            WorkOp::ConflictText { path, bytes, mode } => {
                crate::cmd::switch_tree::ensure_safe_parent_dir(work, &path)?;
                let abs = work.join(&path);
                if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
                    let _ = fs::remove_file(&abs);
                }
                fs::write(&abs, bytes)?;
                set_exec(&abs, mode)?;
            }
            WorkOp::Write { path, side, ours } => {
                if !(keep && ours) {
                    if side.mode == 0o160000 {
                        crate::cmd::switch_tree::clear_moved(work, &path, &side.oid, &before)?;
                    }
                    write_blob(repo, work, &path, &side)?;
                }
            }
            WorkOp::Remove(_) => {}
            WorkOp::Conflict { path, ours, theirs } => {
                write_conflict_file(repo, work, &path, ours.as_ref(), theirs.as_ref())?;
            }
        }
    }

    records.keep(&mut entries);
    keep_skip_worktree_marks(repo, &mut entries)?;
    sort_entries(&mut entries);
    let index = Index {
        version: 2,
        entries,
        extensions: Vec::new(),
    };
    write_index(repo, &index)?;

    if !conflicts.is_empty() {
        return Ok(MergeResult {
            tree: None,
            conflicts,
            auto_merged,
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
struct MergePlan {
    entries: Vec<IndexEntry>,
    conflicts: Vec<String>,
    ops: Vec<WorkOp>,
    auto_merged: Vec<String>,
}

fn detect_renames(
    repo: &Repository,
    base_side: &BTreeMap<String, Side>,
    side: &BTreeMap<String, Side>,
) -> CliResult<BTreeMap<String, String>> {
    let deleted: Vec<&String> = base_side
        .iter()
        .filter(|(p, s)| s.mode != 0o160000 && !side.contains_key(*p))
        .map(|(p, _)| p)
        .collect();
    let added: Vec<&String> = side
        .iter()
        .filter(|(p, s)| s.mode != 0o160000 && !base_side.contains_key(*p))
        .map(|(p, _)| p)
        .collect();
    if deleted.is_empty() || added.is_empty() {
        return Ok(BTreeMap::new());
    }

    let mut renames = BTreeMap::new();
    let mut used_del: HashSet<&str> = HashSet::new();
    let mut used_add: HashSet<&str> = HashSet::new();

    // Phase 1: exact OID match in deterministic sorted order.
    for d in &deleted {
        let bs = &base_side[*d];
        for a in &added {
            if used_add.contains(a.as_str()) {
                continue;
            }
            let ts = &side[*a];
            if bs.oid == ts.oid && (bs.mode == 0o120000) == (ts.mode == 0o120000) {
                renames.insert((*d).clone(), (*a).clone());
                used_del.insert(d.as_str());
                used_add.insert(a.as_str());
                break;
            }
        }
    }

    // Phase 2: line-multiset similarity (>= 50%) for remaining non-binary regular blobs.
    let load_text = |s: &Side| -> CliResult<Option<Vec<u8>>> {
        if s.mode == 0o120000 || s.mode == 0o160000 {
            return Ok(None);
        }
        let bytes = repo.get_object(&s.oid)?.payload;
        if bytes.is_empty() || bytes[..bytes.len().min(8000)].contains(&0) {
            return Ok(None);
        }
        Ok(Some(bytes))
    };

    let mut del_blobs: Vec<(&str, Vec<u8>)> = Vec::new();
    for d in &deleted {
        if !used_del.contains(d.as_str())
            && let Some(bytes) = load_text(&base_side[*d])?
        {
            del_blobs.push((d.as_str(), bytes));
        }
    }
    let mut add_blobs: Vec<(&str, Vec<u8>)> = Vec::new();
    for a in &added {
        if !used_add.contains(a.as_str())
            && let Some(bytes) = load_text(&side[*a])?
        {
            add_blobs.push((a.as_str(), bytes));
        }
    }

    if del_blobs.is_empty() || add_blobs.is_empty() {
        return Ok(renames);
    }

    let mut candidates: Vec<(u64, &str, &str)> = Vec::new();
    for (d, old_bytes) in &del_blobs {
        let mut counts: HashMap<&[u8], usize> = HashMap::new();
        for line in old_bytes.split_inclusive(|&b| b == b'\n') {
            *counts.entry(line).or_insert(0) += 1;
        }
        for (a, new_bytes) in &add_blobs {
            let max_len = old_bytes.len().max(new_bytes.len());
            if max_len == 0 {
                continue;
            }
            let mut rem = counts.clone();
            let mut shared: usize = 0;
            for line in new_bytes.split_inclusive(|&b| b == b'\n') {
                if let Some(c) = rem.get_mut(line)
                    && *c > 0
                {
                    *c -= 1;
                    shared += line.len();
                }
            }
            let score = (shared as u64 * 100) / (max_len as u64);
            if score >= 50 {
                candidates.push((score, d, a));
            }
        }
    }
    candidates.sort_by(|x, y| {
        y.0.cmp(&x.0)
            .then_with(|| x.1.cmp(y.1))
            .then_with(|| x.2.cmp(y.2))
    });
    for (_, d, a) in candidates {
        if used_del.insert(d) && used_add.insert(a) {
            renames.insert(d.to_string(), a.to_string());
        } else {
            // Ensure partial insert doesn't lock one side if the other was already used.
            if !renames.contains_key(d) {
                used_del.remove(d);
            }
        }
    }
    Ok(renames)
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
        (_, Some(y), Some(z)) if y.mode != 0o160000 && z.mode != 0o160000 => {
            // Both sides changed the content: line-level three-way merge.
            let blob = |s: &Side| -> CliResult<Vec<u8>> { Ok(repo.get_object(&s.oid)?.payload) };
            let base = b.map(blob).transpose()?;
            let m = merge_content(repo, path, base.as_deref(), &blob(y)?, &blob(z)?, labels)?;
            if m.merged {
                plan.auto_merged.push(path.to_string());
            }
            let mode = merge_mode(b.map(|x| x.mode), y.mode, z.mode);
            // Added on both sides with different modes: git records a conflict.
            let conflicted = m.conflict || (b.is_none() && y.mode != z.mode);
            let merged = m.bytes;
            if !conflicted {
                let oid =
                    RawObject::new(ObjectKind::Blob, merged.clone()).oid(repo.object_format())?;
                plan.entries.push(stage0(path, &Side { mode, oid }));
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

fn plan_trees(
    repo: &Repository,
    base: &Oid,
    ours: &Oid,
    theirs: &Oid,
    labels: &MergeLabels,
) -> CliResult<MergePlan> {
    let base_side = blob_sides(repo, base)?;
    let ours_side = blob_sides(repo, ours)?;
    let theirs_side = blob_sides(repo, theirs)?;

    let ours_renames = detect_renames(repo, &base_side, &ours_side)?;
    let theirs_renames = detect_renames(repo, &base_side, &theirs_side)?;

    let mut plan = MergePlan {
        entries: Vec::new(),
        conflicts: Vec::new(),
        ops: Vec::new(),
        auto_merged: Vec::new(),
    };
    let mut handled: BTreeSet<String> = BTreeSet::new();

    for (old_p, b_p) in &ours_renames {
        if handled.contains(old_p) || handled.contains(b_p) {
            continue;
        }
        if let Some(c_p) = theirs_renames.get(old_p) {
            if b_p != c_p {
                if !handled.contains(c_p) {
                    handled.insert(old_p.clone());
                    handled.insert(b_p.clone());
                    handled.insert(c_p.clone());
                    plan.ops.push(WorkOp::Remove(old_p.clone()));
                    plan.conflicts.push(old_p.clone());
                    if let Some(x) = base_side.get(old_p) {
                        plan.entries.push(stage_n(old_p, x, 1));
                    }
                    if let Some(y) = ours_side.get(b_p) {
                        plan.entries.push(stage_n(b_p, y, 2));
                        plan.ops.push(WorkOp::Write {
                            path: b_p.clone(),
                            side: y.clone(),
                            ours: true,
                        });
                    }
                    if let Some(z) = theirs_side.get(c_p) {
                        plan.entries.push(stage_n(c_p, z, 3));
                        plan.ops.push(WorkOp::Write {
                            path: c_p.clone(),
                            side: z.clone(),
                            ours: false,
                        });
                    }
                }
            } else {
                handled.insert(old_p.clone());
                handled.insert(b_p.clone());
                plan.ops.push(WorkOp::Remove(old_p.clone()));
                merge_path_sides(
                    repo,
                    labels,
                    b_p,
                    base_side.get(old_p),
                    ours_side.get(b_p),
                    theirs_side.get(b_p),
                    true,
                    &mut plan,
                )?;
            }
        } else if theirs_side.contains_key(old_p) && !theirs_side.contains_key(b_p) {
            handled.insert(old_p.clone());
            handled.insert(b_p.clone());
            plan.ops.push(WorkOp::Remove(old_p.clone()));
            merge_path_sides(
                repo,
                labels,
                b_p,
                base_side.get(old_p),
                ours_side.get(b_p),
                theirs_side.get(old_p),
                true,
                &mut plan,
            )?;
        }
    }

    for (old_p, new_p) in &theirs_renames {
        if handled.contains(old_p) || handled.contains(new_p) {
            continue;
        }
        if !ours_renames.contains_key(old_p)
            && ours_side.contains_key(old_p)
            && !ours_side.contains_key(new_p)
        {
            handled.insert(old_p.clone());
            handled.insert(new_p.clone());
            plan.ops.push(WorkOp::Remove(old_p.clone()));
            merge_path_sides(
                repo,
                labels,
                new_p,
                base_side.get(old_p),
                ours_side.get(old_p),
                theirs_side.get(new_p),
                false,
                &mut plan,
            )?;
        }
    }

    let mut paths = BTreeSet::new();
    paths.extend(base_side.keys().cloned());
    paths.extend(ours_side.keys().cloned());
    paths.extend(theirs_side.keys().cloned());

    for path in paths {
        if handled.contains(&path) {
            continue;
        }
        merge_path_sides(
            repo,
            labels,
            &path,
            base_side.get(&path),
            ours_side.get(&path),
            theirs_side.get(&path),
            true,
            &mut plan,
        )?;
    }
    // A path our side does not have is not in the work tree through git: a
    // file there is the user's (for example kept by `rm --cached`).
    plan.ops
        .retain(|op| !matches!(op, WorkOp::Remove(p) if !ours_side.contains_key(p)));
    Ok(plan)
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
        });
    }
    sort_entries(&mut plan.entries);
    let format = repo.object_format();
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

/// A file outside a sparse checkout stays out when the merge does not change it. Without its
/// mark it would count as deleted.
fn keep_skip_worktree_marks(repo: &Repository, entries: &mut [IndexEntry]) -> CliResult<()> {
    let before = crate::util::read_index(repo)?.entries.into_iter();
    let marked = before.filter(|e| e.stage() == 0 && e.is_skip_worktree());
    let marked: BTreeMap<String, IndexEntry> = marked.map(|e| (e.path.clone(), e)).collect();
    for entry in entries.iter_mut().filter(|e| e.stage() == 0) {
        if let Some(old) = marked.get(&entry.path)
            && (old.oid, old.mode) == (entry.oid, entry.mode)
        {
            *entry = old.clone();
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

fn write_blob(repo: &Repository, work: &Path, path: &str, s: &Side) -> CliResult<()> {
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
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let target = std::ffi::OsStr::from_bytes(&obj.payload);
            std::os::unix::fs::symlink(target, &abs)?;
        }
        #[cfg(not(unix))]
        fs::write(&abs, &obj.payload)?;
    } else {
        fs::write(&abs, &obj.payload)?;
        set_exec(&abs, s.mode)?;
    }
    Ok(())
}

fn write_conflict_file(
    repo: &Repository,
    work: &Path,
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
            return write_blob(repo, work, path, kept);
        }
        crate::cmd::switch_tree::ensure_safe_parent_dir(work, path)?;
        let abs = work.join(path);
        if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
            let _ = fs::remove_file(&abs);
        }
        let blob = repo.get_object(&kept.oid)?;
        let out = crate::cmd::attr::EolConfig::load(repo.common_dir()).normalize_checkout(
            work,
            repo.common_dir(),
            path,
            &blob.payload,
        );
        fs::write(&abs, out.as_ref())?;
        return set_exec(&abs, kept.mode);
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
    fs::write(abs, body)?;
    Ok(())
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
    let (merged, conflicts) = merge_three(base, ours, theirs, names, style, favor, 7);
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
