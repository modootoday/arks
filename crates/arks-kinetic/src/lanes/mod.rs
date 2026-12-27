//! Kinetic Virtual Lanes (`arks lane`): single-directory multi-lane isolation,
//! hunk ownership, algebraic working-tree projection, and K-Journal reversibility.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §1, §2.
//! Clean-room pure Rust (`Apache-2.0 OR MIT`), `#![forbid(unsafe_code)]`,
//! zero `git`/`gh` spawns, zero CELIR.

pub mod anchor;
pub mod apply_conflict;
pub mod hook_restage;
pub mod hunk;
pub mod ops;
mod projection;
pub mod retire;
pub mod reverted;
pub mod stale;
pub mod store;

pub use projection::wait_for_index_lock;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Current on-disk schema version for `.git/arks/kinetic/lanes/<lane>.json`.
pub const LANE_SCHEMA_VERSION: u32 = 1;

/// Hidden Git ref prefix pinning virtual lane heads so `git gc --prune=now`
/// never collects lane commits before integration.
pub const LANE_REF_PREFIX: &str = "refs/arks/lanes/";

/// Return the canonical hidden ref (`refs/arks/lanes/<name>`) for a virtual lane.
pub fn lane_ref_name(lane_name: &str) -> String {
    format!("{LANE_REF_PREFIX}{lane_name}")
}

/// Line-level diff hunk ownership record inside a virtual lane manifest.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct HunkOwnership {
    pub path: String,
    pub base_start: usize,
    pub base_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub hunk_hash: String,
}

/// Alias for [`HunkOwnership`] representing a decomposed Myers diff hunk range.
pub type HunkRange = HunkOwnership;

/// Durable manifest persisted atomically at `.git/arks/kinetic/lanes/<lane>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneRecord {
    pub schema: u32,
    pub name: String,
    pub base_commit_oid: String,
    pub head_commit_oid: String,
    pub applied: bool,
    pub change_uid: String,
    #[serde(default)]
    pub owned_files: Vec<String>,
    #[serde(default)]
    pub owned_hunks: Vec<HunkOwnership>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unapplied_tree_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark: Option<String>,
    /// Owning worktree / workspace ID (`"default"` for main checkout, `"wt:<name>"` for linked
    /// worktrees, or `"<ws_id>"` for `arks ws` checkouts). `None` for legacy manifests created
    /// before `#801` (treated as `"default"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    /// `base_commit_oid` was advanced onto a commit observed in the checkout history
    /// (an integrated or fast-forwarded lane commit). Enables the checkout-behind guard.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub base_landed: bool,
    /// The lane was created on the checked-out `HEAD`. While it has no commits its
    /// base follows `HEAD` forward (#986). `false` for a lane created from another
    /// revision (`--from`) and for manifests written before this field existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub follows_checkout: bool,
    /// The lane was applied with conflicts against the checked-out `HEAD` and the
    /// conflict is not finished yet (#982); see [`apply_conflict`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_conflict: Option<LaneApplyConflict>,
    pub updated_at_ms: u64,
}

/// An unfinished conflict of `arks lane apply` (#982).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneApplyConflict {
    /// Lane-only `ConflictManifest`: lane base, `HEAD` (ours), lane head (theirs).
    pub manifest_id: String,
    /// The `HEAD` the lane was applied onto.
    pub onto_commit_oid: String,
    pub paths: Vec<LaneApplyConflictPath>,
    /// The lane's unapplied snapshot before the apply (its own uncommitted
    /// edits); an aborting `lane unapply` gives it back for the recorded paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_tree_oid: Option<String>,
}

/// One conflicted path of a [`LaneApplyConflict`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneApplyConflictPath {
    pub path: String,
    /// Conflict class as in the manifest (`content`, `modify/delete`, ...).
    pub kind: String,
}

/// Canonical worktree identifier derived from `repo.git_dir()` vs `repo.common_dir()`.
///
/// Matches `colocated::workspace_id_for_repo`: `"default"`, `"<ws_id>"`, or `"wt:<name>"`.
pub fn worktree_id_for_repo(repo: &arks_repo::Repository) -> String {
    if repo.git_dir() == repo.common_dir() {
        return "default".to_string();
    }
    match repo.git_dir().file_name().and_then(|n| n.to_str()) {
        Some(name) if !name.is_empty() => {
            if let Some(ws_id) = name.strip_prefix("arks-")
                && !ws_id.is_empty()
            {
                return ws_id.to_string();
            }
            format!("wt:{name}")
        }
        _ => "default".to_string(),
    }
}

pub(crate) fn cas_update_ref(
    repo: &mut arks_repo::Repository,
    refname: &str,
    target: &arks_oid::Oid,
) -> Result<(), crate::KineticError> {
    match repo.refs().read(refname) {
        Ok(cur) => repo.refs_mut().update_cas(refname, target, Some(&cur))?,
        Err(_) => repo.refs_mut().update_if_absent(refname, target)?,
    }
    Ok(())
}

pub(crate) fn cas_delete_ref_if_present(
    repo: &mut arks_repo::Repository,
    refname: &str,
) -> Result<bool, crate::KineticError> {
    if let Ok(cur) = repo.refs().read(refname) {
        repo.refs_mut().delete_cas(refname, Some(&cur))?;
        Ok(true)
    } else {
        Ok(false)
    }
}

impl LaneRecord {
    /// Effective owning worktree ID (`"default"` for legacy records without `worktree_id`).
    pub fn effective_worktree_id(&self) -> &str {
        self.worktree_id.as_deref().unwrap_or("default")
    }

    /// Return `true` iff this lane is currently applied in `worktree_id`.
    pub fn is_applied_in(&self, worktree_id: &str) -> bool {
        self.applied && self.effective_worktree_id() == worktree_id
    }
}

/// Structured conflict diagnostic emitted when lanes overlap on a file or hunk span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneConflictDetail {
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_lane: Option<String>,
    pub path: String,
    pub base_start: usize,
    pub base_count: usize,
    pub reason: String,
}

/// Per-lane status summary returned by [`lane_status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneStatusEntry {
    pub lane: LaneRecord,
    pub pending_files: usize,
    pub pending_hunks: usize,
    pub conflicts: Vec<LaneConflictDetail>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Set when the checkout `HEAD` already holds the lane's commits, as decided by
    /// [`lane_landed`] (the decision `arks lane retire` uses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<LaneLandedBy>,
    /// Owned new files that no longer exist in the working tree and are in no
    /// committed tree of the lane ([`stale`]); not counted in `pending_files`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vanished_files: Vec<String>,
    /// Paths whose committed lane content was put back to `HEAD` content by a stock
    /// Git command ([`reverted`]); `arks lane commit` refuses while any is listed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reverted_paths: Vec<String>,
}

/// Repository-wide gitlink OID transition `(old_oid -> new_oid)` for modified submodule paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitlinkChange {
    pub old_oid: String,
    pub new_oid: String,
}

/// Repository-wide virtual lane status report including unassigned working-tree changes.
/// One-line text naming the paths a lane cannot carry, or `None` when there are none.
///
/// Lane manifests store repo-relative paths that hold no backslash, colon or
/// control character (tab and newline included), so that a manifest written on
/// one host reads the same on every other. Such a file stays out of
/// `arks lane status` and `arks lane commit`; this says so instead of leaving
/// it out silently (#987).
pub fn unsupported_paths_message(paths: &[String]) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    let shown: Vec<String> = paths.iter().take(8).map(|p| format!("{p:?}")).collect();
    let more = if paths.len() > shown.len() {
        format!(", ... (+{} more)", paths.len() - shown.len())
    } else {
        String::new()
    };
    Some(format!(
        "{} path(s) cannot be carried by a lane and are left out (the name holds a tab, newline or other control character, a backslash or a colon): {}{more}; rename them, or commit them with `arks add` and `arks commit`",
        paths.len(),
        shown.join(", ")
    ))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneStatusReport {
    pub lanes: Vec<LaneStatusEntry>,
    pub unassigned_files: Vec<String>,
    pub unassigned_hunks: Vec<HunkOwnership>,
    pub conflicts: Vec<LaneConflictDetail>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gitlink_changes: BTreeMap<String, GitlinkChange>,
    /// Paths on disk that lanes cannot carry: neither owned nor unassigned (#987).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported_paths: Vec<String>,
}

/// Result of committing a single virtual lane independently onto its `head_commit_oid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneCommitOutcome {
    pub lane: LaneRecord,
    pub commit_oid: String,
    pub tree_oid: String,
    pub change_uid: String,
    pub op_id: String,
    pub refreshed_lanes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Per-lane repair summary reported by [`repair_lanes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneRepairEntry {
    pub lane: String,
    pub removed_stale_hunks: usize,
    pub removed_duplicate_hunks: usize,
    pub removed_clean_files: usize,
    pub attributed_files: usize,
    pub attributed_hunks: usize,
    /// `1` when a missing `refs/arks/lanes/<name>` was recreated at the lane head.
    #[serde(default)]
    pub refs_restored: usize,
}

/// Outcome of repairing virtual-lane hunk/file ownership from active leases and the working tree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneRepairOutcome {
    pub repaired_lanes: Vec<LaneRepairEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_conflicts: Vec<LaneConflictDetail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    /// Paths whose committed lane content `--restore-content` wrote back ([`reverted`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restored_content: Vec<String>,
}

/// Result of re-applying a previously unapplied lane onto the composite working tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneApplyOutcome {
    pub lane: LaneRecord,
    pub op_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_manifest_id: Option<String>,
    pub conflicted_paths: Vec<String>,
}

/// Result of snapshotting and unapplying a lane from the physical working tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneUnapplyOutcome {
    pub lane: LaneRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unapplied_tree_oid: Option<String>,
    pub op_id: String,
}

/// Single planned or applied hunk/file attribution produced by [`absorb_into_lanes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneAbsorbEntry {
    pub lane: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk: Option<HunkOwnership>,
    pub file_level: bool,
    pub reason: String,
}

/// Unattributed or ambiguous working-tree change reported by [`absorb_into_lanes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneAbsorbAmbiguity {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk: Option<HunkOwnership>,
    pub candidates: Vec<String>,
    pub reason: String,
}

/// Plan or executed outcome returned by [`absorb_into_lanes`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneAbsorbPlan {
    pub dry_run: bool,
    pub routed: Vec<LaneAbsorbEntry>,
    pub ambiguous: Vec<LaneAbsorbAmbiguity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
}

/// Scoped lease binding pairing a lane name with an `arks-lease` resource ID
/// (`path:<prefix>`, `symbol:<path>#<kind>:<name>`, or `change:<uid>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseLaneScope {
    pub lane: String,
    pub resource_id: String,
}

/// Outcome of [`auto_attribute_unassigned`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoAttributeOutcome {
    pub attributed_files: Vec<(String, String)>,
    pub attributed_hunks: Vec<(String, HunkOwnership)>,
    /// Files claimed purely via ambient `preferred_lane` (`ARKS_LANE`) outside any active lease scope.
    #[serde(default)]
    pub unleased_attributed_files: Vec<(String, String)>,
    /// Hunks claimed purely via ambient `preferred_lane` (`ARKS_LANE`) outside any active lease scope.
    #[serde(default)]
    pub unleased_attributed_hunks: Vec<(String, HunkOwnership)>,
    pub skipped_conflicts: Vec<LaneConflictDetail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
}

/// Pre/post virtual-lane snapshot bound to a `K-Journal` `op_id` for reversible undo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneOpSnapshot {
    pub op_id: String,
    pub pre_lanes: BTreeMap<String, LaneRecord>,
    pub post_lanes: BTreeMap<String, LaneRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_wt_tree_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_wt_tree_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_index_tree_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_index_tree_oid: Option<String>,
}

/// Outcome of rolling back virtual-lane operations via `K-Journal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneUndoOutcome {
    pub undo_op_id: String,
    pub restored_target_op_id: String,
    pub restored_lanes: Vec<String>,
}

/// Outcome of deleting a single-directory virtual lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneDeleteOutcome {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_ref: Option<String>,
    pub had_unintegrated_commits: bool,
    pub op_id: String,
}

/// Callback to normalize/filter working-tree regular file bytes on checkin (`.gitattributes`
/// EOL normalization, clean filters, `ident`, `working-tree-encoding`).
pub type CheckinConvertFn<'a> = dyn Fn(
        &arks_repo::Repository,
        &std::path::Path,
        &str,
        Option<&arks_oid::Oid>,
        &[u8],
    ) -> Result<Vec<u8>, crate::error::KineticError>
    + 'a;

/// Callback to sign a commit object when `commit.gpgsign` is enabled.
pub type CommitSignFn<'a> = dyn Fn(
        &arks_repo::Repository,
        &arks_object::Commit,
    ) -> Result<Option<String>, crate::error::KineticError>
    + 'a;

pub use anchor::{
    CheckoutBehindLane, RepointedLanes, lane_checkout_behind, lane_commit_hook_tree,
    reanchor_landed_lanes, reanchor_landed_lanes_locked, repoint_integrated_lanes,
};
pub use hook_restage::{HunkHashesByPath, adopt_hook_restaged_hunks, working_tree_hunk_hashes};
pub use hunk::{
    apply_hunks_to_bytes, compute_hunk_hash, decompose_file_hunks, hunk_to_zero_based,
    hunks_overlap, parse_hunk_spec, project_hunks_onto_base,
};
pub use ops::{
    absorb_into_lanes, apply_lane, assign_all_unassigned, assign_file, assign_file_with_converter,
    assign_file_with_options, assign_hunk, assign_hunk_spec, assign_hunk_spec_with_converter,
    auto_attribute_unassigned, auto_attribute_unassigned_with_converter, commit_lane,
    commit_lane_with_hooks, commit_lane_with_trailer, create_lane, delete_lane_op, lane_status,
    lane_status_with_converter, list_lanes_filtered, preview_lane_commit_tree,
    preview_lane_commit_tree_with_converter, repair_lanes, restore_lanes_and_refs_at_op,
    restore_projection_trees, takeover_lane_scope, unapply_lane, unassign, undo_lane_op,
};
pub use retire::{LaneLandedBy, LaneRetireOutcome, lane_landed, retire_lane_op};
pub use reverted::restore_reverted_lane_content;
pub use stale::lane_ref_missing;
pub use store::{
    LaneLockGuard, LaneLockScope, acquire_bookmarks_lock, acquire_lane_lock,
    acquire_lane_scoped_lock, acquire_ref_target_lock, acquire_scoped_lane_lock,
    acquire_workspace_lock, acquire_worktree_lock, active_lock_slugs, check_active_locks_env,
    cleanup_legacy_lane_lock, delete_lane, lane_locks_dir, lane_manifest_path, list_lanes,
    load_lane, load_lane_op_snapshot, save_lane, save_lane_op_snapshot,
    try_acquire_scoped_lane_lock, try_acquire_worktree_lock, validate_lane_name,
    validate_repo_rel_path,
};
