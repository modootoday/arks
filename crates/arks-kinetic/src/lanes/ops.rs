//! High-level Kinetic Virtual Lane operations: create, list, status, assign,
//! unassign, auto-attribution, apply/unapply, isolated single-lane commit,
//! absorb routing, and K-Journal undo reversibility.

use crate::absorb::{flatten_tree_with_mode, plan_absorb};
use crate::atomic::now_ms;
use crate::conflict::{ConflictExpr, SameChangePolicy, merge_trees_algebraic};
use crate::envelope::{ChangeUid, Visibility, upsert_change_id_trailer};
use crate::error::KineticError;
use crate::index_beside::hold_index;
use crate::lanes::hunk::{hunk_matches_line_span, hunks_overlap, parse_hunk_spec};
use crate::lanes::projection::{
    WorkingTreeState, build_lane_commit_tree, commit_tree_oid, composite_committed_tree,
    composite_committed_tree_with_conflicts, compute_unassigned_changes, extract_pending_tree,
    materialize_tree_to_work_tree, materialize_tree_to_work_tree_against, oid_kind_for,
    preserve_paths_from_wt_tree, refresh_lane_hunks_after_base_shift, scan_working_tree,
    scan_working_tree_with_converter, snapshot_composite_wt_tree, sync_index_to_tree,
};
use crate::lanes::reverted::{reverted_message, reverted_paths_in_checkout, reverted_refusal};
use crate::lanes::stale::{
    drop_vanished_owned_files, lane_ref_missing, nothing_to_commit, restore_missing_lane_ref,
    vanished_owned_files,
};
use crate::lanes::store::{
    acquire_lane_scoped_lock, acquire_worktree_lock, cleanup_legacy_lane_lock,
    delete_lane as delete_lane_manifest, list_lanes, load_lane_op_snapshot, load_lanes_map,
    restore_lanes_map, save_lane, save_lane_op_snapshot, validate_lane_name,
    validate_repo_rel_path,
};
use crate::lanes::{
    AutoAttributeOutcome, CheckinConvertFn, CommitSignFn, HunkOwnership, LANE_SCHEMA_VERSION,
    LaneAbsorbAmbiguity, LaneAbsorbEntry, LaneAbsorbPlan, LaneApplyOutcome, LaneCommitOutcome,
    LaneConflictDetail, LaneDeleteOutcome, LaneOpSnapshot, LaneRecord, LaneRepairEntry,
    LaneRepairOutcome, LaneStatusEntry, LaneStatusReport, LaneUnapplyOutcome, LaneUndoOutcome,
    LeaseLaneScope, worktree_id_for_repo,
};
use crate::resolvers::ResolverRegistry;
use crate::store::{KineticCommitSpec, KineticStore};
use arks_lease::{
    IntentLeaseStore, PREFIX_INTENT_CHANGE, PREFIX_INTENT_PATH, PREFIX_INTENT_SYMBOL,
};
use arks_object::{Commit, ObjectKind, Signature, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn head_or_fallback_index_tree(repo: &Repository, fallback: Oid) -> Oid {
    repo.head_oid()
        .ok()
        .and_then(|h| commit_tree_oid(repo, &h).ok())
        .unwrap_or(fallback)
}

fn resolve_base_commit(repo: &Repository, base_rev: Option<&str>) -> Result<Oid, KineticError> {
    let oid = match base_rev {
        Some(rev) => {
            let trimmed = rev.trim();
            if let Ok(parsed) = Oid::from_hex(trimmed) {
                parsed
            } else if let Ok(resolved) = repo.refs().resolve(trimmed) {
                resolved
            } else {
                repo.refs().resolve(&format!("refs/heads/{trimmed}"))?
            }
        }
        None => repo.head_oid()?,
    };
    let raw = repo.get_object(&oid)?;
    if raw.kind != ObjectKind::Commit {
        return Err(KineticError::InvalidOp(format!(
            "lane base `{}` is not a commit object",
            oid.to_hex()
        )));
    }
    Ok(oid)
}

pub(crate) fn ensure_lane_owned_by_worktree(
    lane: &LaneRecord,
    cur_wt: &str,
    verb: &str,
) -> Result<(), KineticError> {
    if lane.applied && lane.effective_worktree_id() != cur_wt {
        return Err(KineticError::InvalidOp(format!(
            "cannot {verb} lane `{}`: lane is applied in worktree `{}` (current worktree is `{cur_wt}`)",
            lane.name,
            lane.effective_worktree_id()
        )));
    }
    Ok(())
}

fn collect_managed_paths(
    base_flat: &BTreeMap<String, (TreeMode, Oid)>,
    lanes: &BTreeMap<String, LaneRecord>,
    worktree_id: &str,
) -> BTreeSet<String> {
    let mut paths: BTreeSet<String> = base_flat.keys().cloned().collect();
    for lane in lanes.values() {
        if lane.is_applied_in(worktree_id) {
            for f in &lane.owned_files {
                paths.insert(f.clone());
            }
            for h in &lane.owned_hunks {
                paths.insert(h.path.clone());
            }
        }
    }
    paths
}

fn detect_lane_conflicts(
    applied_lanes: &[&LaneRecord],
    wt: &WorkingTreeState,
) -> Vec<LaneConflictDetail> {
    let mut conflicts = Vec::new();
    for (i, a) in applied_lanes.iter().enumerate() {
        for b in applied_lanes.iter().skip(i + 1) {
            for file in &a.owned_files {
                if b.owned_files.contains(file) {
                    conflicts.push(LaneConflictDetail {
                        lane: a.name.clone(),
                        other_lane: Some(b.name.clone()),
                        path: file.clone(),
                        base_start: 1,
                        base_count: 0,
                        reason: format!(
                            "file `{file}` is owned by both `{}` and `{}`",
                            a.name, b.name
                        ),
                    });
                }
                for bh in b.owned_hunks.iter().filter(|h| &h.path == file) {
                    conflicts.push(LaneConflictDetail {
                        lane: a.name.clone(),
                        other_lane: Some(b.name.clone()),
                        path: file.clone(),
                        base_start: bh.base_start,
                        base_count: bh.base_count,
                        reason: format!(
                            "file `{file}` owned by `{}` overlaps hunk in `{}`",
                            a.name, b.name
                        ),
                    });
                }
            }
            for ah in &a.owned_hunks {
                if b.owned_files.contains(&ah.path) {
                    conflicts.push(LaneConflictDetail {
                        lane: a.name.clone(),
                        other_lane: Some(b.name.clone()),
                        path: ah.path.clone(),
                        base_start: ah.base_start,
                        base_count: ah.base_count,
                        reason: format!(
                            "hunk on `{}` in `{}` overlaps whole-file ownership in `{}`",
                            ah.path, a.name, b.name
                        ),
                    });
                }
                for bh in &b.owned_hunks {
                    if hunks_overlap(ah, bh) {
                        conflicts.push(LaneConflictDetail {
                            lane: a.name.clone(),
                            other_lane: Some(b.name.clone()),
                            path: ah.path.clone(),
                            base_start: ah.base_start,
                            base_count: ah.base_count,
                            reason: format!(
                                "overlapping hunks on `{}` ({} lines {}..={}, {} lines {}..={})",
                                ah.path,
                                a.name,
                                ah.base_start,
                                ah.base_start + ah.base_count.saturating_sub(1),
                                b.name,
                                bh.base_start,
                                bh.base_start + bh.base_count.saturating_sub(1)
                            ),
                        });
                    }
                }
            }
        }
        // Check stale/modified working-tree hunk overlap against `a`'s owned hunks.
        for ah in &a.owned_hunks {
            if let Some(wt_hunks) = wt.file_hunks.get(&ah.path) {
                for wh in wt_hunks {
                    if wh.hunk_hash != ah.hunk_hash && hunks_overlap(ah, wh) {
                        conflicts.push(LaneConflictDetail {
                            lane: a.name.clone(),
                            other_lane: None,
                            path: ah.path.clone(),
                            base_start: wh.base_start,
                            base_count: wh.base_count,
                            reason: format!(
                                "unassigned working-tree edit on `{}` lines {}..={} overlaps hunk owned by `{}`",
                                ah.path,
                                wh.base_start,
                                wh.base_start + wh.base_count.saturating_sub(1),
                                a.name
                            ),
                        });
                    }
                }
            }
        }
    }
    conflicts
}

fn sort_owned_hunks(hunks: &mut [HunkOwnership]) {
    hunks.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.base_start.cmp(&b.base_start))
            .then_with(|| a.hunk_hash.cmp(&b.hunk_hash))
    });
}

fn upsert_owned_hunk(
    lane: &mut LaneRecord,
    hunk: HunkOwnership,
    live_hashes_for_path: Option<&BTreeSet<&str>>,
) -> bool {
    if lane.owned_files.contains(&hunk.path) {
        return false;
    }
    let before = lane.owned_hunks.clone();
    lane.owned_hunks.retain(|existing| {
        if existing.path != hunk.path {
            return true;
        }
        if hunks_overlap(existing, &hunk) {
            return false;
        }
        if let Some(live) = live_hashes_for_path
            && !live.contains(existing.hunk_hash.as_str())
        {
            return false;
        }
        true
    });
    if !lane
        .owned_hunks
        .iter()
        .any(|h| h.path == hunk.path && h.hunk_hash == hunk.hunk_hash)
    {
        lane.owned_hunks.push(hunk);
    }
    sort_owned_hunks(&mut lane.owned_hunks);
    lane.owned_hunks != before
}

/// Create a new Kinetic Virtual Lane anchored at `base_rev` (default `HEAD`).
#[allow(clippy::too_many_arguments)]
pub fn create_lane(
    repo: &mut Repository,
    kstore: &KineticStore,
    name: &str,
    base_rev: Option<&str>,
    intent: Option<&str>,
    applied: bool,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneRecord, KineticError> {
    validate_lane_name(name)?;
    let _lock = acquire_lane_scoped_lock(repo.common_dir(), name, "lane create")?;
    let pre_lanes = load_lanes_map(repo.common_dir())?;
    if pre_lanes.contains_key(name) {
        return Err(KineticError::InvalidOp(format!(
            "lane `{name}` already exists"
        )));
    }

    let cur_wt = worktree_id_for_repo(repo);
    let base_oid = resolve_base_commit(repo, base_rev)?;
    let change_uid = ChangeUid::generate();
    let rec = LaneRecord {
        schema: LANE_SCHEMA_VERSION,
        name: name.to_string(),
        base_commit_oid: base_oid.to_hex(),
        head_commit_oid: base_oid.to_hex(),
        applied,
        change_uid: change_uid.to_base32(),
        owned_files: Vec::new(),
        owned_hunks: Vec::new(),
        unapplied_tree_oid: None,
        intent: intent.map(ToString::to_string),
        bookmark: None,
        worktree_id: Some(cur_wt),
        base_landed: false,
        follows_checkout: repo.head_oid().is_ok_and(|head| head == base_oid),
        apply_conflict: None,
        updated_at_ms: now_ms(),
    };

    let (heads, view) = kstore.journal().current_view()?;
    save_lane(repo.common_dir(), &rec)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec!["arks".into(), "lane".into(), "create".into(), name.into()],
        format!("create virtual lane `{name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id,
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;

    Ok(rec)
}

/// List virtual lanes strictly read-only, optionally filtered by `applied`.
pub fn list_lanes_filtered(
    common_dir: &Path,
    applied: Option<bool>,
) -> Result<Vec<LaneRecord>, KineticError> {
    let all = list_lanes(common_dir)?;
    Ok(match applied {
        Some(flag) => all.into_iter().filter(|l| l.applied == flag).collect(),
        None => all,
    })
}

/// Inspect detailed per-lane status, unassigned working-tree changes, and conflicts.
///
/// Never creates or mutates `.git/arks/kinetic/lanes/` or format markers.
pub fn lane_status(
    repo: &mut Repository,
    work_tree: &Path,
    filter_lane: Option<&str>,
) -> Result<LaneStatusReport, KineticError> {
    lane_status_with_converter(repo, work_tree, filter_lane, None)
}

/// Variant of [`lane_status`] applying an optional checkin converter before diffing.
pub fn lane_status_with_converter(
    repo: &mut Repository,
    work_tree: &Path,
    filter_lane: Option<&str>,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<LaneStatusReport, KineticError> {
    if let Some(name) = filter_lane {
        validate_lane_name(name)?;
    }
    let all_lanes = list_lanes(repo.common_dir())?;
    if let Some(name) = filter_lane
        && !all_lanes.iter().any(|l| l.name == name)
    {
        return Err(KineticError::NotFound(format!("lane `{name}`")));
    }

    let cur_wt = worktree_id_for_repo(repo);
    let applied_refs: Vec<&LaneRecord> = all_lanes
        .iter()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let comp_tree = composite_committed_tree(repo, &applied_refs)?;
    let oid_kind = oid_kind_for(repo);
    let base_flat = flatten_tree_with_mode(repo, oid_kind, comp_tree)?;
    let wt = scan_working_tree_with_converter(repo, work_tree, &base_flat, checkin_convert)?;
    let unassigned = compute_unassigned_changes(&applied_refs, &wt);
    let all_conflicts = detect_lane_conflicts(&applied_refs, &wt);

    let mut entries = Vec::new();
    for lane in &all_lanes {
        if let Some(target) = filter_lane
            && lane.name != target
        {
            continue;
        }
        let lane_conflicts: Vec<LaneConflictDetail> = all_conflicts
            .iter()
            .filter(|c| c.lane == lane.name || c.other_lane.as_deref() == Some(&lane.name))
            .cloned()
            .collect();
        // The working-tree scan describes this worktree only.
        let vanished_files = if lane.is_applied_in(&cur_wt) {
            vanished_owned_files(repo, lane, &base_flat, &wt)?
        } else {
            Vec::new()
        };
        let mut warnings = Vec::new();
        if lane_ref_missing(repo, lane) {
            warnings.push(format!(
                "lane ref `{}` is missing; run `arks lane repair {}` to restore it",
                crate::lanes::lane_ref_name(&lane.name),
                lane.name
            ));
        }
        let reverted_paths = reverted_paths_in_checkout(repo, lane, &cur_wt, &wt)?;
        if !reverted_paths.is_empty() {
            warnings.push(reverted_message(&lane.name, &reverted_paths));
        }
        let mut lane_conflicts = lane_conflicts;
        if let Some(rec) = lane.apply_conflict.as_ref() {
            let onto = &rec.onto_commit_oid[..8.min(rec.onto_commit_oid.len())];
            for p in &rec.paths {
                lane_conflicts.push(LaneConflictDetail {
                    lane: lane.name.clone(),
                    other_lane: None,
                    path: p.path.clone(),
                    base_start: 0,
                    base_count: 0,
                    reason: format!("{} conflict, applied onto {onto}", p.kind),
                });
            }
            if repo.head_oid().ok().map(|h| h.to_hex()).as_deref()
                != Some(rec.onto_commit_oid.as_str())
            {
                warnings.push(format!(
                    "`HEAD` moved since lane `{}` was applied with conflicts onto {onto}; run `arks lane unapply {0}` and `arks lane apply {0}` to apply it again",
                    lane.name
                ));
            }
        }
        entries.push(LaneStatusEntry {
            pending_files: lane.owned_files.len().saturating_sub(vanished_files.len()),
            pending_hunks: lane.owned_hunks.len(),
            lane: lane.clone(),
            conflicts: lane_conflicts,
            warnings,
            landed: crate::lanes::lane_landed(repo, lane),
            vanished_files,
            reverted_paths,
        });
    }

    let gitlink_changes = wt
        .gitlink_changes
        .iter()
        .map(|(path, (old_oid, new_oid))| {
            (
                path.clone(),
                crate::lanes::GitlinkChange {
                    old_oid: old_oid.to_hex(),
                    new_oid: new_oid.to_hex(),
                },
            )
        })
        .collect();

    Ok(LaneStatusReport {
        lanes: entries,
        unassigned_files: unassigned.files.into_iter().collect(),
        unassigned_hunks: unassigned.hunks,
        conflicts: all_conflicts,
        gitlink_changes,
        unsupported_paths: wt.unsupported_paths,
    })
}

/// Bind a repo-relative file path (modified, untracked, or deleted) to `lane_name`.
pub fn assign_file(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    rel_path: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneRecord, KineticError> {
    assign_file_with_converter(
        repo,
        kstore,
        work_tree,
        lane_name,
        rel_path,
        actor,
        workspace_id,
        None,
    )
}

/// Variant of [`assign_file`] applying an optional checkin byte converter.
#[allow(clippy::too_many_arguments)]
pub fn assign_file_with_converter(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    rel_path: &str,
    actor: &str,
    workspace_id: &str,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<LaneRecord, KineticError> {
    assign_file_with_options(
        repo,
        kstore,
        work_tree,
        lane_name,
        rel_path,
        actor,
        workspace_id,
        false,
        checkin_convert,
    )
}

/// Bind a repo-relative file path to `lane_name`; when `force` is `true`, also
/// transfer any sibling lane's hunk-level or file-level ownership on that path.
#[allow(clippy::too_many_arguments)]
pub fn assign_file_with_options(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    rel_path: &str,
    actor: &str,
    workspace_id: &str,
    force: bool,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<LaneRecord, KineticError> {
    validate_lane_name(lane_name)?;
    let clean_path = validate_repo_rel_path(rel_path)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane assign")?;
    let mut pre_lanes = load_lanes_map(repo.common_dir())?;
    let snapshot_pre = pre_lanes.clone();

    let Some(target) = pre_lanes.get(lane_name) else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    ensure_lane_owned_by_worktree(target, &cur_wt, "assign")?;
    if !target.applied {
        return Err(KineticError::InvalidOp(format!(
            "cannot assign `{clean_path}` to unapplied lane `{lane_name}`"
        )));
    }

    let applied_refs: Vec<&LaneRecord> = pre_lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let comp_tree = composite_committed_tree(repo, &applied_refs)?;
    let oid_kind = oid_kind_for(repo);
    let base_flat = flatten_tree_with_mode(repo, oid_kind, comp_tree)?;
    let wt = scan_working_tree_with_converter(repo, work_tree, &base_flat, checkin_convert)?;

    if !wt.wt_files.contains_key(&clean_path) && !wt.deleted_paths.contains(&clean_path) {
        return Err(KineticError::NotFound(format!(
            "path `{clean_path}` does not exist in working tree or committed base"
        )));
    }

    if !force {
        for other in pre_lanes.values() {
            if other.name == lane_name || !other.is_applied_in(&cur_wt) {
                continue;
            }
            if other.owned_files.contains(&clean_path) {
                return Err(KineticError::LaneConflict(format!(
                    "path `{clean_path}` is already assigned to lane `{}`; unassign it first or pass `--force`",
                    other.name
                )));
            }
            if other.owned_hunks.iter().any(|h| h.path == clean_path) {
                return Err(KineticError::LaneConflict(format!(
                    "cannot assign whole file `{clean_path}` to `{lane_name}`: lane `{}` owns hunks on `{clean_path}` (unassign it first or pass `--force`)",
                    other.name
                )));
            }
        }
    }

    let mut transferred_from: Vec<String> = Vec::new();
    for (other_name, other) in &mut pre_lanes {
        if other_name == lane_name || !other.is_applied_in(&cur_wt) {
            continue;
        }
        let before_files = other.owned_files.len();
        let before_hunks = other.owned_hunks.len();
        other.owned_files.retain(|f| f != &clean_path);
        if force {
            other.owned_hunks.retain(|h| h.path != clean_path);
        }
        if other.owned_files.len() != before_files || other.owned_hunks.len() != before_hunks {
            other.updated_at_ms = now_ms();
            transferred_from.push(other_name.clone());
        }
    }

    let lane = pre_lanes
        .get_mut(lane_name)
        .ok_or_else(|| KineticError::NotFound(format!("lane `{lane_name}`")))?;
    if !lane.owned_files.contains(&clean_path) {
        lane.owned_files.push(clean_path.clone());
        lane.owned_files.sort();
    }
    lane.owned_hunks.retain(|h| h.path != clean_path);
    lane.updated_at_ms = now_ms();
    let updated = lane.clone();

    let (heads, view) = kstore.journal().current_view()?;
    for name in transferred_from {
        if let Some(other) = pre_lanes.get(&name) {
            save_lane(repo.common_dir(), other)?;
        }
    }
    save_lane(repo.common_dir(), &updated)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "assign".into(),
            lane_name.into(),
            clean_path.clone(),
        ],
        format!("assign file `{clean_path}` to lane `{lane_name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id,
            pre_lanes: snapshot_pre,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;

    Ok(updated)
}

/// Bind a decomposed [`HunkOwnership`] hunk to `lane_name`, failing closed on
/// overlap with any sibling applied lane.
pub fn assign_hunk(
    repo: &Repository,
    kstore: &KineticStore,
    lane_name: &str,
    hunk: HunkOwnership,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneRecord, KineticError> {
    validate_lane_name(lane_name)?;
    let clean_path = validate_repo_rel_path(&hunk.path)?;
    let mut hunk = hunk;
    hunk.path = clean_path.clone();

    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane assign-hunk")?;
    let pre_lanes = load_lanes_map(repo.common_dir())?;
    let mut target = pre_lanes
        .get(lane_name)
        .cloned()
        .ok_or_else(|| KineticError::NotFound(format!("lane `{lane_name}`")))?;
    ensure_lane_owned_by_worktree(&target, &cur_wt, "assign")?;
    if !target.applied {
        return Err(KineticError::InvalidOp(format!(
            "cannot assign hunk on `{clean_path}` to unapplied lane `{lane_name}`"
        )));
    }

    ensure_hunk_disjoint_from_siblings(&pre_lanes, lane_name, &cur_wt, &hunk)?;

    upsert_owned_hunk(&mut target, hunk, None);
    target.updated_at_ms = now_ms();

    let (heads, view) = kstore.journal().current_view()?;
    save_lane(repo.common_dir(), &target)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "assign".into(),
            lane_name.into(),
            clean_path.clone(),
        ],
        format!("assign hunk `{clean_path}` to lane `{lane_name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id,
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;

    Ok(target)
}

/// Bind all working-tree hunks matching `<path>:<start>-<end>` (or `<path>:<line>`) to `lane_name`.
pub fn assign_hunk_spec(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    spec: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneRecord, KineticError> {
    assign_hunk_spec_with_converter(
        repo,
        kstore,
        work_tree,
        lane_name,
        spec,
        actor,
        workspace_id,
        None,
    )
}

/// Variant of [`assign_hunk_spec`] applying an optional checkin byte converter.
#[allow(clippy::too_many_arguments)]
pub fn assign_hunk_spec_with_converter(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    spec: &str,
    actor: &str,
    workspace_id: &str,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<LaneRecord, KineticError> {
    validate_lane_name(lane_name)?;
    let (path, start, end) = parse_hunk_spec(spec)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane assign-hunk-spec")?;
    let pre_lanes = load_lanes_map(repo.common_dir())?;
    let mut target = pre_lanes
        .get(lane_name)
        .cloned()
        .ok_or_else(|| KineticError::NotFound(format!("lane `{lane_name}`")))?;
    ensure_lane_owned_by_worktree(&target, &cur_wt, "assign")?;
    if !target.applied {
        return Err(KineticError::InvalidOp(format!(
            "cannot assign `{spec}` to unapplied lane `{lane_name}`"
        )));
    }

    let applied_refs: Vec<&LaneRecord> = pre_lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let comp_tree = composite_committed_tree(repo, &applied_refs)?;
    let oid_kind = oid_kind_for(repo);
    let base_flat = flatten_tree_with_mode(repo, oid_kind, comp_tree)?;
    let wt = scan_working_tree_with_converter(repo, work_tree, &base_flat, checkin_convert)?;

    let matched: Vec<HunkOwnership> = wt
        .file_hunks
        .get(&path)
        .map(|list| {
            list.iter()
                .filter(|h| hunk_matches_line_span(h, start, end))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if matched.is_empty() {
        return Err(KineticError::NotFound(format!(
            "no uncommitted hunks match `{spec}`"
        )));
    }

    for hunk in &matched {
        ensure_hunk_disjoint_from_siblings(&pre_lanes, lane_name, &cur_wt, hunk)?;
    }

    let live_hashes: BTreeSet<&str> = wt
        .file_hunks
        .get(&path)
        .map(|list| list.iter().map(|h| h.hunk_hash.as_str()).collect())
        .unwrap_or_default();
    for hunk in matched {
        upsert_owned_hunk(&mut target, hunk, Some(&live_hashes));
    }
    target.updated_at_ms = now_ms();

    let (heads, view) = kstore.journal().current_view()?;
    save_lane(repo.common_dir(), &target)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "assign".into(),
            lane_name.into(),
            spec.into(),
        ],
        format!("assign hunk spec `{spec}` to lane `{lane_name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id,
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;

    Ok(target)
}

/// Bind all currently unassigned working-tree files and hunks to `lane_name`.
pub fn assign_all_unassigned(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneRecord, KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane assign-all")?;
    let pre_lanes = load_lanes_map(repo.common_dir())?;
    let mut target = pre_lanes
        .get(lane_name)
        .cloned()
        .ok_or_else(|| KineticError::NotFound(format!("lane `{lane_name}`")))?;
    ensure_lane_owned_by_worktree(&target, &cur_wt, "assign")?;
    if !target.applied {
        return Err(KineticError::InvalidOp(format!(
            "cannot assign unassigned edits to unapplied lane `{lane_name}`"
        )));
    }

    let applied_refs: Vec<&LaneRecord> = pre_lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let comp_tree = composite_committed_tree(repo, &applied_refs)?;
    let oid_kind = oid_kind_for(repo);
    let base_flat = flatten_tree_with_mode(repo, oid_kind, comp_tree)?;
    let wt = scan_working_tree(repo, work_tree, &base_flat)?;
    let unassigned = compute_unassigned_changes(&applied_refs, &wt);

    for path in &unassigned.files {
        for other in pre_lanes.values() {
            if other.name == lane_name || !other.is_applied_in(&cur_wt) {
                continue;
            }
            if other.owned_hunks.iter().any(|h| &h.path == path) {
                return Err(KineticError::LaneConflict(format!(
                    "cannot assign `{path}` to `{lane_name}`: sibling lane `{}` owns hunks on `{path}`",
                    other.name
                )));
            }
        }
    }
    for hunk in &unassigned.hunks {
        ensure_hunk_disjoint_from_siblings(&pre_lanes, lane_name, &cur_wt, hunk)?;
    }

    for path in unassigned.files {
        if !target.owned_files.contains(&path) {
            target.owned_files.push(path);
        }
    }
    target.owned_files.sort();
    for hunk in unassigned.hunks {
        let live_hashes: Option<BTreeSet<&str>> = wt
            .file_hunks
            .get(&hunk.path)
            .map(|list| list.iter().map(|h| h.hunk_hash.as_str()).collect());
        upsert_owned_hunk(&mut target, hunk, live_hashes.as_ref());
    }
    target.updated_at_ms = now_ms();

    let (heads, view) = kstore.journal().current_view()?;
    save_lane(repo.common_dir(), &target)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "assign".into(),
            "--all-unassigned".into(),
            lane_name.into(),
        ],
        format!("assign all unassigned changes to lane `{lane_name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id,
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;

    Ok(target)
}

/// Remove file or `<path>:<start>-<end>` hunk ownership from `lane_name` without
/// deleting working-tree edits.
pub fn unassign(
    repo: &Repository,
    kstore: &KineticStore,
    lane_name: &str,
    path_or_spec: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneRecord, KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane unassign")?;
    let pre_lanes = load_lanes_map(repo.common_dir())?;
    let mut target = pre_lanes
        .get(lane_name)
        .cloned()
        .ok_or_else(|| KineticError::NotFound(format!("lane `{lane_name}`")))?;
    ensure_lane_owned_by_worktree(&target, &cur_wt, "unassign")?;

    if path_or_spec.contains(':') {
        let (path, start, end) = parse_hunk_spec(path_or_spec)?;
        let before = target.owned_hunks.len();
        target
            .owned_hunks
            .retain(|h| !(h.path == path && hunk_matches_line_span(h, start, end)));
        if target.owned_hunks.len() == before {
            return Err(KineticError::NotFound(format!(
                "lane `{lane_name}` does not own hunk `{path_or_spec}`"
            )));
        }
    } else {
        let path = validate_repo_rel_path(path_or_spec)?;
        let before_files = target.owned_files.len();
        let before_hunks = target.owned_hunks.len();
        target.owned_files.retain(|f| f != &path);
        target.owned_hunks.retain(|h| h.path != path);
        if target.owned_files.len() == before_files && target.owned_hunks.len() == before_hunks {
            return Err(KineticError::NotFound(format!(
                "lane `{lane_name}` does not own `{path}`"
            )));
        }
    }
    target.updated_at_ms = now_ms();

    let (heads, view) = kstore.journal().current_view()?;
    save_lane(repo.common_dir(), &target)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "unassign".into(),
            lane_name.into(),
            path_or_spec.into(),
        ],
        format!("unassign `{path_or_spec}` from lane `{lane_name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id,
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;

    Ok(target)
}

/// Transfer all `owned_files` and `owned_hunks` matching `resource_id` from sibling
/// applied lanes in the current worktree to `target_lane`, recording a `K-Journal` op.
///
/// Returns `(taken_files_count, taken_hunks_count)`.
pub fn takeover_lane_scope(
    repo: &Repository,
    kstore: &KineticStore,
    target_lane: &str,
    resource_id: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<(usize, usize), KineticError> {
    validate_lane_name(target_lane)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lease takeover")?;
    let mut lanes = load_lanes_map(repo.common_dir())?;
    let pre_lanes = lanes.clone();
    if !lanes
        .get(target_lane)
        .is_some_and(|l| l.is_applied_in(&cur_wt))
    {
        return Err(KineticError::NotFound(format!(
            "applied lane `{target_lane}` in worktree `{cur_wt}`"
        )));
    }

    let mut moved_files = Vec::new();
    let mut moved_hunks = Vec::new();
    let mut touched_others = Vec::new();
    for (name, lane) in &mut lanes {
        if name == target_lane || !lane.is_applied_in(&cur_wt) {
            continue;
        }
        let mut changed = false;
        let mut kept_files = Vec::with_capacity(lane.owned_files.len());
        for f in lane.owned_files.drain(..) {
            if lease_resource_matches_path(resource_id, &f) {
                moved_files.push(f);
                changed = true;
            } else {
                kept_files.push(f);
            }
        }
        lane.owned_files = kept_files;

        let mut kept_hunks = Vec::with_capacity(lane.owned_hunks.len());
        for h in lane.owned_hunks.drain(..) {
            if lease_resource_matches_path(resource_id, &h.path) {
                moved_hunks.push(h);
                changed = true;
            } else {
                kept_hunks.push(h);
            }
        }
        lane.owned_hunks = kept_hunks;
        if changed {
            lane.updated_at_ms = now_ms();
            touched_others.push(name.clone());
        }
    }

    let taken_files = moved_files.len();
    let taken_hunks = moved_hunks.len();
    if taken_files == 0 && taken_hunks == 0 {
        return Ok((0, 0));
    }

    {
        let target = lanes
            .get_mut(target_lane)
            .ok_or_else(|| KineticError::NotFound(format!("lane `{target_lane}`")))?;
        for f in moved_files {
            if !target.owned_files.contains(&f) {
                target.owned_files.push(f);
            }
        }
        target.owned_files.sort();
        for h in moved_hunks {
            if !target.owned_files.contains(&h.path) {
                upsert_owned_hunk(target, h, None);
            }
        }
        target.updated_at_ms = now_ms();
    }

    let (heads, view) = kstore.journal().current_view()?;
    for other_name in touched_others {
        if let Some(other) = lanes.get(&other_name) {
            save_lane(repo.common_dir(), other)?;
        }
    }
    if let Some(target) = lanes.get(target_lane) {
        save_lane(repo.common_dir(), target)?;
    }
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lease".into(),
            "takeover".into(),
            target_lane.into(),
            resource_id.into(),
        ],
        format!("transfer ownership under `{resource_id}` to lane `{target_lane}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id,
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;

    Ok((taken_files, taken_hunks))
}

fn ensure_hunk_disjoint_from_siblings(
    lanes: &BTreeMap<String, LaneRecord>,
    lane_name: &str,
    cur_wt: &str,
    hunk: &HunkOwnership,
) -> Result<(), KineticError> {
    for other in lanes.values() {
        if other.name == lane_name || !other.is_applied_in(cur_wt) {
            continue;
        }
        if other.owned_files.contains(&hunk.path) {
            return Err(KineticError::LaneConflict(format!(
                "hunk on `{}` overlaps whole-file ownership held by lane `{}`",
                hunk.path, other.name
            )));
        }
        if let Some(conflict) = other.owned_hunks.iter().find(|oh| hunks_overlap(oh, hunk)) {
            return Err(KineticError::LaneConflict(format!(
                "hunk on `{}` lines {}..={} overlaps hunk owned by lane `{}` (lines {}..={})",
                hunk.path,
                hunk.base_start,
                hunk.base_start + hunk.base_count.saturating_sub(1),
                other.name,
                conflict.base_start,
                conflict.base_start + conflict.base_count.saturating_sub(1)
            )));
        }
    }
    Ok(())
}

fn lease_resource_matches_path(resource_id: &str, rel_path: &str) -> bool {
    if let Some(prefix) = resource_id.strip_prefix(PREFIX_INTENT_PATH) {
        let p = prefix.trim_matches('/');
        p.is_empty() || rel_path == p || rel_path.starts_with(&format!("{p}/"))
    } else if resource_id.starts_with(PREFIX_INTENT_SYMBOL) {
        arks_lease::parse_symbol_ref(resource_id)
            .map(|s| s.path == rel_path)
            .unwrap_or(false)
    } else {
        false
    }
}

fn collect_active_lease_scopes(
    repo: &Repository,
    lanes: &BTreeMap<String, LaneRecord>,
    explicit_scopes: &[LeaseLaneScope],
    cur_wt: &str,
    now: u64,
) -> Vec<LeaseLaneScope> {
    let mut scopes: Vec<LeaseLaneScope> = explicit_scopes.to_vec();
    if let Ok(lease_store) = IntentLeaseStore::open(repo.common_dir()) {
        for rec in lease_store.active_at(now) {
            if rec.resource_id.starts_with(PREFIX_INTENT_CHANGE) {
                if let Some(uid) = rec.change_uid()
                    && let Some(lane) = lanes
                        .values()
                        .find(|l| l.is_applied_in(cur_wt) && l.change_uid.eq_ignore_ascii_case(uid))
                {
                    scopes.push(LeaseLaneScope {
                        lane: lane.name.clone(),
                        resource_id: rec.resource_id.clone(),
                    });
                }
                continue;
            }
            let inferred_lane = rec
                .lane
                .as_deref()
                .filter(|s| lanes.get(*s).is_some_and(|l| l.is_applied_in(cur_wt)))
                .or_else(|| {
                    rec.intent_summary
                        .strip_prefix("lane:")
                        .map(|s| s.split_whitespace().next().unwrap_or("").trim())
                        .filter(|s| {
                            !s.is_empty() && lanes.get(*s).is_some_and(|l| l.is_applied_in(cur_wt))
                        })
                })
                .or_else(|| {
                    lanes
                        .get(&rec.holder)
                        .filter(|l| l.is_applied_in(cur_wt))
                        .map(|l| l.name.as_str())
                });
            if let Some(lane_name) = inferred_lane {
                scopes.push(LeaseLaneScope {
                    lane: lane_name.to_string(),
                    resource_id: rec.resource_id.clone(),
                });
            }
        }
    }
    scopes
}

/// Automatically attribute unassigned working-tree files and hunks to applied lanes
/// matching `ARKS_LANE` (`preferred_lane`) and/or active scoped intent leases.
#[allow(clippy::too_many_arguments)]
pub fn auto_attribute_unassigned(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    preferred_lane: Option<&str>,
    lease_scopes: &[LeaseLaneScope],
    now: u64,
    actor: &str,
    workspace_id: &str,
) -> Result<AutoAttributeOutcome, KineticError> {
    auto_attribute_unassigned_with_converter(
        repo,
        kstore,
        work_tree,
        preferred_lane,
        lease_scopes,
        now,
        actor,
        workspace_id,
        None,
    )
}

/// Variant of [`auto_attribute_unassigned`] applying an optional checkin byte converter.
#[allow(clippy::too_many_arguments)]
pub fn auto_attribute_unassigned_with_converter(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    preferred_lane: Option<&str>,
    lease_scopes: &[LeaseLaneScope],
    now: u64,
    actor: &str,
    workspace_id: &str,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<AutoAttributeOutcome, KineticError> {
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane auto-attribute")?;
    let mut lanes = load_lanes_map(repo.common_dir())?;
    let pre_lanes = lanes.clone();

    if let Some(pref) = preferred_lane {
        validate_lane_name(pref)?;
        let Some(rec) = lanes.get(pref) else {
            return Err(KineticError::NotFound(format!("lane `{pref}`")));
        };
        ensure_lane_owned_by_worktree(rec, &cur_wt, "auto-attribute")?;
        if !rec.applied {
            return Err(KineticError::InvalidOp(format!(
                "preferred lane `{pref}` is unapplied"
            )));
        }
    }
    for scope in lease_scopes {
        validate_lane_name(&scope.lane)?;
        if !lanes
            .get(&scope.lane)
            .is_some_and(|l| l.is_applied_in(&cur_wt))
        {
            return Err(KineticError::NotFound(format!(
                "applied lane `{}` for lease scope `{}` in worktree `{cur_wt}`",
                scope.lane, scope.resource_id
            )));
        }
    }

    let scopes = collect_active_lease_scopes(repo, &lanes, lease_scopes, &cur_wt, now);
    let applied_refs: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let comp_tree = composite_committed_tree(repo, &applied_refs)?;
    let oid_kind = oid_kind_for(repo);
    let base_flat = flatten_tree_with_mode(repo, oid_kind, comp_tree)?;
    let wt = scan_working_tree_with_converter(repo, work_tree, &base_flat, checkin_convert)?;

    let mut outcome = AutoAttributeOutcome::default();
    let mut touched_lanes: BTreeSet<String> = BTreeSet::new();

    // Prune stale hunk hashes on leased modified paths before attributing live hunks
    // so repeated edits to a leased file replace old records rather than accumulating stale ones.
    let live_hashes_by_path: BTreeMap<String, BTreeSet<String>> = wt
        .file_hunks
        .iter()
        .map(|(p, list)| {
            (
                p.clone(),
                list.iter().map(|h| h.hunk_hash.clone()).collect(),
            )
        })
        .collect();
    for lane in lanes.values_mut() {
        if !lane.is_applied_in(&cur_wt) || lane.owned_hunks.is_empty() {
            continue;
        }
        let before = lane.owned_hunks.len();
        lane.owned_hunks.retain(|h| {
            let has_lease = scopes.iter().any(|s| {
                s.lane == lane.name && lease_resource_matches_path(&s.resource_id, &h.path)
            });
            if !has_lease {
                return true;
            }
            live_hashes_by_path
                .get(&h.path)
                .is_some_and(|live| live.contains(&h.hunk_hash))
        });
        if lane.owned_hunks.len() != before {
            lane.updated_at_ms = now_ms();
            touched_lanes.insert(lane.name.clone());
        }
    }

    let applied_refs_after_prune: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let unassigned = compute_unassigned_changes(&applied_refs_after_prune, &wt);

    for path in unassigned.files {
        let mut candidates: BTreeSet<String> = BTreeSet::new();
        for scope in &scopes {
            if lease_resource_matches_path(&scope.resource_id, &path) {
                candidates.insert(scope.lane.clone());
            }
        }
        let (target_lane, via_lease) = if candidates.len() > 1 {
            outcome.skipped_conflicts.push(LaneConflictDetail {
                lane: candidates.iter().cloned().collect::<Vec<_>>().join(","),
                other_lane: None,
                path,
                base_start: 1,
                base_count: 0,
                reason: "ambiguous lease scopes match multiple lanes".into(),
            });
            continue;
        } else if let Some(only) = candidates.into_iter().next() {
            (only, true)
        } else if let Some(pref) = preferred_lane {
            (pref.to_string(), false)
        } else {
            continue;
        };

        let sibling_owns_hunk = lanes.values().any(|other| {
            other.name != target_lane
                && other.is_applied_in(&cur_wt)
                && other.owned_hunks.iter().any(|h| h.path == path)
        });
        if sibling_owns_hunk {
            outcome.skipped_conflicts.push(LaneConflictDetail {
                lane: target_lane,
                other_lane: None,
                path,
                base_start: 1,
                base_count: 0,
                reason: "sibling lane owns hunks on this file".into(),
            });
            continue;
        }

        if let Some(lane) = lanes.get_mut(&target_lane)
            && !lane.owned_files.contains(&path)
        {
            lane.owned_files.push(path.clone());
            lane.owned_files.sort();
            lane.updated_at_ms = now_ms();
            touched_lanes.insert(target_lane.clone());
            if !via_lease {
                outcome
                    .unleased_attributed_files
                    .push((target_lane.clone(), path.clone()));
            }
            outcome.attributed_files.push((target_lane, path));
        }
    }

    for hunk in unassigned.hunks {
        let mut candidates: BTreeSet<String> = BTreeSet::new();
        for scope in &scopes {
            if lease_resource_matches_path(&scope.resource_id, &hunk.path) {
                candidates.insert(scope.lane.clone());
            }
        }
        let (target_lane, via_lease) = if candidates.len() > 1 {
            outcome.skipped_conflicts.push(LaneConflictDetail {
                lane: candidates.iter().cloned().collect::<Vec<_>>().join(","),
                other_lane: None,
                path: hunk.path.clone(),
                base_start: hunk.base_start,
                base_count: hunk.base_count,
                reason: "ambiguous lease scopes match multiple lanes".into(),
            });
            continue;
        } else if let Some(only) = candidates.into_iter().next() {
            (only, true)
        } else if let Some(pref) = preferred_lane {
            (pref.to_string(), false)
        } else {
            continue;
        };

        if let Err(err) = ensure_hunk_disjoint_from_siblings(&lanes, &target_lane, &cur_wt, &hunk) {
            outcome.skipped_conflicts.push(LaneConflictDetail {
                lane: target_lane,
                other_lane: None,
                path: hunk.path.clone(),
                base_start: hunk.base_start,
                base_count: hunk.base_count,
                reason: err.to_string(),
            });
            continue;
        }

        if let Some(lane) = lanes.get_mut(&target_lane)
            && !lane.owned_files.contains(&hunk.path)
            && !lane
                .owned_hunks
                .iter()
                .any(|h| h.path == hunk.path && h.hunk_hash == hunk.hunk_hash)
        {
            let live_hashes: Option<BTreeSet<&str>> = wt
                .file_hunks
                .get(&hunk.path)
                .map(|list| list.iter().map(|h| h.hunk_hash.as_str()).collect());
            upsert_owned_hunk(lane, hunk.clone(), live_hashes.as_ref());
            lane.updated_at_ms = now_ms();
            touched_lanes.insert(target_lane.clone());
            if !via_lease {
                outcome
                    .unleased_attributed_hunks
                    .push((target_lane.clone(), hunk.clone()));
            }
            outcome.attributed_hunks.push((target_lane, hunk));
        }
    }

    if !touched_lanes.is_empty() {
        let (heads, view) = kstore.journal().current_view()?;
        for name in &touched_lanes {
            if let Some(lane) = lanes.get(name) {
                save_lane(repo.common_dir(), lane)?;
            }
        }
        let post_lanes = load_lanes_map(repo.common_dir())?;
        let op = kstore.journal().commit_op(
            heads,
            &view,
            actor,
            workspace_id,
            vec!["arks".into(), "lane".into(), "auto-attribute".into()],
            format!(
                "auto-attribute {} file(s) and {} hunk(s)",
                outcome.attributed_files.len(),
                outcome.attributed_hunks.len()
            ),
        )?;
        save_lane_op_snapshot(
            repo.common_dir(),
            &LaneOpSnapshot {
                op_id: op.op_id.clone(),
                pre_lanes,
                post_lanes,
                pre_wt_tree_oid: None,
                post_wt_tree_oid: None,
                pre_index_tree_oid: None,
                post_index_tree_oid: None,
            },
        )?;
        outcome.op_id = Some(op.op_id);
    }

    Ok(outcome)
}

/// Snapshot `lane_name`'s uncommitted owned changes into `K-Store` (`unapplied_tree_oid`),
/// remove `lane_name`'s edits from `work_tree`, re-project remaining applied lanes,
/// and set `applied = false`.
pub fn unapply_lane(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneUnapplyOutcome, KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane unapply")?;
    let mut lanes = load_lanes_map(repo.common_dir())?;
    let pre_lanes = lanes.clone();
    let Some(existing) = lanes.get(lane_name).cloned() else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    ensure_lane_owned_by_worktree(&existing, &cur_wt, "unapply")?;
    if !existing.applied {
        return Err(KineticError::InvalidOp(format!(
            "lane `{lane_name}` is already unapplied"
        )));
    }
    // Unapplying a lane with an unfinished apply conflict aborts it (#982).
    let aborted_pre_wt = crate::lanes::apply_conflict::abort_apply_conflict(
        repo, work_tree, &mut lanes, lane_name, &cur_wt,
    )?;
    let existing = lanes.get(lane_name).cloned().unwrap_or(existing);
    if let Some((ref t, _)) = aborted_pre_wt {
        kstore.pin_gc_tree(repo, t)?;
    }

    let oid_kind = oid_kind_for(repo);
    let format = repo.object_format();
    let applied_before: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let old_comp_tree = composite_committed_tree(repo, &applied_before)?;
    let old_comp_flat = flatten_tree_with_mode(repo, oid_kind, old_comp_tree)?;
    let wt = scan_working_tree(repo, work_tree, &old_comp_flat)?;
    let unassigned = compute_unassigned_changes(&applied_before, &wt);

    let extra_owned: BTreeSet<String> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .flat_map(|l| l.owned_files.iter().cloned())
        .collect();
    let pre_wt_tree = snapshot_composite_wt_tree(repo, &old_comp_flat, &wt, &extra_owned)?;
    kstore.pin_gc_tree(repo, &pre_wt_tree)?;
    kstore.pin_gc_tree(repo, &old_comp_tree)?;

    // Snapshot this lane's pending uncommitted edits anchored at `lane.head_commit_oid`.
    let lane_pending_tree = extract_pending_tree(
        repo,
        &old_comp_flat,
        &wt,
        &existing.owned_files,
        &existing.owned_hunks,
    )?;
    let unapplied_tree_oid = if lane_pending_tree != old_comp_tree {
        let lane_head_oid = Oid::from_hex(&existing.head_commit_oid)?;
        let lane_head_tree = commit_tree_oid(repo, &lane_head_oid)?;
        let tree_oid = if lane_head_tree == old_comp_tree {
            lane_pending_tree
        } else {
            let expr = ConflictExpr::merge(
                &ConflictExpr::resolved(Some(old_comp_tree)),
                &ConflictExpr::resolved(Some(lane_head_tree)),
                &ConflictExpr::resolved(Some(lane_pending_tree)),
            );
            let merged = merge_trees_algebraic(
                repo.store_mut(),
                format,
                &expr,
                SameChangePolicy::Accept,
                &ResolverRegistry::default(),
            )?;
            if merged.conflict_manifest.is_some() {
                return Err(KineticError::LaneConflict(format!(
                    "cannot snapshot unapplied edits for lane `{lane_name}`: algebraic merge conflict"
                )));
            }
            merged.git_tree_oid
        };
        kstore.pin_gc_tree(repo, &tree_oid)?;
        Some(tree_oid)
    } else {
        None
    };

    // Extract sibling applied lanes' pending trees & unassigned tree relative to `old_comp_tree`.
    let mut sibling_deltas: Vec<(String, Oid)> = Vec::new();
    let mut sibling_pending_flats: BTreeMap<String, BTreeMap<String, (TreeMode, Oid)>> =
        BTreeMap::new();
    for other in lanes.values() {
        if !other.is_applied_in(&cur_wt) || other.name == lane_name {
            continue;
        }
        let pending = extract_pending_tree(
            repo,
            &old_comp_flat,
            &wt,
            &other.owned_files,
            &other.owned_hunks,
        )?;
        if pending != old_comp_tree {
            sibling_pending_flats.insert(
                other.name.clone(),
                flatten_tree_with_mode(repo, oid_kind, pending)?,
            );
            sibling_deltas.push((other.name.clone(), pending));
        }
    }
    let unassigned_files_vec: Vec<String> = unassigned.files.iter().cloned().collect();
    let unassigned_tree = extract_pending_tree(
        repo,
        &old_comp_flat,
        &wt,
        &unassigned_files_vec,
        &unassigned.hunks,
    )?;

    // An aborted apply conflict gives the lane back its own earlier edits of
    // the recorded paths (#982).
    let unapplied_tree_oid = match aborted_pre_wt {
        Some((_, ref rec)) => {
            let head_tree = commit_tree_oid(repo, &Oid::from_hex(&existing.head_commit_oid)?)?;
            let restored = crate::lanes::apply_conflict::restore_pre_apply_snapshot(
                repo,
                rec,
                unapplied_tree_oid,
                head_tree,
            )?;
            if let Some(ref t) = restored {
                kstore.pin_gc_tree(repo, t)?;
            }
            restored
        }
        None => unapplied_tree_oid,
    };

    // Mark target lane unapplied and compute new composite committed tree.
    if let Some(target) = lanes.get_mut(lane_name) {
        target.applied = false;
        target.unapplied_tree_oid = unapplied_tree_oid.map(|o| o.to_hex());
        target.updated_at_ms = now_ms();
    }
    let applied_after: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let (new_comp_tree, comp_conflicts) =
        composite_committed_tree_with_conflicts(repo, &applied_after)?;
    if let Some(manifest) = comp_conflicts
        && let Some(path) =
            crate::lanes::apply_conflict::unexpected_composite_conflict(&manifest, &lanes, &cur_wt)
    {
        let _ = kstore.put_conflict_manifest(&manifest)?;
        let detail = if applied_after.len() > 1 {
            format!(
                "unapplying lane `{lane_name}` conflicts with another applied lane or the checked-out HEAD baseline on `{path}`"
            )
        } else {
            format!(
                "unapplying lane `{lane_name}` conflicts with the checked-out HEAD baseline on `{path}`"
            )
        };
        return Err(KineticError::LaneConflict(detail));
    }
    kstore.pin_gc_tree(repo, &new_comp_tree)?;
    let new_comp_flat = flatten_tree_with_mode(repo, oid_kind, new_comp_tree)?;

    let mut wt_expr = ConflictExpr::resolved(Some(new_comp_tree));
    for (_, pending_tree) in &sibling_deltas {
        wt_expr = ConflictExpr::merge(
            &ConflictExpr::resolved(Some(old_comp_tree)),
            &wt_expr,
            &ConflictExpr::resolved(Some(*pending_tree)),
        );
    }
    if unassigned_tree != old_comp_tree {
        wt_expr = ConflictExpr::merge(
            &ConflictExpr::resolved(Some(old_comp_tree)),
            &wt_expr,
            &ConflictExpr::resolved(Some(unassigned_tree)),
        );
    }
    let wt_outcome = merge_trees_algebraic(
        repo.store_mut(),
        format,
        &wt_expr,
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )?;
    let new_wt_tree = wt_outcome.git_tree_oid;
    kstore.pin_gc_tree(repo, &new_wt_tree)?;

    let _index = hold_index(repo)?;
    let managed_prev = collect_managed_paths(&old_comp_flat, &pre_lanes, &cur_wt);
    materialize_tree_to_work_tree(repo, work_tree, new_wt_tree, &managed_prev)?;
    let head_index_tree = head_or_fallback_index_tree(repo, new_comp_tree);
    sync_index_to_tree(repo, Some(work_tree), head_index_tree)?;

    if new_comp_tree != old_comp_tree {
        for (name, pending_flat) in &sibling_pending_flats {
            if let Some(other) = lanes.get_mut(name) {
                let _ = refresh_lane_hunks_after_base_shift(
                    repo,
                    other,
                    &old_comp_flat,
                    &new_comp_flat,
                    pending_flat,
                )?;
                other.updated_at_ms = now_ms();
                save_lane(repo.common_dir(), other)?;
            }
        }
    }

    let updated = lanes
        .get(lane_name)
        .cloned()
        .ok_or_else(|| KineticError::NotFound(format!("lane `{lane_name}`")))?;
    save_lane(repo.common_dir(), &updated)?;
    if aborted_pre_wt.is_some() {
        // The record is gone from disk now: drop its unmerged stages.
        sync_index_to_tree(repo, Some(work_tree), head_index_tree)?;
    }
    let pre_wt_tree = aborted_pre_wt.map_or(pre_wt_tree, |(t, _)| t);
    let post_lanes = load_lanes_map(repo.common_dir())?;

    let (heads, view) = kstore.journal().current_view()?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "unapply".into(),
            lane_name.into(),
        ],
        format!("unapply virtual lane `{lane_name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id.clone(),
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: Some(pre_wt_tree.to_hex()),
            post_wt_tree_oid: Some(new_wt_tree.to_hex()),
            pre_index_tree_oid: Some(old_comp_tree.to_hex()),
            post_index_tree_oid: Some(new_comp_tree.to_hex()),
        },
    )?;

    Ok(LaneUnapplyOutcome {
        lane: updated,
        unapplied_tree_oid: unapplied_tree_oid.map(|o| o.to_hex()),
        op_id: op.op_id,
    })
}

/// Re-apply an unapplied lane onto the composite working tree via algebraic `K-Merge`,
/// persisting a structured `ConflictManifest` if any paths overlap.
pub fn apply_lane(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneApplyOutcome, KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane apply")?;
    let mut lanes = load_lanes_map(repo.common_dir())?;
    let pre_lanes = lanes.clone();
    let Some(existing) = lanes.get(lane_name).cloned() else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    if existing.applied {
        return Err(KineticError::InvalidOp(format!(
            "lane `{lane_name}` is already applied"
        )));
    }
    if let Some(other) =
        crate::lanes::apply_conflict::lanes_with_apply_conflict(&lanes, &cur_wt).first()
    {
        return Err(KineticError::LaneConflict(format!(
            "cannot apply lane `{lane_name}` while lane `{other}` has an unfinished apply conflict; finish it with `arks lane commit {other} -m <msg>` or abort it with `arks lane unapply {other}`"
        )));
    }
    let oid_kind = oid_kind_for(repo);
    let format = repo.object_format();
    let applied_before: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let old_comp_tree = composite_committed_tree(repo, &applied_before)?;
    let old_comp_flat = flatten_tree_with_mode(repo, oid_kind, old_comp_tree)?;
    let wt = scan_working_tree(repo, work_tree, &old_comp_flat)?;
    let unassigned = compute_unassigned_changes(&applied_before, &wt);

    let extra_owned: BTreeSet<String> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .flat_map(|l| l.owned_files.iter().cloned())
        .collect();
    let pre_wt_tree = snapshot_composite_wt_tree(repo, &old_comp_flat, &wt, &extra_owned)?;
    kstore.pin_gc_tree(repo, &pre_wt_tree)?;
    kstore.pin_gc_tree(repo, &old_comp_tree)?;

    let mut sibling_deltas: Vec<(String, Oid)> = Vec::new();
    let mut sibling_pending_flats: BTreeMap<String, BTreeMap<String, (TreeMode, Oid)>> =
        BTreeMap::new();
    for other in lanes.values() {
        if !other.is_applied_in(&cur_wt) {
            continue;
        }
        let pending = extract_pending_tree(
            repo,
            &old_comp_flat,
            &wt,
            &other.owned_files,
            &other.owned_hunks,
        )?;
        if pending != old_comp_tree {
            sibling_pending_flats.insert(
                other.name.clone(),
                flatten_tree_with_mode(repo, oid_kind, pending)?,
            );
            sibling_deltas.push((other.name.clone(), pending));
        }
    }
    let unassigned_files_vec: Vec<String> = unassigned.files.iter().cloned().collect();
    let unassigned_tree = extract_pending_tree(
        repo,
        &old_comp_flat,
        &wt,
        &unassigned_files_vec,
        &unassigned.hunks,
    )?;

    if let Some(target) = lanes.get_mut(lane_name) {
        target.applied = true;
        target.worktree_id = Some(cur_wt.clone());
        target.updated_at_ms = now_ms();
    }
    let applied_after: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let (new_comp_tree, comp_manifest) =
        composite_committed_tree_with_conflicts(repo, &applied_after)?;
    // A conflict of the lane's committed changes with `HEAD` is recorded on the
    // lane (#982); one with another applied lane is refused before any change.
    let mut apply_record = None;
    if let Some(ref manifest) = comp_manifest {
        let head = repo.head_oid().ok();
        let lane_only = match (head, lanes.get(lane_name)) {
            (Some(h), Some(target)) => {
                crate::lanes::apply_conflict::lane_only_conflict(repo, h, &target.clone())?
            }
            _ => None,
        };
        let lane_only_paths: BTreeSet<&str> = lane_only
            .as_ref()
            .map(|m| m.paths.iter().map(|p| p.path.as_str()).collect())
            .unwrap_or_default();
        // A conflicted path that another applied lane's commits also change is a
        // lane-vs-lane overlap, even when it conflicts with `HEAD` as well.
        let mut touched_by_others: BTreeSet<String> = BTreeSet::new();
        for other in lanes
            .values()
            .filter(|l| l.is_applied_in(&cur_wt) && l.name != lane_name)
        {
            let (b, h) = (
                Oid::from_hex(&other.base_commit_oid)?,
                Oid::from_hex(&other.head_commit_oid)?,
            );
            if b == h {
                continue;
            }
            let bf = flatten_tree_with_mode(repo, oid_kind, commit_tree_oid(repo, &b)?)?;
            let hf = flatten_tree_with_mode(repo, oid_kind, commit_tree_oid(repo, &h)?)?;
            for p in &manifest.paths {
                if bf.get(&p.path) != hf.get(&p.path) {
                    touched_by_others.insert(p.path.clone());
                }
            }
        }
        if let Some(p) = manifest.paths.iter().find(|p| {
            !lane_only_paths.contains(p.path.as_str()) || touched_by_others.contains(&p.path)
        }) {
            return Err(KineticError::LaneConflict(format!(
                "committed changes of lane `{lane_name}` overlap another applied lane on `{}`; unapply or integrate that lane first",
                p.path
            )));
        }
        if let (Some(h), Some(m)) = (head, lane_only) {
            let mid = kstore.put_conflict_manifest(&m)?;
            let pending = lanes
                .get(lane_name)
                .and_then(|l| l.unapplied_tree_oid.clone());
            apply_record = Some(crate::lanes::apply_conflict::conflict_record(
                &m, mid, &h, pending,
            ));
        }
    }
    kstore.pin_gc_tree(repo, &new_comp_tree)?;
    let new_comp_flat = flatten_tree_with_mode(repo, oid_kind, new_comp_tree)?;

    let mut wt_expr = ConflictExpr::resolved(Some(new_comp_tree));
    for (_, pending_tree) in &sibling_deltas {
        wt_expr = ConflictExpr::merge(
            &ConflictExpr::resolved(Some(old_comp_tree)),
            &wt_expr,
            &ConflictExpr::resolved(Some(*pending_tree)),
        );
    }
    if unassigned_tree != old_comp_tree {
        wt_expr = ConflictExpr::merge(
            &ConflictExpr::resolved(Some(old_comp_tree)),
            &wt_expr,
            &ConflictExpr::resolved(Some(unassigned_tree)),
        );
    }

    let lane_head_oid = Oid::from_hex(&existing.head_commit_oid)?;
    let lane_head_tree = commit_tree_oid(repo, &lane_head_oid)?;
    let restored_unapplied = existing
        .unapplied_tree_oid
        .as_deref()
        .map(Oid::from_hex)
        .transpose()?;
    if let Some(ut_oid) = restored_unapplied {
        wt_expr = ConflictExpr::merge(
            &ConflictExpr::resolved(Some(lane_head_tree)),
            &wt_expr,
            &ConflictExpr::resolved(Some(ut_oid)),
        );
    }

    let wt_outcome = merge_trees_algebraic(
        repo.store_mut(),
        format,
        &wt_expr,
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )?;
    let new_wt_tree = wt_outcome.git_tree_oid;
    kstore.pin_gc_tree(repo, &new_wt_tree)?;

    let combined_manifest = wt_outcome.conflict_manifest.or(comp_manifest);
    let mut conflicted_paths = Vec::new();
    let conflict_manifest_id = if let Some(ref manifest) = combined_manifest {
        for pc in &manifest.paths {
            conflicted_paths.push(pc.path.clone());
        }
        conflicted_paths.sort();
        conflicted_paths.dedup();
        let cid = kstore.put_conflict_manifest(manifest)?;
        Some(cid)
    } else {
        None
    };

    let _index = hold_index(repo)?;
    let managed_prev = collect_managed_paths(&old_comp_flat, &pre_lanes, &cur_wt);
    materialize_tree_to_work_tree(repo, work_tree, new_wt_tree, &managed_prev)?;
    let head_index_tree = head_or_fallback_index_tree(repo, new_comp_tree);
    sync_index_to_tree(repo, Some(work_tree), head_index_tree)?;

    if new_comp_tree != old_comp_tree {
        for (name, pending_flat) in &sibling_pending_flats {
            if let Some(other) = lanes.get_mut(name) {
                let _ = refresh_lane_hunks_after_base_shift(
                    repo,
                    other,
                    &old_comp_flat,
                    &new_comp_flat,
                    pending_flat,
                )?;
                other.updated_at_ms = now_ms();
                save_lane(repo.common_dir(), other)?;
            }
        }
    }

    if let Some(target) = lanes.get_mut(lane_name) {
        if let Some(ut_oid) = restored_unapplied {
            let lane_head_flat = flatten_tree_with_mode(repo, oid_kind, lane_head_tree)?;
            let ut_flat = flatten_tree_with_mode(repo, oid_kind, ut_oid)?;
            let _ = refresh_lane_hunks_after_base_shift(
                repo,
                target,
                &lane_head_flat,
                &new_comp_flat,
                &ut_flat,
            );
        }
        target.unapplied_tree_oid = None;
        target.apply_conflict = apply_record;
        target.updated_at_ms = now_ms();
    }

    let updated = lanes
        .get(lane_name)
        .cloned()
        .ok_or_else(|| KineticError::NotFound(format!("lane `{lane_name}`")))?;
    save_lane(repo.common_dir(), &updated)?;
    if updated.apply_conflict.is_some() {
        // The record is on disk now: the index takes its unmerged stages.
        sync_index_to_tree(repo, Some(work_tree), head_index_tree)?;
    }
    let post_lanes = load_lanes_map(repo.common_dir())?;

    let (heads, view) = kstore.journal().current_view()?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "apply".into(),
            lane_name.into(),
        ],
        format!("apply virtual lane `{lane_name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id.clone(),
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: Some(pre_wt_tree.to_hex()),
            post_wt_tree_oid: Some(new_wt_tree.to_hex()),
            pre_index_tree_oid: Some(old_comp_tree.to_hex()),
            post_index_tree_oid: Some(new_comp_tree.to_hex()),
        },
    )?;

    Ok(LaneApplyOutcome {
        lane: updated,
        op_id: op.op_id,
        conflict_manifest_id,
        conflicted_paths,
    })
}

fn check_commit_conflicts(
    lane: &LaneRecord,
    all_lanes: &BTreeMap<String, LaneRecord>,
    cur_wt: &str,
    unassigned_hunks: &[HunkOwnership],
) -> Result<(), KineticError> {
    for other in all_lanes.values() {
        if other.name == lane.name || !other.is_applied_in(cur_wt) {
            continue;
        }
        for file in &lane.owned_files {
            if other.owned_files.contains(file) {
                return Err(KineticError::LaneConflict(format!(
                    "lane `{}` cannot commit: file `{file}` is also owned by applied lane `{}`",
                    lane.name, other.name
                )));
            }
            if let Some(oh) = other.owned_hunks.iter().find(|h| &h.path == file) {
                return Err(KineticError::LaneConflict(format!(
                    "lane `{}` cannot commit: file `{file}` overlaps hunk owned by `{}` (lines {}..={})",
                    lane.name,
                    other.name,
                    oh.base_start,
                    oh.base_start + oh.base_count.saturating_sub(1)
                )));
            }
        }
        for lh in &lane.owned_hunks {
            if other.owned_files.contains(&lh.path) {
                return Err(KineticError::LaneConflict(format!(
                    "lane `{}` cannot commit: hunk on `{}` (lines {}..={}) overlaps whole-file ownership in `{}`",
                    lane.name,
                    lh.path,
                    lh.base_start,
                    lh.base_start + lh.base_count.saturating_sub(1),
                    other.name
                )));
            }
            if let Some(oh) = other.owned_hunks.iter().find(|h| hunks_overlap(lh, h)) {
                return Err(KineticError::LaneConflict(format!(
                    "lane `{}` cannot commit: hunk on `{}` lines {}..={} overlaps hunk owned by `{}` (lines {}..={})",
                    lane.name,
                    lh.path,
                    lh.base_start,
                    lh.base_start + lh.base_count.saturating_sub(1),
                    other.name,
                    oh.base_start,
                    oh.base_start + oh.base_count.saturating_sub(1)
                )));
            }
        }
    }

    for lh in &lane.owned_hunks {
        if let Some(uh) = unassigned_hunks.iter().find(|u| hunks_overlap(lh, u)) {
            return Err(KineticError::LaneConflict(format!(
                "lane `{}` cannot commit: hunk on `{}` lines {}..={} overlaps unassigned working-tree hunk (lines {}..={})",
                lane.name,
                lh.path,
                lh.base_start,
                lh.base_start + lh.base_count.saturating_sub(1),
                uh.base_start,
                uh.base_start + uh.base_count.saturating_sub(1)
            )));
        }
    }

    Ok(())
}

/// Build a preview commit tree for `lane_name` without mutating lane manifests, refs,
/// or the K-Journal (used to validate commit hooks against an isolated `GIT_INDEX_FILE`
/// prior to `commit_lane_with_trailer`).
pub fn preview_lane_commit_tree(
    repo: &mut Repository,
    work_tree: &Path,
    lane_name: &str,
    include_all_unassigned: bool,
) -> Result<(Oid, Vec<String>), KineticError> {
    preview_lane_commit_tree_with_converter(
        repo,
        work_tree,
        lane_name,
        include_all_unassigned,
        None,
        false,
    )
}

/// Variant of [`preview_lane_commit_tree`] applying an optional checkin byte converter.
pub fn preview_lane_commit_tree_with_converter(
    repo: &mut Repository,
    work_tree: &Path,
    lane_name: &str,
    include_all_unassigned: bool,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
    allow_revert: bool,
) -> Result<(Oid, Vec<String>), KineticError> {
    validate_lane_name(lane_name)?;
    let lanes = load_lanes_map(repo.common_dir())?;
    let Some(mut target) = lanes.get(lane_name).cloned() else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    let cur_wt = worktree_id_for_repo(repo);
    ensure_lane_owned_by_worktree(&target, &cur_wt, "commit")?;
    if !target.applied {
        return Err(KineticError::InvalidOp(format!(
            "cannot commit unapplied lane `{lane_name}`"
        )));
    }

    let oid_kind = oid_kind_for(repo);
    let applied_before: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let old_comp_tree = composite_committed_tree(repo, &applied_before)?;
    let old_comp_flat = flatten_tree_with_mode(repo, oid_kind, old_comp_tree)?;
    let wt = scan_working_tree_with_converter(repo, work_tree, &old_comp_flat, checkin_convert)?;
    let mut unassigned = compute_unassigned_changes(&applied_before, &wt);

    // Committed lane content put back to `HEAD` by stock Git would be committed as its
    // own removal (#950).
    if !allow_revert {
        let reverted = reverted_paths_in_checkout(repo, &target, &cur_wt, &wt)?;
        if !reverted.is_empty() {
            return Err(reverted_refusal(lane_name, &reverted));
        }
    }

    if include_all_unassigned {
        for path in unassigned.files {
            if !target.owned_files.contains(&path) {
                target.owned_files.push(path);
            }
        }
        target.owned_files.sort();
        for hunk in unassigned.hunks {
            let live_hashes: Option<BTreeSet<&str>> = wt
                .file_hunks
                .get(&hunk.path)
                .map(|list| list.iter().map(|h| h.hunk_hash.as_str()).collect());
            upsert_owned_hunk(&mut target, hunk, live_hashes.as_ref());
        }
        unassigned.files = BTreeSet::new();
        unassigned.hunks = Vec::new();
    }

    let vanished = drop_vanished_owned_files(repo, &mut target, &old_comp_flat, &wt)?;
    if target.owned_files.is_empty() && target.owned_hunks.is_empty() {
        return Err(nothing_to_commit(lane_name, &vanished));
    }

    check_commit_conflicts(&target, &lanes, &cur_wt, &unassigned.hunks)?;
    let commit_tree = build_lane_commit_tree(repo, &target, &old_comp_flat, &wt)?;
    let mut changed_paths: BTreeSet<String> = target.owned_files.iter().cloned().collect();
    for h in &target.owned_hunks {
        changed_paths.insert(h.path.clone());
    }
    Ok((commit_tree, changed_paths.into_iter().collect()))
}

/// Commit ONLY `lane_name`'s owned files and hunks onto `lane.head_commit_oid`,
/// preserving all sibling applied lanes' uncommitted edits on disk and keeping `.git/index`
/// synchronized with `HEAD` while pinning `refs/arks/lanes/<lane_name>`.
#[allow(clippy::too_many_arguments)]
pub fn commit_lane(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    message: &str,
    author: Signature,
    committer: Signature,
    include_all_unassigned: bool,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneCommitOutcome, KineticError> {
    commit_lane_with_trailer(
        repo,
        kstore,
        work_tree,
        lane_name,
        message,
        author,
        committer,
        include_all_unassigned,
        true,
        actor,
        workspace_id,
    )
}

/// Variant of [`commit_lane`] with explicit `Arks-Change-Id` trailer policy control.
#[allow(clippy::too_many_arguments)]
pub fn commit_lane_with_trailer(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    message: &str,
    author: Signature,
    committer: Signature,
    include_all_unassigned: bool,
    emit_change_id_trailer: bool,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneCommitOutcome, KineticError> {
    commit_lane_with_hooks(
        repo,
        kstore,
        work_tree,
        lane_name,
        message,
        author,
        committer,
        include_all_unassigned,
        emit_change_id_trailer,
        actor,
        workspace_id,
        None,
        None,
        false,
    )
}

/// `ChangeUid` for a new commit of `lane` on top of `old_head`.
///
/// A rewrite of the lane head (`reuse_head_change`) keeps that commit's identity. A
/// new commit takes the lane's `change_uid` while no active commit carries it, and a
/// fresh one afterwards, so one `ChangeUid` never names two commits of the chain (#952).
pub(crate) fn lane_commit_change_uid(
    repo: &Repository,
    kstore: &KineticStore,
    lane: &LaneRecord,
    old_head: &Oid,
    reuse_head_change: bool,
) -> Result<ChangeUid, KineticError> {
    if reuse_head_change {
        return Ok(kstore.get_or_synth_envelope(repo, old_head)?.change_uid);
    }
    let lane_uid = ChangeUid::parse_flexible(&lane.change_uid)?;
    let (_, view) = kstore.journal().current_view()?;
    let taken = view
        .change_index
        .get(&lane_uid.to_base32())
        .is_some_and(|commits| !commits.is_empty());
    Ok(if taken {
        ChangeUid::generate()
    } else {
        lane_uid
    })
}

/// Variant of [`commit_lane_with_trailer`] supporting checkin byte conversion and commit
/// signing. `reuse_head_change` marks the commit as a rewrite of the lane head
/// (`--amend`), which keeps that commit's `ChangeUid`.
#[allow(clippy::too_many_arguments)]
pub fn commit_lane_with_hooks(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    message: &str,
    author: Signature,
    committer: Signature,
    include_all_unassigned: bool,
    emit_change_id_trailer: bool,
    actor: &str,
    workspace_id: &str,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
    commit_sign: Option<&CommitSignFn<'_>>,
    reuse_head_change: bool,
) -> Result<LaneCommitOutcome, KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let oid_kind = oid_kind_for(repo);
    let format = repo.object_format();

    // Phase A (UNLOCKED): inspect lane, build isolated ODB commit tree, run signing, and
    // persist the immutable Git commit + KineticEnvelope without blocking sibling lanes.
    let phase_a_lanes = load_lanes_map(repo.common_dir())?;
    let Some(mut phase_a_target) = phase_a_lanes.get(lane_name).cloned() else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    ensure_lane_owned_by_worktree(&phase_a_target, &cur_wt, "commit")?;
    if !phase_a_target.applied {
        return Err(KineticError::InvalidOp(format!(
            "cannot commit unapplied lane `{lane_name}`"
        )));
    }
    if phase_a_target.apply_conflict.is_some() {
        // The resolution of a lane applied with conflicts is a merge onto
        // `HEAD` (#982, §2.14 item 4).
        if reuse_head_change {
            return Err(KineticError::InvalidOp(format!(
                "cannot amend lane `{lane_name}` while its apply conflict is unfinished; run `arks lane commit {lane_name} -m <msg>` to finish it"
            )));
        }
        return crate::lanes::apply_conflict::finish_apply_conflict(
            repo,
            kstore,
            work_tree,
            lane_name,
            message,
            None,
            author,
            committer,
            emit_change_id_trailer,
            actor,
            workspace_id,
            checkin_convert,
            commit_sign,
        );
    }
    let expected_head_oid = phase_a_target.head_commit_oid.clone();

    let phase_a_applied: Vec<&LaneRecord> = phase_a_lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let phase_a_comp_tree = composite_committed_tree(repo, &phase_a_applied)?;
    let phase_a_comp_flat = flatten_tree_with_mode(repo, oid_kind, phase_a_comp_tree)?;
    let phase_a_wt =
        scan_working_tree_with_converter(repo, work_tree, &phase_a_comp_flat, checkin_convert)?;
    let mut phase_a_unassigned = compute_unassigned_changes(&phase_a_applied, &phase_a_wt);

    if include_all_unassigned {
        for path in phase_a_unassigned.files {
            if !phase_a_target.owned_files.contains(&path) {
                phase_a_target.owned_files.push(path);
            }
        }
        phase_a_target.owned_files.sort();
        for hunk in phase_a_unassigned.hunks {
            let live_hashes: Option<BTreeSet<&str>> = phase_a_wt
                .file_hunks
                .get(&hunk.path)
                .map(|list| list.iter().map(|h| h.hunk_hash.as_str()).collect());
            upsert_owned_hunk(&mut phase_a_target, hunk, live_hashes.as_ref());
        }
        phase_a_unassigned.files = BTreeSet::new();
        phase_a_unassigned.hunks = Vec::new();
    }

    let phase_a_vanished =
        drop_vanished_owned_files(repo, &mut phase_a_target, &phase_a_comp_flat, &phase_a_wt)?;
    if phase_a_target.owned_files.is_empty() && phase_a_target.owned_hunks.is_empty() {
        return Err(nothing_to_commit(lane_name, &phase_a_vanished));
    }

    check_commit_conflicts(
        &phase_a_target,
        &phase_a_lanes,
        &cur_wt,
        &phase_a_unassigned.hunks,
    )?;

    let committed_files_set: BTreeSet<String> =
        phase_a_target.owned_files.iter().cloned().collect();
    let committed_hunk_hashes: BTreeSet<String> = phase_a_target
        .owned_hunks
        .iter()
        .map(|h| h.hunk_hash.clone())
        .collect();

    let commit_tree =
        build_lane_commit_tree(repo, &phase_a_target, &phase_a_comp_flat, &phase_a_wt)?;
    let old_head_oid = Oid::from_hex(&expected_head_oid)?;
    let change_uid = lane_commit_change_uid(
        repo,
        kstore,
        &phase_a_target,
        &old_head_oid,
        reuse_head_change,
    )?;

    let spec = KineticCommitSpec {
        tree_oid: commit_tree,
        parents: vec![old_head_oid],
        author,
        committer,
        message: message.to_string(),
        change_uid,
        predecessors: Vec::new(),
        conflict_manifest: None,
        provenance: None,
        visibility: Visibility::Draft,
        emit_change_id_trailer,
    };
    let gpgsig = if let Some(sign_fn) = commit_sign {
        let final_message = if spec.emit_change_id_trailer {
            upsert_change_id_trailer(&spec.message, spec.change_uid)
        } else {
            spec.message.clone()
        };
        let unsigned = Commit {
            tree: spec.tree_oid,
            parents: spec.parents.clone(),
            author: spec.author.clone(),
            committer: spec.committer.clone(),
            gpgsig: None,
            message: final_message,
        };
        sign_fn(repo, &unsigned)?
    } else {
        None
    };
    let (new_commit_oid, new_env) = kstore.create_kinetic_commit_signed(repo, spec, gpgsig)?;

    // Phase B (SHORT CRITICAL SECTION: `wt-<cur_wt>` then `lane-<lane_name>`):
    // CAS-verify lane head, check composite conflicts against live sibling lanes,
    // advance lane/bookmark refs, update `.git/index` and changed projection paths, and journal.
    let _wt_lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane commit")?;
    let _lane_lock = acquire_lane_scoped_lock(repo.common_dir(), lane_name, "lane commit")?;

    let mut lanes = load_lanes_map(repo.common_dir())?;
    let pre_lanes = lanes.clone();
    let Some(live_target) = lanes.get(lane_name).cloned() else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    ensure_lane_owned_by_worktree(&live_target, &cur_wt, "commit")?;
    if !live_target.applied {
        return Err(KineticError::InvalidOp(format!(
            "cannot commit unapplied lane `{lane_name}`"
        )));
    }
    if live_target.head_commit_oid != expected_head_oid {
        return Err(KineticError::LaneConflict(format!(
            "concurrent commit moved lane `{lane_name}` head from {} to {}; retry `arks lane commit`",
            &expected_head_oid[..8.min(expected_head_oid.len())],
            &live_target.head_commit_oid[..8.min(live_target.head_commit_oid.len())]
        )));
    }

    let can_reuse_phase_a_scan = !include_all_unassigned
        && lanes.values().filter(|l| l.is_applied_in(&cur_wt)).count() == phase_a_applied.len()
        && lanes.iter().all(|(k, v)| {
            !v.is_applied_in(&cur_wt)
                || phase_a_lanes
                    .get(k)
                    .is_some_and(|pa| pa.head_commit_oid == v.head_commit_oid)
        });

    let applied_before: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let (old_comp_tree, old_comp_flat, wt_owned_buf);
    let wt: &WorkingTreeState = if can_reuse_phase_a_scan {
        old_comp_tree = phase_a_comp_tree;
        old_comp_flat = phase_a_comp_flat;
        &phase_a_wt
    } else {
        old_comp_tree = composite_committed_tree(repo, &applied_before)?;
        old_comp_flat = flatten_tree_with_mode(repo, oid_kind, old_comp_tree)?;
        wt_owned_buf =
            scan_working_tree_with_converter(repo, work_tree, &old_comp_flat, checkin_convert)?;
        &wt_owned_buf
    };
    let unassigned = compute_unassigned_changes(&applied_before, wt);

    let mut target = live_target;
    if include_all_unassigned {
        for path in &unassigned.files {
            if !target.owned_files.contains(path) {
                target.owned_files.push(path.clone());
            }
        }
        target.owned_files.sort();
        for hunk in &unassigned.hunks {
            let live_hashes: Option<BTreeSet<&str>> = wt
                .file_hunks
                .get(&hunk.path)
                .map(|list| list.iter().map(|h| h.hunk_hash.as_str()).collect());
            upsert_owned_hunk(&mut target, hunk.clone(), live_hashes.as_ref());
        }
    }
    // Vanished new files were left out of the commit tree; release them here so the
    // lane does not keep owning a path that exists nowhere.
    drop_vanished_owned_files(repo, &mut target, &old_comp_flat, wt)?;

    let extra_owned: BTreeSet<String> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .flat_map(|l| l.owned_files.iter().cloned())
        .chain(target.owned_files.iter().cloned())
        .collect();
    let pre_wt_tree = snapshot_composite_wt_tree(repo, &old_comp_flat, wt, &extra_owned)?;
    kstore.pin_gc_tree(repo, &pre_wt_tree)?;
    kstore.pin_gc_tree(repo, &old_comp_tree)?;

    let mut target_touched_paths: BTreeSet<String> = target.owned_files.iter().cloned().collect();
    for h in &target.owned_hunks {
        target_touched_paths.insert(h.path.clone());
    }

    let mut sibling_deltas: Vec<(String, Oid)> = Vec::new();
    let mut sibling_pending_flats: BTreeMap<String, BTreeMap<String, (TreeMode, Oid)>> =
        BTreeMap::new();
    for other in lanes.values() {
        if !other.is_applied_in(&cur_wt) || other.name == lane_name {
            continue;
        }
        let pending_res = extract_pending_tree(
            repo,
            &old_comp_flat,
            wt,
            &other.owned_files,
            &other.owned_hunks,
        );
        let pending = match pending_res {
            Ok(tree) => tree,
            Err(
                err @ (KineticError::Repo(_)
                | KineticError::Store(_)
                | KineticError::Io(_)
                | KineticError::Refs(_)
                | KineticError::Object(_)
                | KineticError::Oid(_)),
            ) => return Err(err),
            Err(_) => {
                // Cross-lane isolation: an unrelated sibling's stale/broken hunks on disjoint
                // paths must NEVER block this lane's commit. Extract strict hunks only for shared
                // paths and preserve untouched working-tree contents on disjoint sibling paths.
                let shared_hunks: Vec<HunkOwnership> = other
                    .owned_hunks
                    .iter()
                    .filter(|h| target_touched_paths.contains(&h.path))
                    .cloned()
                    .collect();
                let mut disjoint_paths: BTreeSet<String> = other
                    .owned_files
                    .iter()
                    .filter(|p| !target_touched_paths.contains(*p))
                    .cloned()
                    .collect();
                for h in &other.owned_hunks {
                    if !target_touched_paths.contains(&h.path) {
                        disjoint_paths.insert(h.path.clone());
                    }
                }
                let shared_tree =
                    extract_pending_tree(repo, &old_comp_flat, wt, &[], &shared_hunks)?;
                if disjoint_paths.is_empty() {
                    shared_tree
                } else {
                    let shared_flat = flatten_tree_with_mode(repo, oid_kind, shared_tree)?;
                    preserve_paths_from_wt_tree(repo, &shared_flat, wt, &disjoint_paths)?
                }
            }
        };
        if pending != old_comp_tree {
            sibling_pending_flats.insert(
                other.name.clone(),
                flatten_tree_with_mode(repo, oid_kind, pending)?,
            );
            sibling_deltas.push((other.name.clone(), pending));
        }
    }
    let unassigned_tree = if include_all_unassigned {
        old_comp_tree
    } else {
        let unassigned_files_vec: Vec<String> = unassigned.files.iter().cloned().collect();
        extract_pending_tree(
            repo,
            &old_comp_flat,
            wt,
            &unassigned_files_vec,
            &unassigned.hunks,
        )?
    };

    let mut post_commit_target = target.clone();
    post_commit_target.head_commit_oid = new_commit_oid.to_hex();
    if include_all_unassigned {
        post_commit_target.owned_files.clear();
        post_commit_target.owned_hunks.clear();
    } else {
        post_commit_target
            .owned_files
            .retain(|f| !committed_files_set.contains(f));
        post_commit_target
            .owned_hunks
            .retain(|h| !committed_hunk_hashes.contains(&h.hunk_hash));
    }
    post_commit_target.unapplied_tree_oid = None;
    post_commit_target.updated_at_ms = now_ms();
    lanes.insert(lane_name.to_string(), post_commit_target.clone());

    let applied_after: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let (new_comp_tree, comp_conflicts) =
        composite_committed_tree_with_conflicts(repo, &applied_after)?;
    if let Some(manifest) = comp_conflicts
        && let Some(path) =
            crate::lanes::apply_conflict::unexpected_composite_conflict(&manifest, &lanes, &cur_wt)
    {
        let _ = kstore.put_conflict_manifest(&manifest)?;
        let detail = if applied_after.len() > 1 {
            format!(
                "committing lane `{lane_name}` conflicts with another applied lane or the checked-out HEAD baseline on `{path}`"
            )
        } else {
            format!(
                "committing lane `{lane_name}` conflicts with the checked-out HEAD baseline on `{path}`"
            )
        };
        return Err(KineticError::LaneConflict(detail));
    }
    kstore.pin_gc_tree(repo, &new_comp_tree)?;
    let new_comp_flat = flatten_tree_with_mode(repo, oid_kind, new_comp_tree)?;

    let mut wt_expr = ConflictExpr::resolved(Some(new_comp_tree));
    for (_, pending_tree) in &sibling_deltas {
        wt_expr = ConflictExpr::merge(
            &ConflictExpr::resolved(Some(old_comp_tree)),
            &wt_expr,
            &ConflictExpr::resolved(Some(*pending_tree)),
        );
    }
    if unassigned_tree != old_comp_tree {
        wt_expr = ConflictExpr::merge(
            &ConflictExpr::resolved(Some(old_comp_tree)),
            &wt_expr,
            &ConflictExpr::resolved(Some(unassigned_tree)),
        );
    }
    let wt_outcome = merge_trees_algebraic(
        repo.store_mut(),
        format,
        &wt_expr,
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )?;
    if let Some(manifest) = wt_outcome.conflict_manifest {
        let _ = kstore.put_conflict_manifest(&manifest)?;
        return Err(KineticError::LaneConflict(format!(
            "re-projection after committing lane `{lane_name}` hit conflict on `{}`",
            manifest
                .paths
                .first()
                .map(|p| p.path.as_str())
                .unwrap_or("<unknown>")
        )));
    }
    let new_wt_tree = wt_outcome.git_tree_oid;
    kstore.pin_gc_tree(repo, &new_wt_tree)?;

    // Advance lane ref (`refs/arks/lanes/<name>`), GC keep ref, and optional bound bookmark
    // only after all conflict checks and tree projections succeed cleanly.
    let _index = hold_index(repo)?;
    let (heads, mut view) = kstore.journal().current_view()?;
    view.record_change_commit(
        &new_env.change_uid.to_base32(),
        &new_commit_oid.to_hex(),
        None,
    );
    let lane_ref = crate::lanes::lane_ref_name(lane_name);
    crate::lanes::cas_update_ref(repo, &lane_ref, &new_commit_oid)?;
    view.refs.insert(
        lane_ref,
        crate::journal::RefState::Resolved(new_commit_oid.to_hex()),
    );
    kstore.pin_gc_keep_ref(repo, &new_commit_oid)?;
    if let Some(ref bm) = post_commit_target.bookmark {
        let ref_name = if bm.starts_with("refs/") {
            bm.clone()
        } else {
            format!("refs/heads/{bm}")
        };
        crate::lanes::cas_update_ref(repo, &ref_name, &new_commit_oid)?;
        view.refs.insert(
            ref_name,
            crate::journal::RefState::Resolved(new_commit_oid.to_hex()),
        );
    }

    let managed_prev = collect_managed_paths(&old_comp_flat, &pre_lanes, &cur_wt);
    materialize_tree_to_work_tree_against(
        repo,
        work_tree,
        new_wt_tree,
        Some(pre_wt_tree),
        &managed_prev,
    )?;
    let pre_head_index_tree = head_or_fallback_index_tree(repo, old_comp_tree);
    let post_head_index_tree = head_or_fallback_index_tree(repo, new_comp_tree);
    let mut warnings = Vec::new();
    if let Some(msg) = crate::lanes::unsupported_paths_message(&wt.unsupported_paths) {
        warnings.push(msg);
    }
    let synced_index_oid = match sync_index_to_tree(repo, Some(work_tree), post_head_index_tree) {
        Ok(()) => Some(post_head_index_tree.to_hex()),
        Err(err) => {
            warnings.push(format!(
                "lane `{lane_name}` commit {} landed, but syncing `.git/index` failed: {err}",
                &new_commit_oid.to_hex()[..8]
            ));
            None
        }
    };

    let mut refreshed_lanes = Vec::new();
    if new_comp_tree != old_comp_tree {
        for (name, pending_flat) in &sibling_pending_flats {
            if let Some(other) = lanes.get_mut(name)
                && refresh_lane_hunks_after_base_shift(
                    repo,
                    other,
                    &old_comp_flat,
                    &new_comp_flat,
                    pending_flat,
                )?
            {
                other.updated_at_ms = now_ms();
                save_lane(repo.common_dir(), other)?;
                refreshed_lanes.push(name.clone());
            }
        }
    }

    save_lane(repo.common_dir(), &post_commit_target)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "commit".into(),
            lane_name.into(),
        ],
        format!(
            "commit virtual lane `{lane_name}` -> {}",
            new_commit_oid.to_hex()
        ),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id.clone(),
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: Some(pre_wt_tree.to_hex()),
            post_wt_tree_oid: Some(new_wt_tree.to_hex()),
            pre_index_tree_oid: Some(pre_head_index_tree.to_hex()),
            post_index_tree_oid: synced_index_oid,
        },
    )?;

    Ok(LaneCommitOutcome {
        lane: post_commit_target,
        commit_oid: new_commit_oid.to_hex(),
        tree_oid: commit_tree.to_hex(),
        change_uid: new_env.change_uid.to_base32(),
        op_id: op.op_id,
        refreshed_lanes,
        warnings,
    })
}

fn lane_commit_stack(
    repo: &Repository,
    lane: &LaneRecord,
) -> Result<(Oid, Vec<Oid>), KineticError> {
    let base_oid = Oid::from_hex(&lane.base_commit_oid)?;
    let head_oid = Oid::from_hex(&lane.head_commit_oid)?;
    if base_oid == head_oid {
        return Ok((base_oid, Vec::new()));
    }
    let mut chain = Vec::new();
    let mut cur = head_oid;
    let mut steps = 0usize;
    while cur != base_oid && steps < 4096 {
        chain.push(cur);
        let raw = repo.get_object(&cur)?;
        let commit = Commit::decode(&raw.payload)?;
        let Some(&parent) = commit.parents.first() else {
            break;
        };
        cur = parent;
        steps += 1;
    }
    chain.reverse();
    Ok((base_oid, chain))
}

/// Route unassigned working-tree hunks and files automatically to matching applied lanes.
///
/// With `dry_run = true`, returns the planned attributions and ambiguities without mutating disk.
/// With `dry_run = false`, fails closed if any unassigned change is ambiguous or unattributable.
pub fn absorb_into_lanes(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    target_lane: Option<&str>,
    dry_run: bool,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneAbsorbPlan, KineticError> {
    if let Some(name) = target_lane {
        validate_lane_name(name)?;
    }
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = if !dry_run {
        Some(acquire_worktree_lock(
            repo.common_dir(),
            &cur_wt,
            "lane absorb",
        )?)
    } else {
        None
    };
    let mut lanes = load_lanes_map(repo.common_dir())?;
    let pre_lanes = lanes.clone();

    if let Some(name) = target_lane {
        let Some(rec) = lanes.get(name) else {
            return Err(KineticError::NotFound(format!("lane `{name}`")));
        };
        ensure_lane_owned_by_worktree(rec, &cur_wt, "absorb")?;
        if !rec.applied {
            return Err(KineticError::InvalidOp(format!(
                "cannot absorb into unapplied lane `{name}`"
            )));
        }
    }

    let applied_refs: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let comp_tree = composite_committed_tree(repo, &applied_refs)?;
    let oid_kind = oid_kind_for(repo);
    let base_flat = flatten_tree_with_mode(repo, oid_kind, comp_tree)?;
    let wt = scan_working_tree(repo, work_tree, &base_flat)?;
    let unassigned = compute_unassigned_changes(&applied_refs, &wt);

    // Precompute commit-ancestry absorb attribution per applied lane that has commits.
    let mut commit_stack_candidates: BTreeMap<(String, usize, usize), BTreeSet<String>> =
        BTreeMap::new();
    if target_lane.is_none() && !unassigned.hunks.is_empty() {
        let wt_unassigned_tree =
            extract_pending_tree(repo, &base_flat, &wt, &[], &unassigned.hunks)?;
        for lane in &applied_refs {
            let (base_oid, stack) = lane_commit_stack(repo, lane)?;
            if stack.is_empty() {
                continue;
            }
            if let Ok(ap) = plan_absorb(repo, kstore, Some(base_oid), &stack, wt_unassigned_tree) {
                for abs in ap.absorbed {
                    // Match `AbsorbedHunk` (`0`-based half-open `[base_start_line, base_end_line)`)
                    // against 1-based `HunkOwnership`.
                    for uh in &unassigned.hunks {
                        if uh.path == abs.path {
                            let (b0, b1, _, _) = crate::lanes::hunk::hunk_to_zero_based(uh);
                            if crate::lanes::hunk::base_ranges_overlap(
                                b0,
                                b1,
                                abs.base_start_line,
                                abs.base_end_line,
                            ) {
                                commit_stack_candidates
                                    .entry((uh.path.clone(), uh.base_start, uh.base_count))
                                    .or_default()
                                    .insert(lane.name.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    let mut plan = LaneAbsorbPlan {
        dry_run,
        ..LaneAbsorbPlan::default()
    };

    for path in &unassigned.files {
        let candidates: Vec<String> = if let Some(name) = target_lane {
            let sibling_owns_hunk = lanes.values().any(|other| {
                other.name != name
                    && other.is_applied_in(&cur_wt)
                    && other.owned_hunks.iter().any(|h| &h.path == path)
            });
            if sibling_owns_hunk {
                vec![]
            } else {
                vec![name.to_string()]
            }
        } else {
            applied_refs
                .iter()
                .filter(|l| {
                    l.owned_files.contains(path) || l.owned_hunks.iter().any(|h| &h.path == path)
                })
                .map(|l| l.name.clone())
                .collect()
        };

        if candidates.len() == 1 {
            plan.routed.push(LaneAbsorbEntry {
                lane: candidates[0].clone(),
                path: path.clone(),
                hunk: None,
                file_level: true,
                reason: if target_lane.is_some() {
                    "explicit target lane".into()
                } else {
                    "unique path ownership match".into()
                },
            });
        } else {
            plan.ambiguous.push(LaneAbsorbAmbiguity {
                path: path.clone(),
                hunk: None,
                candidates,
                reason: if target_lane.is_some() {
                    "sibling lane owns hunks on this file".into()
                } else {
                    "cannot unambiguously attribute file change to a single applied lane".into()
                },
            });
        }
    }

    for hunk in &unassigned.hunks {
        if let Some(name) = target_lane {
            match ensure_hunk_disjoint_from_siblings(&lanes, name, &cur_wt, hunk) {
                Ok(()) => plan.routed.push(LaneAbsorbEntry {
                    lane: name.to_string(),
                    path: hunk.path.clone(),
                    hunk: Some(hunk.clone()),
                    file_level: false,
                    reason: "explicit target lane".into(),
                }),
                Err(err) => plan.ambiguous.push(LaneAbsorbAmbiguity {
                    path: hunk.path.clone(),
                    hunk: Some(hunk.clone()),
                    candidates: vec![name.to_string()],
                    reason: err.to_string(),
                }),
            }
            continue;
        }

        let ancestry_hits = commit_stack_candidates
            .get(&(hunk.path.clone(), hunk.base_start, hunk.base_count))
            .cloned()
            .unwrap_or_default();

        let path_owners: BTreeSet<String> = applied_refs
            .iter()
            .filter(|l| {
                l.owned_files.contains(&hunk.path)
                    || l.owned_hunks.iter().any(|h| h.path == hunk.path)
            })
            .map(|l| l.name.clone())
            .collect();

        let (chosen, reason) = if ancestry_hits.len() == 1 {
            let only = ancestry_hits.iter().next().cloned().unwrap_or_default();
            (
                Some(only),
                "unique ancestor commit line provenance".to_string(),
            )
        } else if ancestry_hits.is_empty() && path_owners.len() == 1 {
            let only = path_owners.iter().next().cloned().unwrap_or_default();
            (Some(only), "unique applied lane touching file".to_string())
        } else {
            let mut combined = ancestry_hits;
            combined.extend(path_owners);
            plan.ambiguous.push(LaneAbsorbAmbiguity {
                path: hunk.path.clone(),
                hunk: Some(hunk.clone()),
                candidates: combined.into_iter().collect(),
                reason: "ambiguous or unattributed hunk across applied lanes".into(),
            });
            continue;
        };

        if let Some(lane_name) = chosen {
            if let Err(err) = ensure_hunk_disjoint_from_siblings(&lanes, &lane_name, &cur_wt, hunk)
            {
                plan.ambiguous.push(LaneAbsorbAmbiguity {
                    path: hunk.path.clone(),
                    hunk: Some(hunk.clone()),
                    candidates: vec![lane_name],
                    reason: err.to_string(),
                });
            } else {
                plan.routed.push(LaneAbsorbEntry {
                    lane: lane_name,
                    path: hunk.path.clone(),
                    hunk: Some(hunk.clone()),
                    file_level: false,
                    reason,
                });
            }
        }
    }

    if dry_run {
        return Ok(plan);
    }

    if !plan.ambiguous.is_empty() {
        let first = &plan.ambiguous[0];
        return Err(KineticError::LaneConflict(format!(
            "absorb failed closed on ambiguous change `{}`: {}",
            first.path, first.reason
        )));
    }

    if plan.routed.is_empty() {
        return Ok(plan);
    }

    let mut touched_lanes = BTreeSet::new();
    for item in &plan.routed {
        let Some(lane) = lanes.get_mut(&item.lane) else {
            continue;
        };
        if item.file_level {
            if !lane.owned_files.contains(&item.path) {
                lane.owned_files.push(item.path.clone());
                lane.owned_files.sort();
            }
        } else if let Some(ref hunk) = item.hunk {
            let live_hashes: Option<BTreeSet<&str>> = wt
                .file_hunks
                .get(&hunk.path)
                .map(|list| list.iter().map(|h| h.hunk_hash.as_str()).collect());
            upsert_owned_hunk(lane, hunk.clone(), live_hashes.as_ref());
        }
        lane.updated_at_ms = now_ms();
        touched_lanes.insert(item.lane.clone());
    }

    let (heads, view) = kstore.journal().current_view()?;
    for name in &touched_lanes {
        if let Some(lane) = lanes.get(name) {
            save_lane(repo.common_dir(), lane)?;
        }
    }
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec!["arks".into(), "lane".into(), "absorb".into()],
        format!("absorb {} change(s) into virtual lanes", plan.routed.len()),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id.clone(),
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;
    plan.op_id = Some(op.op_id);

    Ok(plan)
}

/// Reverse `steps` mutating `K-Journal` lane operations, restoring lane manifests,
/// `RepoView`, bound bookmark refs, working-tree files, and `.git/index`.
pub fn undo_lane_op(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    steps: usize,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneUndoOutcome, KineticError> {
    if steps == 0 {
        return Err(KineticError::InvalidOp("undo steps must be >= 1".into()));
    }
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane undo")?;
    let heads = kstore.journal().head_op_ids()?;
    let Some(tip_id) = heads.last().cloned() else {
        return Err(KineticError::NotFound("operation journal is empty".into()));
    };

    let mut cur_op = kstore.journal().load_op(&tip_id)?;
    let mut earliest_undone_op_id = cur_op.op_id.clone();
    for _ in 0..steps {
        earliest_undone_op_id = cur_op.op_id.clone();
        let Some(parent_id) = cur_op.parent_ops.first().cloned() else {
            return Err(KineticError::NotFound(format!(
                "cannot undo {steps} op(s): reached root op {}",
                cur_op.op_id
            )));
        };
        cur_op = kstore.journal().load_op(&parent_id)?;
    }
    let target_op_id = cur_op.op_id.clone();

    let (restored_lanes_map, target_wt_tree, target_index_tree) =
        if let Some(snap) = load_lane_op_snapshot(repo.common_dir(), &earliest_undone_op_id)? {
            (
                snap.pre_lanes,
                snap.pre_wt_tree_oid,
                snap.pre_index_tree_oid,
            )
        } else if let Some(target_snap) = load_lane_op_snapshot(repo.common_dir(), &target_op_id)? {
            (
                target_snap.post_lanes,
                target_snap.post_wt_tree_oid,
                target_snap.post_index_tree_oid,
            )
        } else {
            return Err(KineticError::NotFound(format!(
                "lane snapshot missing for undone operation `{earliest_undone_op_id}`"
            )));
        };

    let cur_lanes = load_lanes_map(repo.common_dir())?;
    let cur_wt = worktree_id_for_repo(repo);
    let oid_kind = oid_kind_for(repo);
    let cur_applied: Vec<&LaneRecord> = cur_lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let cur_comp_tree = composite_committed_tree(repo, &cur_applied)?;
    let cur_comp_flat = flatten_tree_with_mode(repo, oid_kind, cur_comp_tree)?;
    let cur_wt_scan = scan_working_tree(repo, work_tree, &cur_comp_flat)?;
    let extra_owned: BTreeSet<String> = cur_lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .flat_map(|l| l.owned_files.iter().cloned())
        .collect();
    let cur_wt_tree = snapshot_composite_wt_tree(repo, &cur_comp_flat, &cur_wt_scan, &extra_owned)?;
    kstore.pin_gc_tree(repo, &cur_wt_tree)?;
    kstore.pin_gc_tree(repo, &cur_comp_tree)?;

    // The working tree gets back only the paths the undone operations wrote:
    // those that differ between the tree recorded before them and the tree
    // recorded after the latest one. Everything else, such as another lane's
    // uncommitted edit, stays as it is on disk (#1019).
    let tip_post_wt = load_lane_op_snapshot(repo.common_dir(), &tip_id)?
        .and_then(|snap| snap.post_wt_tree_oid)
        .and_then(|hex| Oid::from_hex(&hex).ok());
    let target_wt_oid = match target_wt_tree {
        Some(ref hex) => Some(Oid::from_hex(hex)?),
        None => None,
    };
    let scoped_restore = match (tip_post_wt, target_wt_oid) {
        (Some(post), Some(target)) => {
            let post_flat = flatten_tree_with_mode(repo, oid_kind, post)?;
            let target_flat = flatten_tree_with_mode(repo, oid_kind, target)?;
            let cur_flat = flatten_tree_with_mode(repo, oid_kind, cur_wt_tree)?;
            let changed: BTreeSet<String> = post_flat
                .keys()
                .chain(target_flat.keys())
                .filter(|path| post_flat.get(*path) != target_flat.get(*path))
                .cloned()
                .collect();
            let blocking: Vec<&str> = changed
                .iter()
                .filter(|path| {
                    let cur = cur_flat.get(*path);
                    cur != post_flat.get(*path) && cur != target_flat.get(*path)
                })
                .map(String::as_str)
                .collect();
            if !blocking.is_empty() {
                return Err(KineticError::InvalidOp(format!(
                    "Your local changes to the following files would be overwritten by undo:\n  {}\nPlease commit your changes or stash them before you undo; nothing was changed.",
                    blocking.join("\n  ")
                )));
            }
            let mut scoped_flat = cur_flat;
            for path in &changed {
                match target_flat.get(path) {
                    Some(entry) => {
                        scoped_flat.insert(path.clone(), *entry);
                    }
                    None => {
                        scoped_flat.remove(path);
                    }
                }
            }
            let scoped_tree =
                crate::absorb::write_flat_tree(repo, repo.object_format(), &scoped_flat)?;
            Some((scoped_tree, changed))
        }
        _ => None,
    };

    let _index = hold_index(repo)?;
    let (undo_op, restored_view) = kstore.journal().undo(steps, actor, workspace_id)?;
    let restored_lanes = restore_lanes_map(repo.common_dir(), &restored_lanes_map)?;

    // Restore any bookmark refs and hidden lane refs tracked by undone lanes.
    let mut bookmark_refs: BTreeSet<String> = BTreeSet::new();
    for lane in cur_lanes.values().chain(restored_lanes_map.values()) {
        bookmark_refs.insert(crate::lanes::lane_ref_name(&lane.name));
        if let Some(ref bm) = lane.bookmark {
            let ref_name = if bm.starts_with("refs/") {
                bm.clone()
            } else {
                format!("refs/heads/{bm}")
            };
            bookmark_refs.insert(ref_name);
        }
    }
    for ref_name in bookmark_refs {
        match restored_view.refs.get(&ref_name) {
            Some(crate::journal::RefState::Resolved(hex)) => {
                if let Ok(oid) = Oid::from_hex(hex) {
                    crate::lanes::cas_update_ref(repo, &ref_name, &oid)?;
                }
            }
            None => {
                let _ = crate::lanes::cas_delete_ref_if_present(repo, &ref_name);
            }
            Some(crate::journal::RefState::Conflicted(_)) => {}
        }
    }

    if let Some((scoped_tree, changed)) = scoped_restore {
        crate::lanes::projection::materialize_tree_to_work_tree_against(
            repo,
            work_tree,
            scoped_tree,
            Some(cur_wt_tree),
            &changed,
        )?;
    } else if let Some(wt_oid) = target_wt_oid {
        let managed_prev = collect_managed_paths(&cur_comp_flat, &cur_lanes, &cur_wt);
        materialize_tree_to_work_tree(repo, work_tree, wt_oid, &managed_prev)?;
    }

    let restored_applied: Vec<&LaneRecord> = restored_lanes_map
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let restored_comp_tree = match target_index_tree {
        Some(ref idx_hex) => Oid::from_hex(idx_hex)?,
        None => {
            let fallback_comp_tree = composite_committed_tree(repo, &restored_applied)?;
            head_or_fallback_index_tree(repo, fallback_comp_tree)
        }
    };
    sync_index_to_tree(repo, Some(work_tree), restored_comp_tree)?;

    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: undo_op.op_id.clone(),
            pre_lanes: cur_lanes,
            post_lanes: restored_lanes_map,
            pre_wt_tree_oid: Some(cur_wt_tree.to_hex()),
            post_wt_tree_oid: target_wt_tree,
            pre_index_tree_oid: Some(cur_comp_tree.to_hex()),
            post_index_tree_oid: Some(restored_comp_tree.to_hex()),
        },
    )?;

    Ok(LaneUndoOutcome {
        undo_op_id: undo_op.op_id,
        restored_target_op_id: target_op_id,
        restored_lanes,
    })
}

/// Resolve the virtual lane map in effect as of `target_op_id` by walking back to the most
/// recent operation at or before `target_op_id` that recorded a [`LaneOpSnapshot`].
fn resolve_lanes_at_op(
    kstore: &KineticStore,
    common_dir: &Path,
    target_op_id: &str,
) -> Result<BTreeMap<String, LaneRecord>, KineticError> {
    let mut visited = BTreeSet::new();
    let mut cur_id = Some(target_op_id.to_string());
    while let Some(id) = cur_id.take() {
        if !visited.insert(id.clone()) || visited.len() > 65_536 {
            break;
        }
        if let Some(snap) = load_lane_op_snapshot(common_dir, &id)? {
            return Ok(snap.post_lanes);
        }
        if let Ok(op) = kstore.journal().load_op(&id) {
            cur_id = op.parent_ops.first().cloned();
        }
    }
    Ok(BTreeMap::new())
}

/// The trees the working tree projects now and after the journal is restored
/// to `target_op_id` with `target_head` checked out: the commit plus the
/// difference of every lane applied in this worktree.
///
/// A restore that writes only the difference between the two leaves every
/// other path, and so every uncommitted edit outside that difference, alone.
/// `target_op_id` of `None` keeps the current lanes on the target side.
pub fn restore_projection_trees(
    repo: &mut Repository,
    kstore: &KineticStore,
    target_op_id: Option<&str>,
    current_head: Option<&Oid>,
    target_head: Option<&Oid>,
) -> Result<(Oid, Oid), KineticError> {
    let cur_wt = worktree_id_for_repo(repo);
    let cur_lanes = load_lanes_map(repo.common_dir())?;
    let cur_applied: Vec<&LaneRecord> = cur_lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    // The working-copy commit of the journal view when the caller knows it (a
    // snapshot draft may be ahead of nothing but itself), else the checked-out `HEAD`.
    let cur_head = current_head.copied().or_else(|| repo.head_oid().ok());
    let (cur_tree, _) =
        crate::lanes::projection::composite_committed_tree_at(repo, cur_head, &cur_applied)?;

    let target_lanes = match target_op_id {
        Some(op) => resolve_lanes_at_op(kstore, repo.common_dir(), op)?,
        None => cur_lanes.clone(),
    };
    let target_applied: Vec<&LaneRecord> = target_lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let anchor = target_head.copied().or(cur_head);
    let (target_tree, _) =
        crate::lanes::projection::composite_committed_tree_at(repo, anchor, &target_applied)?;
    Ok((cur_tree, target_tree))
}

/// Before/after lane maps and restored lane names produced by [`restore_lanes_and_refs_at_op`].
pub type RestoredLanesSnapshot = (
    BTreeMap<String, LaneRecord>,
    BTreeMap<String, LaneRecord>,
    Vec<String>,
);

/// Reconcile lane manifests and `refs/arks/lanes/*` refs to match `target_op_id`.
///
/// Returns `(pre_lanes, post_lanes, restored_lane_names)`.
pub fn restore_lanes_and_refs_at_op(
    repo: &mut Repository,
    kstore: &KineticStore,
    target_op_id: &str,
) -> Result<RestoredLanesSnapshot, KineticError> {
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "op restore lanes")?;
    let pre_lanes = load_lanes_map(repo.common_dir())?;
    let target_lanes = resolve_lanes_at_op(kstore, repo.common_dir(), target_op_id)?;
    let restored_names = restore_lanes_map(repo.common_dir(), &target_lanes)?;

    let mut lane_ref_names: BTreeSet<String> = BTreeSet::new();
    for lane_name in pre_lanes.keys().chain(target_lanes.keys()) {
        lane_ref_names.insert(crate::lanes::lane_ref_name(lane_name));
    }
    if let Ok(live_lane_refs) = repo.refs().list_refs("refs/arks/lanes/") {
        for (refname, _) in live_lane_refs {
            lane_ref_names.insert(refname);
        }
    }
    for ref_name in lane_ref_names {
        let short = ref_name.strip_prefix("refs/arks/lanes/").unwrap_or("");
        match target_lanes.get(short) {
            Some(rec) if rec.head_commit_oid != rec.base_commit_oid => {
                if let Ok(oid) = Oid::from_hex(&rec.head_commit_oid)
                    && repo.get_object(&oid).is_ok()
                {
                    crate::lanes::cas_update_ref(repo, &ref_name, &oid)?;
                }
            }
            _ => {
                let _ = crate::lanes::cas_delete_ref_if_present(repo, &ref_name);
            }
        }
    }

    Ok((pre_lanes, target_lanes, restored_names))
}

/// Rebuild virtual-lane file/hunk ownership cleanly from active leases and the working tree,
/// removing duplicate/stale hunk records and no-longer-dirty owned files.
#[allow(clippy::too_many_arguments)]
pub fn repair_lanes(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    target_lane: Option<&str>,
    lease_scopes: &[LeaseLaneScope],
    now: u64,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneRepairOutcome, KineticError> {
    if let Some(name) = target_lane {
        validate_lane_name(name)?;
    }
    cleanup_legacy_lane_lock(repo.common_dir());
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane repair")?;
    let mut lanes = load_lanes_map(repo.common_dir())?;
    let pre_lanes = lanes.clone();

    if let Some(name) = target_lane {
        let Some(rec) = lanes.get(name) else {
            return Err(KineticError::NotFound(format!("lane `{name}`")));
        };
        ensure_lane_owned_by_worktree(rec, &cur_wt, "repair")?;
        if !rec.applied {
            return Err(KineticError::InvalidOp(format!(
                "cannot repair unapplied lane `{name}`"
            )));
        }
    }

    // Recreate lane refs deleted behind arks (#908). A lane ref is repository-wide, so
    // an unnamed repair covers every lane, not only the ones applied in this worktree.
    let mut restored_refs: BTreeMap<String, Oid> = BTreeMap::new();
    for lane in pre_lanes.values() {
        if target_lane.is_none_or(|t| t == lane.name)
            && lane_ref_missing(repo, lane)
            && let Some(head) = restore_missing_lane_ref(repo, &lane.name)?
        {
            restored_refs.insert(lane.name.clone(), head);
        }
    }

    let oid_kind = oid_kind_for(repo);
    let applied_refs: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let comp_tree = composite_committed_tree(repo, &applied_refs)?;
    let base_flat = flatten_tree_with_mode(repo, oid_kind, comp_tree)?;
    let wt = scan_working_tree(repo, work_tree, &base_flat)?;
    let scopes = collect_active_lease_scopes(repo, &lanes, lease_scopes, &cur_wt, now);

    let dirty_files: BTreeSet<String> = wt
        .untracked_paths
        .iter()
        .chain(wt.deleted_paths.iter())
        .chain(wt.modified_paths.iter())
        .cloned()
        .collect();
    let live_hashes_by_path: BTreeMap<String, BTreeSet<String>> = wt
        .file_hunks
        .iter()
        .map(|(p, list)| {
            (
                p.clone(),
                list.iter().map(|h| h.hunk_hash.clone()).collect(),
            )
        })
        .collect();

    let target_names: Vec<String> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt) && target_lane.is_none_or(|t| t == l.name))
        .map(|l| l.name.clone())
        .collect();

    let mut report_by_lane: BTreeMap<String, LaneRepairEntry> = BTreeMap::new();
    let mut any_lane_changed = false;

    for name in &target_names {
        let Some(lane) = lanes.get_mut(name) else {
            continue;
        };
        let orig_files_len = lane.owned_files.len();
        lane.owned_files.retain(|f| dirty_files.contains(f));
        let removed_clean_files = orig_files_len.saturating_sub(lane.owned_files.len());

        let mut removed_duplicate_hunks = 0usize;
        let mut removed_stale_hunks = 0usize;
        let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
        let mut retained = Vec::with_capacity(lane.owned_hunks.len());
        for h in lane.owned_hunks.drain(..) {
            if lane.owned_files.contains(&h.path) {
                removed_duplicate_hunks += 1;
                continue;
            }
            if !seen.insert((h.path.clone(), h.hunk_hash.clone())) {
                removed_duplicate_hunks += 1;
                continue;
            }
            let is_live = live_hashes_by_path
                .get(&h.path)
                .is_some_and(|set| set.contains(&h.hunk_hash));
            if !is_live {
                removed_stale_hunks += 1;
                continue;
            }
            if retained
                .iter()
                .any(|existing: &HunkOwnership| hunks_overlap(existing, &h))
            {
                removed_duplicate_hunks += 1;
                continue;
            }
            retained.push(h);
        }
        sort_owned_hunks(&mut retained);
        lane.owned_hunks = retained;

        let changed =
            removed_clean_files > 0 || removed_duplicate_hunks > 0 || removed_stale_hunks > 0;
        if changed {
            lane.updated_at_ms = now_ms();
            any_lane_changed = true;
        }
        report_by_lane.insert(
            name.clone(),
            LaneRepairEntry {
                lane: name.clone(),
                removed_stale_hunks,
                removed_duplicate_hunks,
                removed_clean_files,
                attributed_files: 0,
                attributed_hunks: 0,
                refs_restored: 0,
            },
        );
    }
    for name in restored_refs.keys() {
        report_by_lane
            .entry(name.clone())
            .or_insert_with(|| LaneRepairEntry {
                lane: name.clone(),
                removed_stale_hunks: 0,
                removed_duplicate_hunks: 0,
                removed_clean_files: 0,
                attributed_files: 0,
                attributed_hunks: 0,
                refs_restored: 0,
            })
            .refs_restored = 1;
    }

    let applied_after_prune: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let unassigned = compute_unassigned_changes(&applied_after_prune, &wt);
    let mut skipped_conflicts = Vec::new();

    for path in unassigned.files {
        let mut candidates: BTreeSet<String> = BTreeSet::new();
        for scope in &scopes {
            if lease_resource_matches_path(&scope.resource_id, &path) {
                candidates.insert(scope.lane.clone());
            }
        }
        if candidates.len() > 1 {
            skipped_conflicts.push(LaneConflictDetail {
                lane: candidates.iter().cloned().collect::<Vec<_>>().join(","),
                other_lane: None,
                path,
                base_start: 1,
                base_count: 0,
                reason: "ambiguous lease scopes match multiple lanes".into(),
            });
            continue;
        }
        let Some(owner) = candidates.into_iter().next() else {
            continue;
        };
        if target_lane.is_some_and(|t| t != owner) {
            continue;
        }
        let sibling_owns_hunk = lanes.values().any(|other| {
            other.name != owner
                && other.is_applied_in(&cur_wt)
                && other.owned_hunks.iter().any(|h| h.path == path)
        });
        if sibling_owns_hunk {
            skipped_conflicts.push(LaneConflictDetail {
                lane: owner,
                other_lane: None,
                path,
                base_start: 1,
                base_count: 0,
                reason: "sibling lane owns hunks on this file".into(),
            });
            continue;
        }
        if let Some(lane) = lanes.get_mut(&owner)
            && !lane.owned_files.contains(&path)
        {
            lane.owned_files.push(path);
            lane.owned_files.sort();
            lane.updated_at_ms = now_ms();
            any_lane_changed = true;
            if let Some(entry) = report_by_lane.get_mut(&owner) {
                entry.attributed_files += 1;
            }
        }
    }

    for hunk in unassigned.hunks {
        let mut candidates: BTreeSet<String> = BTreeSet::new();
        for scope in &scopes {
            if lease_resource_matches_path(&scope.resource_id, &hunk.path) {
                candidates.insert(scope.lane.clone());
            }
        }
        if candidates.len() > 1 {
            skipped_conflicts.push(LaneConflictDetail {
                lane: candidates.iter().cloned().collect::<Vec<_>>().join(","),
                other_lane: None,
                path: hunk.path.clone(),
                base_start: hunk.base_start,
                base_count: hunk.base_count,
                reason: "ambiguous lease scopes match multiple lanes".into(),
            });
            continue;
        }
        let Some(owner) = candidates.into_iter().next() else {
            continue;
        };
        if target_lane.is_some_and(|t| t != owner) {
            continue;
        }
        if let Err(err) = ensure_hunk_disjoint_from_siblings(&lanes, &owner, &cur_wt, &hunk) {
            skipped_conflicts.push(LaneConflictDetail {
                lane: owner,
                other_lane: None,
                path: hunk.path.clone(),
                base_start: hunk.base_start,
                base_count: hunk.base_count,
                reason: err.to_string(),
            });
            continue;
        }
        if let Some(lane) = lanes.get_mut(&owner) {
            let live_hashes: Option<BTreeSet<&str>> = live_hashes_by_path
                .get(&hunk.path)
                .map(|set| set.iter().map(String::as_str).collect());
            if upsert_owned_hunk(lane, hunk, live_hashes.as_ref()) {
                lane.updated_at_ms = now_ms();
                any_lane_changed = true;
                if let Some(entry) = report_by_lane.get_mut(&owner) {
                    entry.attributed_hunks += 1;
                }
            }
        }
    }

    let op_id = if any_lane_changed || !restored_refs.is_empty() {
        let (heads, mut view) = kstore.journal().current_view()?;
        for (name, head) in &restored_refs {
            view.refs.insert(
                crate::lanes::lane_ref_name(name),
                crate::journal::RefState::Resolved(head.to_hex()),
            );
        }
        for name in &target_names {
            if let Some(lane) = lanes.get(name) {
                save_lane(repo.common_dir(), lane)?;
            }
        }
        let post_lanes = load_lanes_map(repo.common_dir())?;
        let mut argv = vec!["arks".into(), "lane".into(), "repair".into()];
        if let Some(name) = target_lane {
            argv.push(name.into());
        }
        let op = kstore.journal().commit_op(
            heads,
            &view,
            actor,
            workspace_id,
            argv,
            format!(
                "repair virtual lane(s){}",
                target_lane.map(|n| format!(" `{n}`")).unwrap_or_default()
            ),
        )?;
        save_lane_op_snapshot(
            repo.common_dir(),
            &LaneOpSnapshot {
                op_id: op.op_id.clone(),
                pre_lanes,
                post_lanes,
                pre_wt_tree_oid: None,
                post_wt_tree_oid: None,
                pre_index_tree_oid: None,
                post_index_tree_oid: None,
            },
        )?;
        Some(op.op_id)
    } else {
        None
    };

    Ok(LaneRepairOutcome {
        repaired_lanes: report_by_lane.into_values().collect(),
        skipped_conflicts,
        op_id,
        restored_content: Vec::new(),
    })
}

fn collect_reachable_commit_oids(
    repo: &Repository,
    exclude_ref: Option<&str>,
) -> std::collections::HashSet<String> {
    use std::collections::{HashSet, VecDeque};
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    if let Ok(head_oid) = repo.head_oid()
        && visited.insert(head_oid.to_hex())
    {
        queue.push_back(head_oid);
    }
    if let Ok(branches) = repo.refs().list_refs("refs/heads/") {
        for (refname, oid) in branches {
            if exclude_ref == Some(refname.as_str()) {
                continue;
            }
            if visited.insert(oid.to_hex()) {
                queue.push_back(oid);
            }
        }
    }
    while let Some(oid) = queue.pop_front() {
        if let Ok(raw) = repo.get_object(&oid)
            && raw.kind == ObjectKind::Commit
            && let Ok(commit) = Commit::decode(&raw.payload)
        {
            for p in commit.parents {
                if visited.insert(p.to_hex()) {
                    queue.push_back(p);
                }
            }
        }
    }
    visited
}

/// Delete a single-directory virtual lane manifest and `refs/arks/lanes/<name>`.
///
/// Refuses without `force` when the lane has unintegrated commits or uncommitted pending
/// files/hunks, and records a reversible `K-Journal` op snapshot.
pub fn delete_lane_op(
    repo: &mut Repository,
    kstore: &KineticStore,
    _work_tree: &Path,
    lane_name: &str,
    force: bool,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneDeleteOutcome, KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _wt_lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane delete")?;
    let _lane_lock = acquire_lane_scoped_lock(repo.common_dir(), lane_name, "lane delete")?;
    let pre_lanes = load_lanes_map(repo.common_dir())?;
    let Some(target) = pre_lanes.get(lane_name).cloned() else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    if target.applied {
        ensure_lane_owned_by_worktree(&target, &cur_wt, "delete")?;
    }
    if target.apply_conflict.is_some() {
        return Err(KineticError::InvalidOp(format!(
            "cannot delete lane `{lane_name}` while its apply conflict is unfinished; abort it with `arks lane unapply {lane_name}` first"
        )));
    }

    let (heads, mut view) = kstore.journal().current_view()?;
    let has_pending = !target.owned_files.is_empty() || !target.owned_hunks.is_empty();
    let has_unintegrated_commits = if target.head_commit_oid == target.base_commit_oid {
        false
    } else {
        let bm_ref = target.bookmark.as_deref().map(|b| {
            if b.starts_with("refs/") {
                b.to_string()
            } else {
                format!("refs/heads/{b}")
            }
        });
        let reachable = collect_reachable_commit_oids(repo, bm_ref.as_deref());
        let mut integrated = reachable.contains(&target.head_commit_oid);
        if !integrated
            && let Ok(head_oid) = Oid::from_hex(&target.head_commit_oid)
            && let Ok(env) = kstore.get_or_synth_envelope(repo, &head_oid)
            && let Some(cands) = view.change_index.get(&env.change_uid.to_base32())
        {
            integrated = cands.iter().any(|hex| reachable.contains(hex));
        }
        if !integrated {
            // Also check reachable squash-integration envelopes referencing `target.head_commit_oid`
            // as an immediate predecessor.
            integrated = reachable.iter().any(|hex| {
                Oid::from_hex(hex)
                    .ok()
                    .and_then(|o| kstore.get_envelope(&o).ok().flatten())
                    .is_some_and(|env| {
                        env.predecessors
                            .iter()
                            .any(|e| e.old_commit_oid == target.head_commit_oid)
                    })
            });
        }
        !integrated
    };

    if !force && (has_pending || has_unintegrated_commits) {
        return Err(KineticError::InvalidOp(format!(
            "cannot delete lane `{lane_name}`: {}; integrate it first or pass `--force`",
            if has_pending && has_unintegrated_commits {
                "lane has pending edits and unintegrated commits"
            } else if has_pending {
                "lane still owns uncommitted edits"
            } else {
                "lane has unintegrated commits"
            }
        )));
    }

    let lref = crate::lanes::lane_ref_name(lane_name);
    let deleted_ref = if crate::lanes::cas_delete_ref_if_present(repo, &lref)? {
        view.refs.remove(&lref);
        Some(lref)
    } else {
        view.refs.remove(&lref);
        None
    };

    delete_lane_manifest(repo.common_dir(), lane_name)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let mut argv = vec![
        "arks".into(),
        "lane".into(),
        "delete".into(),
        lane_name.into(),
    ];
    if force {
        argv.push("--force".into());
    }
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        argv,
        format!("delete virtual lane `{lane_name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id.clone(),
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;

    Ok(LaneDeleteOutcome {
        name: lane_name.to_string(),
        deleted_ref,
        had_unintegrated_commits: has_unintegrated_commits,
        op_id: op.op_id,
    })
}
