//! A lane applied with conflicts against the checked-out `HEAD` (#982).
//!
//! `arks lane apply` records the conflict on the lane ([`LaneApplyConflict`]),
//! the index holds the recorded paths as unmerged entries, and the conflict is
//! finished by a merge commit `[HEAD, lane head]` (`arks lane commit`, or
//! `arks conflict resolve --lane`) or aborted by `arks lane unapply`.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.14.

use crate::absorb::{flatten_tree_with_mode, write_flat_tree};
use crate::atomic::now_ms;
use crate::conflict::ConflictManifest;
use crate::envelope::{Visibility, upsert_change_id_trailer};
use crate::error::KineticError;
use crate::index_beside::hold_index;
use crate::lanes::ops::ensure_lane_owned_by_worktree;
use crate::lanes::projection::{
    WorkingTreeState, commit_tree_oid, composite_committed_tree, composite_committed_tree_at,
    materialize_tree_to_work_tree_against, oid_kind_for, put_wt_entry_into_flat,
    scan_working_tree_with_converter, snapshot_composite_wt_tree, sync_index_to_tree,
};
use crate::lanes::store::{
    acquire_worktree_lock, load_lanes_map, save_lane, save_lane_op_snapshot, validate_lane_name,
};
use crate::lanes::{
    CheckinConvertFn, CommitSignFn, LaneApplyConflict, LaneApplyConflictPath, LaneCommitOutcome,
    LaneOpSnapshot, LaneRecord, worktree_id_for_repo,
};
use crate::store::{KineticCommitSpec, KineticStore};
use arks_object::{Commit, Signature, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Side taken for every recorded path by `arks conflict resolve --lane`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneConflictSide {
    /// The checked-out `HEAD` (`onto_commit_oid`).
    Ours,
    /// The lane head.
    Theirs,
}

/// The lane-only conflict of `lane` applied onto `onto`: lane base, `onto`
/// (ours) and lane head (theirs).
pub(crate) fn lane_only_conflict(
    repo: &mut Repository,
    onto: Oid,
    lane: &LaneRecord,
) -> Result<Option<ConflictManifest>, KineticError> {
    Ok(composite_committed_tree_at(repo, Some(onto), &[lane])?.1)
}

/// The record stored on a lane for `manifest` (already persisted as `manifest_id`).
pub(crate) fn conflict_record(
    manifest: &ConflictManifest,
    manifest_id: String,
    onto: &Oid,
    pending_tree_oid: Option<String>,
) -> LaneApplyConflict {
    LaneApplyConflict {
        manifest_id,
        onto_commit_oid: onto.to_hex(),
        pending_tree_oid,
        paths: manifest
            .paths
            .iter()
            .map(|p| LaneApplyConflictPath {
                path: p.path.clone(),
                kind: p.kind.clone(),
            })
            .collect(),
    }
}

/// Names of lanes applied in `cur_wt` that hold an unfinished apply conflict.
pub fn lanes_with_apply_conflict(
    lanes: &BTreeMap<String, LaneRecord>,
    cur_wt: &str,
) -> Vec<String> {
    lanes
        .values()
        .filter(|l| l.is_applied_in(cur_wt) && l.apply_conflict.is_some())
        .map(|l| l.name.clone())
        .collect()
}

/// Refusal for an operation that must not run while a lane applied in this
/// worktree has an unfinished apply conflict, as Git refuses to merge with
/// unmerged files. `None` when there is no such lane.
pub fn apply_conflict_refusal(repo: &Repository, verb: &str) -> Option<String> {
    let lanes = load_lanes_map(repo.common_dir()).ok()?;
    let cur_wt = worktree_id_for_repo(repo);
    let names = lanes_with_apply_conflict(&lanes, &cur_wt);
    let first = names.first()?;
    Some(format!(
        "lane conflict: cannot {verb} while lane `{first}` has an unfinished apply conflict; finish it with `arks lane commit {first} -m <msg>` (or `arks conflict resolve --lane {first} --ours|--theirs`), or abort it with `arks lane unapply {first}`"
    ))
}

/// Paths held unmerged in the index by lanes applied in this worktree with an
/// unfinished apply conflict; they are lane conflicts, not classic ones.
pub fn recorded_conflict_paths(repo: &Repository) -> BTreeSet<String> {
    let Ok(lanes) = load_lanes_map(repo.common_dir()) else {
        return BTreeSet::new();
    };
    let cur_wt = worktree_id_for_repo(repo);
    lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .filter_map(|l| l.apply_conflict.as_ref())
        .flat_map(|rec| rec.paths.iter().map(|p| p.path.clone()))
        .collect()
}

/// Unmerged index entries per path: `(stage, mode, oid)`.
pub(crate) type ConflictStages = BTreeMap<String, Vec<(u16, TreeMode, Oid)>>;

/// Unmerged index entries `(stage, mode, oid)` for every path recorded on a lane
/// applied in this worktree: stage 1 lane base, stage 2 `onto` (`HEAD`), stage 3
/// lane head; a side without the path has no stage.
pub(crate) fn recorded_conflict_stages(repo: &Repository) -> Result<ConflictStages, KineticError> {
    let mut out = BTreeMap::new();
    let Ok(lanes) = load_lanes_map(repo.common_dir()) else {
        return Ok(out);
    };
    let cur_wt = worktree_id_for_repo(repo);
    let oid_kind = oid_kind_for(repo);
    for lane in lanes.values() {
        let Some(rec) = lane.apply_conflict.as_ref() else {
            continue;
        };
        if !lane.is_applied_in(&cur_wt) {
            continue;
        }
        let sides = [
            (1u16, lane.base_commit_oid.as_str()),
            (2u16, rec.onto_commit_oid.as_str()),
            (3u16, lane.head_commit_oid.as_str()),
        ];
        let mut flats = Vec::with_capacity(3);
        for (stage, commit_hex) in sides {
            let tree = commit_tree_oid(repo, &Oid::from_hex(commit_hex)?)?;
            flats.push((stage, flatten_tree_with_mode(repo, oid_kind, tree)?));
        }
        for p in &rec.paths {
            let entries: Vec<(u16, TreeMode, Oid)> = flats
                .iter()
                .filter_map(|(stage, flat)| {
                    flat.get(&p.path).map(|(mode, oid)| (*stage, *mode, *oid))
                })
                .collect();
            out.insert(p.path.clone(), entries);
        }
    }
    Ok(out)
}

/// `true` when `bytes` still hold a conflict marker line (`<<<<<<<` or
/// `>>>>>>>` at the start of a line, followed by a space or the line end).
pub fn has_conflict_markers(bytes: &[u8]) -> bool {
    bytes.split(|b| *b == b'\n').any(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        [b"<<<<<<<".as_slice(), b">>>>>>>".as_slice()]
            .iter()
            .any(|m| line.starts_with(m) && matches!(line.get(7), None | Some(b' ')))
    })
}

/// Drop the recorded conflict of `lane_name` before `lane unapply`: the
/// recorded paths go back to what `lane apply` wrote (their hand edits are
/// dropped, as `git merge --abort`), their ownership is released, and the
/// record is cleared in `lanes`. Returns the work-tree snapshot taken before
/// and the cleared record.
pub(crate) fn abort_apply_conflict(
    repo: &mut Repository,
    work_tree: &Path,
    lanes: &mut BTreeMap<String, LaneRecord>,
    lane_name: &str,
    cur_wt: &str,
) -> Result<Option<(Oid, LaneApplyConflict)>, KineticError> {
    let Some(rec) = lanes.get(lane_name).and_then(|l| l.apply_conflict.clone()) else {
        return Ok(None);
    };
    let oid_kind = oid_kind_for(repo);
    let applied: Vec<&LaneRecord> = lanes.values().filter(|l| l.is_applied_in(cur_wt)).collect();
    let comp_tree = composite_committed_tree(repo, &applied)?;
    let comp_flat = flatten_tree_with_mode(repo, oid_kind, comp_tree)?;
    let wt = scan_working_tree_with_converter(repo, work_tree, &comp_flat, None)?;
    let extra_owned: BTreeSet<String> = applied
        .iter()
        .flat_map(|l| l.owned_files.iter().cloned())
        .collect();
    let pre_wt_tree = snapshot_composite_wt_tree(repo, &comp_flat, &wt, &extra_owned)?;
    let paths: BTreeSet<String> = rec.paths.iter().map(|p| p.path.clone()).collect();
    restore_paths(repo, work_tree, pre_wt_tree, &comp_flat, &paths)?;
    if let Some(lane) = lanes.get_mut(lane_name) {
        release_paths(lane, &paths);
        lane.apply_conflict = None;
    }
    Ok(Some((pre_wt_tree, rec)))
}

/// After an aborting `lane unapply`: the lane's unapplied snapshot takes back,
/// for the recorded paths, what it held before `lane apply` (its own earlier
/// uncommitted edits); hand edits made since are dropped. `snapshot` is the
/// snapshot unapply computed (`None` = no edits), `lane_head_tree` the lane head.
pub(crate) fn restore_pre_apply_snapshot(
    repo: &mut Repository,
    rec: &LaneApplyConflict,
    snapshot: Option<Oid>,
    lane_head_tree: Oid,
) -> Result<Option<Oid>, KineticError> {
    let oid_kind = oid_kind_for(repo);
    let base = snapshot.unwrap_or(lane_head_tree);
    let mut flat = flatten_tree_with_mode(repo, oid_kind, base)?;
    let source_tree = match rec.pending_tree_oid.as_deref() {
        Some(hex) => Oid::from_hex(hex)?,
        None => lane_head_tree,
    };
    let source = flatten_tree_with_mode(repo, oid_kind, source_tree)?;
    for p in &rec.paths {
        match source.get(&p.path) {
            Some(entry) => {
                flat.insert(p.path.clone(), *entry);
            }
            None => {
                flat.remove(&p.path);
            }
        }
    }
    let format = repo.object_format();
    let tree = write_flat_tree(repo, format, &flat)?;
    Ok((tree != lane_head_tree).then_some(tree))
}

/// The first path of `manifest` that is not held by a lane applied in
/// `cur_wt` with an unfinished apply conflict; those conflicts are expected in
/// the composite while the record exists.
pub(crate) fn unexpected_composite_conflict<'a>(
    manifest: &'a ConflictManifest,
    lanes: &BTreeMap<String, LaneRecord>,
    cur_wt: &str,
) -> Option<&'a str> {
    let recorded: BTreeSet<&str> = lanes
        .values()
        .filter(|l| l.is_applied_in(cur_wt))
        .filter_map(|l| l.apply_conflict.as_ref())
        .flat_map(|rec| rec.paths.iter().map(|p| p.path.as_str()))
        .collect();
    manifest
        .paths
        .iter()
        .map(|p| p.path.as_str())
        .find(|p| !recorded.contains(p))
}

/// Write `source`'s entry (or its absence) of every path in `paths` into the
/// work tree whose current snapshot is `wt_tree`.
fn restore_paths(
    repo: &mut Repository,
    work_tree: &Path,
    wt_tree: Oid,
    source: &BTreeMap<String, (TreeMode, Oid)>,
    paths: &BTreeSet<String>,
) -> Result<(), KineticError> {
    let oid_kind = oid_kind_for(repo);
    let mut flat = flatten_tree_with_mode(repo, oid_kind, wt_tree)?;
    for path in paths {
        match source.get(path) {
            Some(entry) => {
                flat.insert(path.clone(), *entry);
            }
            None => {
                flat.remove(path);
            }
        }
    }
    let format = repo.object_format();
    let target = write_flat_tree(repo, format, &flat)?;
    materialize_tree_to_work_tree_against(repo, work_tree, target, Some(wt_tree), paths)
}

fn release_paths(lane: &mut LaneRecord, paths: &BTreeSet<String>) {
    lane.owned_files.retain(|f| !paths.contains(f));
    lane.owned_hunks.retain(|h| !paths.contains(&h.path));
}

/// Tree of the merge that finishes `lane`'s conflict: the lane's committed
/// changes merged onto `onto`, with the recorded `paths` taken from the work
/// tree. Refuses while a recorded path still holds conflict markers.
fn resolution_tree(
    repo: &mut Repository,
    lane: &LaneRecord,
    onto: Oid,
    paths: &BTreeSet<String>,
    wt: &WorkingTreeState,
) -> Result<Oid, KineticError> {
    let marked: Vec<&str> = paths
        .iter()
        .filter(|p| {
            wt.wt_files
                .get(p.as_str())
                .is_some_and(|e| e.mode != TreeMode::Gitlink && has_conflict_markers(&e.bytes))
        })
        .map(String::as_str)
        .collect();
    if !marked.is_empty() {
        let name = &lane.name;
        return Err(KineticError::LaneConflict(format!(
            "lane `{name}` still has conflict markers in {}; resolve them, then run `arks lane commit {name} -m <msg>` again (or `arks conflict resolve --lane {name} --ours|--theirs`)",
            marked.join(", ")
        )));
    }
    let oid_kind = oid_kind_for(repo);
    let format = repo.object_format();
    let merged_tree = composite_committed_tree_at(repo, Some(onto), &[lane])?.0;
    let mut flat = flatten_tree_with_mode(repo, oid_kind, merged_tree)?;
    for path in paths {
        match wt.wt_files.get(path) {
            Some(entry) => put_wt_entry_into_flat(repo, format, &mut flat, path, entry)?,
            None => {
                flat.remove(path);
            }
        }
    }
    write_flat_tree(repo, format, &flat)
}

/// The tree `arks lane commit` would record to finish `lane_name`'s apply
/// conflict from the work tree as it is, and the recorded paths; for the
/// commit hooks. Refuses as the finish does (markers left, `HEAD` moved).
pub fn preview_apply_conflict_resolution(
    repo: &mut Repository,
    work_tree: &Path,
    lane_name: &str,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<(Oid, Vec<String>), KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let lanes = load_lanes_map(repo.common_dir())?;
    let Some(target) = lanes.get(lane_name) else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    let Some(rec) = target.apply_conflict.as_ref() else {
        return Err(KineticError::InvalidOp(format!(
            "lane `{lane_name}` has no unfinished apply conflict"
        )));
    };
    let onto = Oid::from_hex(&rec.onto_commit_oid)?;
    if repo.head_oid().ok() != Some(onto) {
        return Err(KineticError::LaneConflict(format!(
            "lane `{lane_name}` was applied with conflicts onto {} but `HEAD` moved since; run `arks lane unapply {lane_name}` and `arks lane apply {lane_name}` to apply it again on the current `HEAD`",
            &rec.onto_commit_oid[..8.min(rec.onto_commit_oid.len())]
        )));
    }
    let paths: BTreeSet<String> = rec.paths.iter().map(|p| p.path.clone()).collect();
    let oid_kind = oid_kind_for(repo);
    let applied: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let comp_tree = composite_committed_tree(repo, &applied)?;
    let comp_flat = flatten_tree_with_mode(repo, oid_kind, comp_tree)?;
    let wt = scan_working_tree_with_converter(repo, work_tree, &comp_flat, checkin_convert)?;
    let tree = resolution_tree(repo, target, onto, &paths, &wt)?;
    Ok((tree, paths.into_iter().collect()))
}

/// Finish the apply conflict of `lane_name` (§2.14 item 4): optionally write
/// `side` into every recorded path, refuse while markers remain, then commit
/// the resolution as a merge `[onto, lane head]` and re-base the lane on `onto`.
#[allow(clippy::too_many_arguments)]
pub fn finish_apply_conflict(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    message: &str,
    side: Option<LaneConflictSide>,
    author: Signature,
    committer: Signature,
    emit_change_id_trailer: bool,
    actor: &str,
    workspace_id: &str,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
    commit_sign: Option<&CommitSignFn<'_>>,
) -> Result<LaneCommitOutcome, KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let oid_kind = oid_kind_for(repo);
    let _wt_lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane commit")?;

    let mut lanes = load_lanes_map(repo.common_dir())?;
    let pre_lanes = lanes.clone();
    let Some(target) = lanes.get(lane_name).cloned() else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    ensure_lane_owned_by_worktree(&target, &cur_wt, "commit")?;
    if !target.applied {
        return Err(KineticError::InvalidOp(format!(
            "cannot commit unapplied lane `{lane_name}`"
        )));
    }
    let Some(rec) = target.apply_conflict.clone() else {
        return Err(KineticError::InvalidOp(format!(
            "lane `{lane_name}` has no unfinished apply conflict"
        )));
    };
    let onto = Oid::from_hex(&rec.onto_commit_oid)?;
    let head = repo.head_oid().ok();
    if head != Some(onto) {
        let now = head.map_or_else(|| "unborn".to_string(), |h| h.to_hex()[..8].to_string());
        return Err(KineticError::LaneConflict(format!(
            "lane `{lane_name}` was applied with conflicts onto {} but `HEAD` is now {now}; run `arks lane unapply {lane_name}` and `arks lane apply {lane_name}` to apply it again on the current `HEAD`",
            &rec.onto_commit_oid[..8.min(rec.onto_commit_oid.len())]
        )));
    }
    let paths: BTreeSet<String> = rec.paths.iter().map(|p| p.path.clone()).collect();

    let applied: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let old_comp_tree = composite_committed_tree(repo, &applied)?;
    let old_comp_flat = flatten_tree_with_mode(repo, oid_kind, old_comp_tree)?;
    let extra_owned: BTreeSet<String> = applied
        .iter()
        .flat_map(|l| l.owned_files.iter().cloned())
        .collect();
    let mut wt =
        scan_working_tree_with_converter(repo, work_tree, &old_comp_flat, checkin_convert)?;
    let pre_wt_tree = snapshot_composite_wt_tree(repo, &old_comp_flat, &wt, &extra_owned)?;
    kstore.pin_gc_tree(repo, &pre_wt_tree)?;

    let old_head = Oid::from_hex(&target.head_commit_oid)?;
    let _index = hold_index(repo)?;
    if let Some(side) = side {
        let source_commit = match side {
            LaneConflictSide::Ours => onto,
            LaneConflictSide::Theirs => old_head,
        };
        let source_tree = commit_tree_oid(repo, &source_commit)?;
        let source_flat = flatten_tree_with_mode(repo, oid_kind, source_tree)?;
        restore_paths(repo, work_tree, pre_wt_tree, &source_flat, &paths)?;
        wt = scan_working_tree_with_converter(repo, work_tree, &old_comp_flat, checkin_convert)?;
    }

    let commit_tree = resolution_tree(repo, &target, onto, &paths, &wt)?;

    let change_uid =
        crate::lanes::ops::lane_commit_change_uid(repo, kstore, &target, &old_head, false)?;
    let spec = KineticCommitSpec {
        tree_oid: commit_tree,
        parents: vec![onto, old_head],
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

    let mut updated = target.clone();
    updated.head_commit_oid = new_commit_oid.to_hex();
    updated.base_commit_oid = onto.to_hex();
    updated.base_landed = true;
    updated.apply_conflict = None;
    updated.unapplied_tree_oid = None;
    release_paths(&mut updated, &paths);
    updated.updated_at_ms = now_ms();
    lanes.insert(lane_name.to_string(), updated.clone());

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
    if let Some(ref bm) = updated.bookmark {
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

    save_lane(repo.common_dir(), &updated)?;
    let head_tree = commit_tree_oid(repo, &onto)?;
    let mut warnings = Vec::new();
    let synced_index = match sync_index_to_tree(repo, Some(work_tree), head_tree) {
        Ok(()) => Some(head_tree.to_hex()),
        Err(err) => {
            warnings.push(format!(
                "lane `{lane_name}` merge {} landed, but syncing `.git/index` failed: {err}",
                &new_commit_oid.to_hex()[..8]
            ));
            None
        }
    };

    let post_wt_tree = {
        let applied_after: Vec<&LaneRecord> = lanes
            .values()
            .filter(|l| l.is_applied_in(&cur_wt))
            .collect();
        let comp = composite_committed_tree(repo, &applied_after)?;
        let comp_flat = flatten_tree_with_mode(repo, oid_kind, comp)?;
        let wt_after =
            scan_working_tree_with_converter(repo, work_tree, &comp_flat, checkin_convert)?;
        snapshot_composite_wt_tree(repo, &comp_flat, &wt_after, &extra_owned)?
    };
    kstore.pin_gc_tree(repo, &post_wt_tree)?;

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
            "finish apply conflict of virtual lane `{lane_name}` -> {}",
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
            post_wt_tree_oid: Some(post_wt_tree.to_hex()),
            pre_index_tree_oid: Some(head_tree.to_hex()),
            post_index_tree_oid: synced_index,
        },
    )?;

    Ok(LaneCommitOutcome {
        lane: updated,
        commit_oid: new_commit_oid.to_hex(),
        tree_oid: commit_tree.to_hex(),
        change_uid: new_env.change_uid.to_base32(),
        op_id: op.op_id,
        refreshed_lanes: Vec::new(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::has_conflict_markers;

    #[test]
    fn markers_are_found_at_line_start_only() {
        assert!(has_conflict_markers(b"a\n<<<<<<< ours\nb\n"));
        assert!(has_conflict_markers(b"a\r\n>>>>>>> theirs\r\n"));
        assert!(has_conflict_markers(b"<<<<<<<\n"));
        assert!(!has_conflict_markers(b"a <<<<<<< b\n"));
        assert!(!has_conflict_markers(b"<<<<<<<<\n=======\n"));
        assert!(!has_conflict_markers(b"plain\n"));
    }
}
