//! Clean-room `K-Flow` Absorb Engine: line-origin ancestry attribution across
//! mutable commit stacks with automatic non-blocking algebraic restacking.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.2.

use crate::atomic::now_ms;
use crate::conflict::{
    ConflictExpr, SameChangePolicy, compute_line_edits, merge_text_three_way,
    merge_trees_algebraic, split_lines_keep_eol,
};
use crate::envelope::{KineticEnvelope, MutationCause, MutationEdge};
use crate::error::KineticError;
use crate::resolvers::ResolverRegistry;
use crate::store::{KineticCommitSpec, KineticStore};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A single attributed hunk routed from working draft `@` into a mutable ancestor commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbsorbedHunk {
    pub path: String,
    pub target_commit_oid: String,
    pub target_change_uid: String,
    pub base_start_line: usize,
    pub base_end_line: usize,
    pub added_lines: usize,
}

/// A hunk that could not be unambiguously attributed to a single mutable stack commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnattributedHunk {
    pub path: String,
    pub base_start_line: usize,
    pub base_end_line: usize,
    pub reason: String,
}

/// Dry-run or applied plan produced by `plan_absorb` / `apply_absorb`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbsorbPlan {
    pub absorbed: Vec<AbsorbedHunk>,
    pub unattributed: Vec<UnattributedHunk>,
}

/// Outcome of applying an absorb plan and automatically restacking descendants.
#[derive(Debug, Clone)]
pub struct AbsorbOutcome {
    pub plan: AbsorbPlan,
    /// Mapping `(old_oid, new_oid, envelope)` in bottom-up stack order.
    pub rewritten: Vec<(Oid, Oid, KineticEnvelope)>,
    /// Final tip OID (the updated working draft `@` or top of stack).
    pub new_tip_oid: Oid,
}

#[derive(Debug, Clone)]
struct LineReplacement {
    /// Line range in the *pre-rebase target commit's* file to replace.
    target_start: usize,
    target_end: usize,
    replacement: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
enum PlannedEditKind {
    Line(LineReplacement),
    SetMode(TreeMode),
    ReplaceEntry { mode: TreeMode, bytes: Vec<u8> },
    DeleteFile,
}

#[derive(Debug, Clone)]
struct PlannedFileEdit {
    target_idx: usize,
    kind: PlannedEditKind,
}

/// Analyze edits between `base_parent` (`@-`) and `draft_tree` (`@`) across a linear
/// bottom-up stack `mutable_stack` (ordered oldest mutable commit -> newest mutable commit `@-`,
/// rooted atop immutable `immutable_base`).
pub fn plan_absorb(
    repo: &Repository,
    kstore: &KineticStore,
    immutable_base: Option<Oid>,
    mutable_stack: &[Oid],
    draft_tree: Oid,
) -> Result<AbsorbPlan, KineticError> {
    let (_, plan) =
        compute_absorb_internal(repo, kstore, immutable_base, mutable_stack, draft_tree)?;
    Ok(plan)
}

/// Execute `absorb`: fold unambiguous hunks from `draft_oid` into their owning mutable
/// ancestor commits, rewrite those commits preserving `ChangeUid`, and restack all
/// descendants non-modally via `K-Merge`.
#[allow(clippy::too_many_arguments)]
pub fn apply_absorb(
    repo: &mut Repository,
    kstore: &KineticStore,
    immutable_base: Option<Oid>,
    mutable_stack: &[Oid],
    draft_oid: Oid,
    actor: &str,
    policy: SameChangePolicy,
    resolvers: &ResolverRegistry,
    emit_trailer: bool,
) -> Result<AbsorbOutcome, KineticError> {
    let draft_raw = repo.get_object(&draft_oid)?;
    let draft_commit = Commit::decode(&draft_raw.payload)?;
    let (file_edits, plan) = compute_absorb_internal(
        repo,
        kstore,
        immutable_base,
        mutable_stack,
        draft_commit.tree,
    )?;

    if file_edits.is_empty() {
        return Ok(AbsorbOutcome {
            plan,
            rewritten: Vec::new(),
            new_tip_oid: draft_oid,
        });
    }

    // Group edits by target stack index, then by path.
    let mut by_commit: BTreeMap<usize, BTreeMap<String, Vec<PlannedFileEdit>>> = BTreeMap::new();
    for (path, edit) in file_edits {
        by_commit
            .entry(edit.target_idx)
            .or_default()
            .entry(path)
            .or_default()
            .push(edit);
    }

    let oid_kind = match repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let format = repo.object_format();

    let mut rewritten: Vec<(Oid, Oid, KineticEnvelope)> = Vec::new();
    let mut prev_old: Option<Oid> = immutable_base;
    let mut prev_new: Option<Oid> = immutable_base;

    for (idx, &old_oid) in mutable_stack.iter().enumerate() {
        let orig_commit = Commit::decode(&repo.get_object(&old_oid)?.payload)?;
        let orig_flat = if by_commit.contains_key(&idx) {
            Some(flatten_tree_with_mode(repo, oid_kind, orig_commit.tree)?)
        } else {
            None
        };

        let mut current_oid = old_oid;
        let mut current_env = kstore.get_or_synth_envelope(repo, &old_oid)?;

        // First, if predecessor was rewritten, restack this commit onto `prev_new`.
        if let (Some(po), Some(pn)) = (prev_old, prev_new) {
            if po != pn {
                let (rebased_oid, rebased_env, _) = kstore.rebase_commit_algebraic(
                    repo,
                    &old_oid,
                    &po,
                    &pn,
                    actor,
                    MutationCause::Restack,
                    policy,
                    resolvers,
                    emit_trailer,
                )?;
                current_oid = rebased_oid;
                current_env = rebased_env;
            }
        }

        // Next, if this commit owns absorbed hunks, patch its rebased tree via 3-way
        // merge against the pre-rebase original commit blob (avoiding stale line offsets).
        if let Some(path_edits) = by_commit.get(&idx) {
            let raw = repo.get_object(&current_oid)?;
            let commit = Commit::decode(&raw.payload)?;
            let mut flat = flatten_tree_with_mode(repo, oid_kind, commit.tree)?;

            for (path, edits) in path_edits {
                let mut delete_file = false;
                let mut replace_entry: Option<(TreeMode, Vec<u8>)> = None;
                let mut set_mode: Option<TreeMode> = None;
                let mut line_edits: Vec<LineReplacement> = Vec::new();

                for e in edits {
                    match &e.kind {
                        PlannedEditKind::DeleteFile => delete_file = true,
                        PlannedEditKind::ReplaceEntry { mode, bytes } => {
                            replace_entry = Some((*mode, bytes.clone()));
                        }
                        PlannedEditKind::SetMode(m) => set_mode = Some(*m),
                        PlannedEditKind::Line(lr) => line_edits.push(lr.clone()),
                    }
                }

                if delete_file {
                    flat.remove(path);
                    continue;
                }
                if let Some((mode, bytes)) = replace_entry {
                    let new_blob = repo
                        .store_mut()
                        .put(format, &RawObject::new(ObjectKind::Blob, bytes))?;
                    flat.insert(path.clone(), (mode, new_blob));
                    continue;
                }

                if let Some((cur_mode, cur_blob_oid)) = flat.get(path).copied() {
                    let effective_mode = set_mode.unwrap_or(cur_mode);
                    let final_blob_oid = if !line_edits.is_empty() {
                        let current_bytes = repo.get_object(&cur_blob_oid)?.payload;
                        let orig_bytes = orig_flat
                            .as_ref()
                            .and_then(|of| of.get(path))
                            .and_then(|&(_, oid)| repo.get_object(&oid).ok())
                            .map(|r| r.payload);
                        let patched = match orig_bytes {
                            Some(ref ob) if ob != &current_bytes => {
                                apply_line_replacements_rebased(ob, &current_bytes, &line_edits)
                            }
                            _ => apply_line_replacements(&current_bytes, &line_edits),
                        };
                        repo.store_mut()
                            .put(format, &RawObject::new(ObjectKind::Blob, patched))?
                    } else {
                        cur_blob_oid
                    };
                    flat.insert(path.clone(), (effective_mode, final_blob_oid));
                }
            }

            let patched_tree = write_flat_tree(repo, format, &flat)?;
            // Preserve pre-existing unresolved algebraic conflicts on non-absorbed paths
            // via `commit_tree_expr` instead of wiping `conflict_manifest` to `None`.
            let (final_tree, final_conflict_manifest) = if current_env.conflict_ref.is_some() {
                let current_expr = kstore.commit_tree_expr(repo, &current_oid)?;
                let merged_expr = ConflictExpr::merge(
                    &ConflictExpr::resolved(Some(commit.tree)),
                    &current_expr,
                    &ConflictExpr::resolved(Some(patched_tree)),
                );
                let outcome = merge_trees_algebraic(
                    repo.store_mut(),
                    format,
                    &merged_expr,
                    policy,
                    resolvers,
                )?;
                (outcome.git_tree_oid, outcome.conflict_manifest)
            } else {
                (patched_tree, None)
            };

            // Preserve secondary parents whenever `orig_commit` is a multi-parent merge commit.
            let new_parents = if commit.parents.len() > 1 {
                commit.parents
            } else if orig_commit.parents.len() > 1 {
                let mut parents = Vec::with_capacity(orig_commit.parents.len());
                if let Some(&first) = commit
                    .parents
                    .first()
                    .or_else(|| orig_commit.parents.first())
                {
                    parents.push(first);
                }
                for &secondary in &orig_commit.parents[1..] {
                    if !parents.contains(&secondary) {
                        parents.push(secondary);
                    }
                }
                parents
            } else {
                commit.parents
            };

            let mut preds = current_env.predecessors.clone();
            preds.push(MutationEdge {
                old_commit_oid: current_oid.to_hex(),
                cause: MutationCause::Amend,
                timestamp_ms: now_ms(),
                actor: actor.to_string(),
            });

            let (amended_oid, amended_env) = kstore.create_kinetic_commit(
                repo,
                KineticCommitSpec {
                    tree_oid: final_tree,
                    parents: new_parents,
                    author: commit.author,
                    committer: commit.committer,
                    message: commit.message,
                    change_uid: current_env.change_uid,
                    predecessors: preds,
                    conflict_manifest: final_conflict_manifest,
                    provenance: current_env.provenance,
                    visibility: current_env.visibility,
                    emit_change_id_trailer: emit_trailer,
                },
            )?;
            kstore.pin_gc_keep_ref(repo, &current_oid)?;
            kstore.pin_gc_keep_ref(repo, &amended_oid)?;
            current_oid = amended_oid;
            current_env = amended_env;
        }

        if current_oid != old_oid {
            rewritten.push((old_oid, current_oid, current_env));
        }
        prev_old = Some(old_oid);
        prev_new = Some(current_oid);
    }

    // Finally rebase the draft commit `@` itself atop the new top of stack!
    // Thanks to algebraic cancellation (`SameChangePolicy::Accept`), all absorbed hunks
    // cancel out cleanly from `@` leaving only unattributed edits (or an empty clean draft)!
    let new_tip_oid = if let (Some(po), Some(pn)) = (prev_old, prev_new) {
        if po != pn {
            let (new_draft_oid, new_draft_env, _) = kstore.rebase_commit_algebraic(
                repo,
                &draft_oid,
                &po,
                &pn,
                actor,
                MutationCause::Restack,
                policy,
                resolvers,
                emit_trailer,
            )?;
            rewritten.push((draft_oid, new_draft_oid, new_draft_env));
            new_draft_oid
        } else {
            draft_oid
        }
    } else {
        draft_oid
    };

    Ok(AbsorbOutcome {
        plan,
        rewritten,
        new_tip_oid,
    })
}

fn compute_absorb_internal(
    repo: &Repository,
    kstore: &KineticStore,
    immutable_base: Option<Oid>,
    mutable_stack: &[Oid],
    draft_tree: Oid,
) -> Result<(Vec<(String, PlannedFileEdit)>, AbsorbPlan), KineticError> {
    if mutable_stack.is_empty() {
        return Ok((Vec::new(), AbsorbPlan::default()));
    }
    let oid_kind = match repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };

    let Some(&top_oid) = mutable_stack.last() else {
        return Ok((Vec::new(), AbsorbPlan::default()));
    };
    let top_commit = Commit::decode(&repo.get_object(&top_oid)?.payload)?;
    let top_files = flatten_tree_with_mode(repo, oid_kind, top_commit.tree)?;
    let draft_files = flatten_tree_with_mode(repo, oid_kind, draft_tree)?;

    let mut stack_trees: Vec<BTreeMap<String, (TreeMode, Oid)>> =
        Vec::with_capacity(mutable_stack.len());
    let mut stack_uids: Vec<String> = Vec::with_capacity(mutable_stack.len());
    let mut stack_is_merge: Vec<bool> = Vec::with_capacity(mutable_stack.len());
    let mut stack_conflicted_paths: Vec<HashSet<String>> = Vec::with_capacity(mutable_stack.len());
    for &oid in mutable_stack {
        let c = Commit::decode(&repo.get_object(&oid)?.payload)?;
        stack_is_merge.push(c.parents.len() > 1);
        stack_trees.push(flatten_tree_with_mode(repo, oid_kind, c.tree)?);
        let explicit_env = kstore.get_envelope(&oid)?;
        let mut conflicted_paths = HashSet::new();
        if let Some(cid) = explicit_env
            .as_ref()
            .and_then(|e| e.conflict_ref.as_deref())
        {
            let manifest = kstore.get_conflict_manifest(cid)?;
            for pc in manifest.paths {
                conflicted_paths.insert(pc.path);
            }
        }
        stack_conflicted_paths.push(conflicted_paths);
        let env = match explicit_env {
            Some(e) => e,
            None => kstore.get_or_synth_envelope(repo, &oid)?,
        };
        stack_uids.push(env.change_uid.to_base32());
    }
    let base_files = match immutable_base {
        Some(bo) => {
            let c = Commit::decode(&repo.get_object(&bo)?.payload)?;
            flatten_tree_with_mode(repo, oid_kind, c.tree)?
        }
        None => BTreeMap::new(),
    };

    let mut planned: Vec<(String, PlannedFileEdit)> = Vec::new();
    let mut plan = AbsorbPlan::default();

    // 1. Detect deleted files (present in `top_files`, absent in `draft_files`).
    for (path, &(top_mode, top_blob_oid)) in &top_files {
        if draft_files.contains_key(path) || top_mode == TreeMode::Gitlink {
            continue;
        }
        if base_files.contains_key(path) {
            plan.unattributed.push(UnattributedHunk {
                path: path.clone(),
                base_start_line: 0,
                base_end_line: 0,
                reason: "deleted file originates in immutable trunk/base".into(),
            });
            continue;
        }
        let touchers = entry_touching_commits(path, &base_files, &stack_trees);
        if touchers.len() == 1 {
            let target_idx = touchers[0];
            if let Some(reason) = check_target_blocked_reason(
                target_idx,
                &[path.as_str()],
                &stack_is_merge,
                &stack_conflicted_paths,
            ) {
                plan.unattributed.push(UnattributedHunk {
                    path: path.clone(),
                    base_start_line: 0,
                    base_end_line: 0,
                    reason: reason.into(),
                });
                continue;
            }
            let line_count = if matches!(top_mode, TreeMode::File | TreeMode::Executable) {
                repo.get_object(&top_blob_oid)
                    .ok()
                    .map(|r| split_lines_keep_eol(&r.payload).len())
                    .unwrap_or(0)
            } else {
                1
            };
            plan.absorbed.push(AbsorbedHunk {
                path: path.clone(),
                target_commit_oid: mutable_stack[target_idx].to_hex(),
                target_change_uid: stack_uids[target_idx].clone(),
                base_start_line: 0,
                base_end_line: line_count,
                added_lines: 0,
            });
            planned.push((
                path.clone(),
                PlannedFileEdit {
                    target_idx,
                    kind: PlannedEditKind::DeleteFile,
                },
            ));
        } else {
            plan.unattributed.push(UnattributedHunk {
                path: path.clone(),
                base_start_line: 0,
                base_end_line: 0,
                reason: format!(
                    "deleted file was modified by {} mutable commits",
                    touchers.len()
                ),
            });
        }
    }

    // 2. Inspect modified files, mode changes, and symlink updates in `draft_files`.
    for (path, &(draft_mode, draft_blob_oid)) in &draft_files {
        if draft_mode == TreeMode::Gitlink {
            continue;
        }
        let Some(&(top_mode, top_blob_oid)) = top_files.get(path) else {
            plan.unattributed.push(UnattributedHunk {
                path: path.clone(),
                base_start_line: 0,
                base_end_line: 0,
                reason: "new file has no mutable ancestor line origin".into(),
            });
            continue;
        };
        if top_mode == TreeMode::Gitlink {
            continue;
        }
        if top_mode == draft_mode && top_blob_oid == draft_blob_oid {
            continue;
        }

        // Symlink creation/target update or file<->symlink type transition.
        if draft_mode == TreeMode::Symlink || top_mode == TreeMode::Symlink {
            let touchers = entry_touching_commits(path, &base_files, &stack_trees);
            let Some(&target_idx) = touchers.last() else {
                plan.unattributed.push(UnattributedHunk {
                    path: path.clone(),
                    base_start_line: 0,
                    base_end_line: 1,
                    reason: "symlink originates in immutable trunk/base".into(),
                });
                continue;
            };
            if let Some(reason) = check_target_blocked_reason(
                target_idx,
                &[path.as_str()],
                &stack_is_merge,
                &stack_conflicted_paths,
            ) {
                plan.unattributed.push(UnattributedHunk {
                    path: path.clone(),
                    base_start_line: 0,
                    base_end_line: 1,
                    reason: reason.into(),
                });
                continue;
            }
            let draft_bytes = repo.get_object(&draft_blob_oid)?.payload;
            plan.absorbed.push(AbsorbedHunk {
                path: path.clone(),
                target_commit_oid: mutable_stack[target_idx].to_hex(),
                target_change_uid: stack_uids[target_idx].clone(),
                base_start_line: 0,
                base_end_line: 1,
                added_lines: 1,
            });
            planned.push((
                path.clone(),
                PlannedFileEdit {
                    target_idx,
                    kind: PlannedEditKind::ReplaceEntry {
                        mode: draft_mode,
                        bytes: draft_bytes,
                    },
                },
            ));
            continue;
        }

        // Regular file mode change (`100644` <-> `100755`).
        if top_mode != draft_mode {
            match mode_owning_commit(path, &base_files, &stack_trees) {
                Some(target_idx) => {
                    if let Some(reason) = check_target_blocked_reason(
                        target_idx,
                        &[path.as_str()],
                        &stack_is_merge,
                        &stack_conflicted_paths,
                    ) {
                        plan.unattributed.push(UnattributedHunk {
                            path: path.clone(),
                            base_start_line: 0,
                            base_end_line: 0,
                            reason: reason.into(),
                        });
                    } else {
                        plan.absorbed.push(AbsorbedHunk {
                            path: path.clone(),
                            target_commit_oid: mutable_stack[target_idx].to_hex(),
                            target_change_uid: stack_uids[target_idx].clone(),
                            base_start_line: 0,
                            base_end_line: 0,
                            added_lines: 0,
                        });
                        planned.push((
                            path.clone(),
                            PlannedFileEdit {
                                target_idx,
                                kind: PlannedEditKind::SetMode(draft_mode),
                            },
                        ));
                    }
                }
                None => {
                    plan.unattributed.push(UnattributedHunk {
                        path: path.clone(),
                        base_start_line: 0,
                        base_end_line: 0,
                        reason: "file mode originates in immutable trunk/base".into(),
                    });
                }
            }
        }

        if top_blob_oid == draft_blob_oid {
            continue;
        }

        let top_bytes = repo.get_object(&top_blob_oid)?.payload;
        let draft_bytes = repo.get_object(&draft_blob_oid)?.payload;
        if top_bytes.contains(&0) || draft_bytes.contains(&0) {
            plan.unattributed.push(UnattributedHunk {
                path: path.clone(),
                base_start_line: 0,
                base_end_line: 0,
                reason: "binary file cannot be line-attributed".into(),
            });
            continue;
        }

        // Trace path lineage across renames in `mutable_stack` and build per-line provenance:
        // Each line at the top commit maps to `Option<(stack_idx, line_idx_in_stack_commit)>`.
        let lineage = resolve_path_lineage(repo, path, &base_files, &stack_trees)?;
        let provenance = build_line_provenance(repo, &lineage, &base_files, &stack_trees)?;

        let top_lines = split_lines_keep_eol(&top_bytes);
        let draft_lines = split_lines_keep_eol(&draft_bytes);
        let edits = compute_line_edits(&top_lines, &draft_lines);

        for edit in edits {
            // Determine owning mutable commit(s) for lines covered by this edit.
            let mut owners: HashSet<usize> = HashSet::new();
            let mut any_immutable = false;
            let mut target_lines: Vec<usize> = Vec::new();

            if edit.base_start < edit.base_end {
                for slot in provenance.iter().take(edit.base_end).skip(edit.base_start) {
                    match *slot {
                        Some((sidx, orig_line)) => {
                            owners.insert(sidx);
                            target_lines.push(orig_line);
                        }
                        None => {
                            any_immutable = true;
                        }
                    }
                }
            } else {
                // Pure insertion at `edit.base_start`: anchor on adjacent line (preferring preceding line).
                let anchor = if edit.base_start > 0 {
                    provenance.get(edit.base_start - 1).copied().flatten()
                } else {
                    provenance.first().copied().flatten()
                };
                match anchor {
                    Some((sidx, orig_line)) => {
                        owners.insert(sidx);
                        let insert_at = if edit.base_start > 0 {
                            orig_line + 1
                        } else {
                            orig_line
                        };
                        target_lines.push(insert_at);
                    }
                    None => {
                        any_immutable = true;
                    }
                }
            }

            if any_immutable || owners.len() != 1 {
                let reason = if any_immutable {
                    "touched line originates in immutable trunk/base".to_string()
                } else {
                    format!("hunk spans {} different mutable commits", owners.len())
                };
                plan.unattributed.push(UnattributedHunk {
                    path: path.clone(),
                    base_start_line: edit.base_start,
                    base_end_line: edit.base_end,
                    reason,
                });
                continue;
            }

            let Some(&target_idx) = owners.iter().next() else {
                continue;
            };
            let target_path = lineage
                .stack_paths
                .get(target_idx)
                .and_then(Option::as_deref)
                .unwrap_or(path.as_str());
            if let Some(reason) = check_target_blocked_reason(
                target_idx,
                &[path.as_str(), target_path],
                &stack_is_merge,
                &stack_conflicted_paths,
            ) {
                plan.unattributed.push(UnattributedHunk {
                    path: path.clone(),
                    base_start_line: edit.base_start,
                    base_end_line: edit.base_end,
                    reason: reason.into(),
                });
                continue;
            }

            let (target_start, target_end) = if edit.base_start < edit.base_end {
                let min_l = target_lines.iter().copied().min().unwrap_or(0);
                let max_l = target_lines.iter().copied().max().unwrap_or(0);
                // Ensure contiguous, strictly ordered mapping in target commit
                // (no interleaved or deleted lines from later commits).
                if target_lines.is_empty()
                    || max_l.saturating_sub(min_l) + 1 != edit.base_end - edit.base_start
                    || !target_lines.windows(2).all(|w| w[1] == w[0] + 1)
                {
                    plan.unattributed.push(UnattributedHunk {
                        path: path.clone(),
                        base_start_line: edit.base_start,
                        base_end_line: edit.base_end,
                        reason: "lines are non-contiguous in target ancestor commit".into(),
                    });
                    continue;
                }
                (min_l, max_l + 1)
            } else {
                let pos = target_lines.first().copied().unwrap_or(0);
                (pos, pos)
            };

            let replacement: Vec<Vec<u8>> = draft_lines[edit.side_start..edit.side_end]
                .iter()
                .map(|l| l.to_vec())
                .collect();
            let hunk_meta = AbsorbedHunk {
                path: path.clone(),
                target_commit_oid: mutable_stack[target_idx].to_hex(),
                target_change_uid: stack_uids[target_idx].clone(),
                base_start_line: edit.base_start,
                base_end_line: edit.base_end,
                added_lines: replacement.len(),
            };
            plan.absorbed.push(hunk_meta);
            planned.push((
                target_path.to_string(),
                PlannedFileEdit {
                    target_idx,
                    kind: PlannedEditKind::Line(LineReplacement {
                        target_start,
                        target_end,
                        replacement,
                    }),
                },
            ));
        }
    }

    Ok((planned, plan))
}

fn is_path_conflicted(conflicted: &HashSet<String>, path: &str) -> bool {
    if conflicted.contains(path) {
        return true;
    }
    for cpath in conflicted {
        if path.starts_with(cpath.as_str()) && path.as_bytes().get(cpath.len()) == Some(&b'/') {
            return true;
        }
        if cpath.starts_with(path) && cpath.as_bytes().get(path.len()) == Some(&b'/') {
            return true;
        }
    }
    false
}

fn check_target_blocked_reason(
    target_idx: usize,
    paths: &[&str],
    stack_is_merge: &[bool],
    stack_conflicted_paths: &[HashSet<String>],
) -> Option<&'static str> {
    if let Some(conflicted) = stack_conflicted_paths.get(target_idx)
        && paths.iter().any(|p| is_path_conflicted(conflicted, p))
    {
        return Some("target commit has unresolved conflict on this path");
    }
    if stack_is_merge.get(target_idx).copied().unwrap_or(false) {
        return Some("target commit is a multi-parent merge commit");
    }
    None
}

fn is_regular_file(mode: TreeMode) -> bool {
    matches!(mode, TreeMode::File | TreeMode::Executable)
}

#[derive(Debug, Clone)]
struct PathLineage {
    base_path: Option<String>,
    /// Path of the tracked file at each commit in `stack_trees`, or `None` before creation.
    stack_paths: Vec<Option<String>>,
}

/// Trace `top_path` backward through `stack_trees` (and into `base_files`), following
/// deterministic renames (exact blob OID match or `>= 50%` line overlap on deleted/added files).
fn resolve_path_lineage(
    repo: &Repository,
    top_path: &str,
    base_files: &BTreeMap<String, (TreeMode, Oid)>,
    stack_trees: &[BTreeMap<String, (TreeMode, Oid)>],
) -> Result<PathLineage, KineticError> {
    let n = stack_trees.len();
    let mut stack_paths: Vec<Option<String>> = vec![None; n];
    if n == 0 {
        return Ok(PathLineage {
            base_path: base_files
                .contains_key(top_path)
                .then(|| top_path.to_string()),
            stack_paths,
        });
    }

    let mut cur_path: Option<String> = stack_trees[n - 1]
        .contains_key(top_path)
        .then(|| top_path.to_string());
    stack_paths[n - 1] = cur_path.clone();

    for sidx in (0..n).rev() {
        let Some(ref active_path) = cur_path else {
            break;
        };
        let prev_tree = if sidx == 0 {
            base_files
        } else {
            &stack_trees[sidx - 1]
        };
        let cur_tree = &stack_trees[sidx];

        let prev_path = if prev_tree.contains_key(active_path) {
            Some(active_path.clone())
        } else {
            detect_rename_source(repo, prev_tree, cur_tree, active_path)?
        };

        if sidx > 0 {
            stack_paths[sidx - 1] = prev_path.clone();
            cur_path = prev_path;
        } else {
            return Ok(PathLineage {
                base_path: prev_path,
                stack_paths,
            });
        }
    }

    Ok(PathLineage {
        base_path: None,
        stack_paths,
    })
}

/// Detect whether `added_path` (present in `cur_tree`, absent in `prev_tree`) was renamed
/// from a deleted regular file in `prev_tree`:
/// 1. Deterministic 1:1 exact blob OID pairing (lexicographic order).
/// 2. Deterministic `>= 50%` normalized line-overlap pairing on remaining non-binary files.
fn detect_rename_source(
    repo: &Repository,
    prev_tree: &BTreeMap<String, (TreeMode, Oid)>,
    cur_tree: &BTreeMap<String, (TreeMode, Oid)>,
    added_path: &str,
) -> Result<Option<String>, KineticError> {
    let Some(&(added_mode, _)) = cur_tree.get(added_path) else {
        return Ok(None);
    };
    if !is_regular_file(added_mode) {
        return Ok(None);
    }

    let deleted: Vec<(&str, Oid)> = prev_tree
        .iter()
        .filter(|(p, (m, _))| is_regular_file(*m) && !cur_tree.contains_key(*p))
        .map(|(p, (_, oid))| (p.as_str(), *oid))
        .collect();
    if deleted.is_empty() {
        return Ok(None);
    }

    let added: Vec<(&str, Oid)> = cur_tree
        .iter()
        .filter(|(p, (m, _))| is_regular_file(*m) && !prev_tree.contains_key(*p))
        .map(|(p, (_, oid))| (p.as_str(), *oid))
        .collect();

    // Phase 1: deterministic 1:1 exact blob OID matching in lexicographic order.
    let mut used_deleted = vec![false; deleted.len()];
    let mut used_added = vec![false; added.len()];
    for (ai, &(a_path, a_oid)) in added.iter().enumerate() {
        if let Some(di) = deleted
            .iter()
            .enumerate()
            .position(|(di, &(_, d_oid))| !used_deleted[di] && d_oid == a_oid)
        {
            used_deleted[di] = true;
            used_added[ai] = true;
            if a_path == added_path {
                return Ok(Some(deleted[di].0.to_string()));
            }
        }
    }

    let rem_deleted: Vec<(&str, Oid)> = deleted
        .into_iter()
        .enumerate()
        .filter_map(|(i, item)| (!used_deleted[i]).then_some(item))
        .collect();
    let rem_added: Vec<(&str, Oid)> = added
        .into_iter()
        .enumerate()
        .filter_map(|(i, item)| (!used_added[i]).then_some(item))
        .collect();

    if rem_deleted.is_empty() || !rem_added.iter().any(|(p, _)| *p == added_path) {
        return Ok(None);
    }

    // Phase 2: deterministic >= 50% normalized line-overlap scoring on non-binary files.
    const MAX_SIMILARITY_CANDIDATES: usize = 128;
    if rem_deleted.len() > MAX_SIMILARITY_CANDIDATES || rem_added.len() > MAX_SIMILARITY_CANDIDATES
    {
        return Ok(None);
    }

    let mut del_blobs: Vec<Option<Vec<u8>>> = Vec::with_capacity(rem_deleted.len());
    for &(_, oid) in &rem_deleted {
        let bytes = repo.get_object(&oid)?.payload;
        if bytes.contains(&0) {
            del_blobs.push(None);
        } else {
            del_blobs.push(Some(bytes));
        }
    }
    let mut add_blobs: Vec<Option<Vec<u8>>> = Vec::with_capacity(rem_added.len());
    for &(_, oid) in &rem_added {
        let bytes = repo.get_object(&oid)?.payload;
        if bytes.contains(&0) {
            add_blobs.push(None);
        } else {
            add_blobs.push(Some(bytes));
        }
    }

    let mut scored_pairs: Vec<(usize, usize, usize)> = Vec::new();
    for (di, d_opt) in del_blobs.iter().enumerate() {
        let Some(d_bytes) = d_opt.as_deref() else {
            continue;
        };
        for (ai, a_opt) in add_blobs.iter().enumerate() {
            let Some(a_bytes) = a_opt.as_deref() else {
                continue;
            };
            if let Some(score_bps) = line_overlap_score_bps(d_bytes, a_bytes) {
                scored_pairs.push((score_bps, di, ai));
            }
        }
    }
    scored_pairs.sort_by(|&(s1, d1, a1), &(s2, d2, a2)| {
        s2.cmp(&s1)
            .then_with(|| rem_deleted[d1].0.cmp(rem_deleted[d2].0))
            .then_with(|| rem_added[a1].0.cmp(rem_added[a2].0))
    });

    let mut paired_del = vec![false; rem_deleted.len()];
    let mut paired_add = vec![false; rem_added.len()];
    for (_, di, ai) in scored_pairs {
        if paired_del[di] || paired_add[ai] {
            continue;
        }
        paired_del[di] = true;
        paired_add[ai] = true;
        if rem_added[ai].0 == added_path {
            return Ok(Some(rem_deleted[di].0.to_string()));
        }
    }

    Ok(None)
}

/// Deterministic line-overlap similarity in basis points (`0..=10_000`), returning
/// `Some(score)` iff `shared * 2 >= max(lines_a, lines_b)` (`>= 50%` overlap).
fn line_overlap_score_bps(a_bytes: &[u8], b_bytes: &[u8]) -> Option<usize> {
    let a_lines = split_lines_keep_eol(a_bytes);
    let b_lines = split_lines_keep_eol(b_bytes);
    let denom = a_lines.len().max(b_lines.len());
    if denom == 0 {
        return None;
    }
    let mut counts: HashMap<&[u8], usize> = HashMap::with_capacity(a_lines.len());
    for line in a_lines {
        *counts.entry(strip_line_eol(line)).or_insert(0) += 1;
    }
    let mut shared = 0usize;
    for line in b_lines {
        if let Some(count) = counts.get_mut(strip_line_eol(line))
            && *count > 0
        {
            *count -= 1;
            shared += 1;
        }
    }
    if shared.saturating_mul(2) >= denom {
        Some(shared.saturating_mul(10_000) / denom)
    } else {
        None
    }
}

fn strip_line_eol(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Return all mutable stack indices that introduced or altered `(mode, oid)` for `path`.
fn entry_touching_commits(
    path: &str,
    base_files: &BTreeMap<String, (TreeMode, Oid)>,
    stack_trees: &[BTreeMap<String, (TreeMode, Oid)>],
) -> Vec<usize> {
    let mut prev = base_files.get(path).copied();
    let mut touchers = Vec::new();
    for (sidx, tree) in stack_trees.iter().enumerate() {
        let cur = tree.get(path).copied();
        if cur != prev {
            touchers.push(sidx);
            prev = cur;
        }
    }
    touchers
}

/// Return the last mutable stack index that created `path` or modified its mode, or `None`
/// if `path`'s mode came untouched from `base_files`.
fn mode_owning_commit(
    path: &str,
    base_files: &BTreeMap<String, (TreeMode, Oid)>,
    stack_trees: &[BTreeMap<String, (TreeMode, Oid)>],
) -> Option<usize> {
    let mut prev_mode = base_files.get(path).map(|(m, _)| *m);
    let mut owner = None;
    for (sidx, tree) in stack_trees.iter().enumerate() {
        let cur_mode = tree.get(path).map(|(m, _)| *m);
        if cur_mode != prev_mode {
            owner = Some(sidx);
            prev_mode = cur_mode;
        }
    }
    owner
}

/// Walk forward from `immutable_base` through `stack_trees` (following `lineage` across
/// renames) computing for each line in the top commit which `(stack_idx, line_idx_in_that_commit)`
/// introduced/modified it.
fn build_line_provenance(
    repo: &Repository,
    lineage: &PathLineage,
    base_files: &BTreeMap<String, (TreeMode, Oid)>,
    stack_trees: &[BTreeMap<String, (TreeMode, Oid)>],
) -> Result<Vec<Option<(usize, usize)>>, KineticError> {
    let mut prev_bytes = match lineage.base_path.as_deref().and_then(|p| base_files.get(p)) {
        Some(&(mode, oid)) if mode != TreeMode::Gitlink => repo.get_object(&oid)?.payload,
        _ => Vec::new(),
    };
    let mut prov: Vec<Option<(usize, usize)>> = vec![None; split_lines_keep_eol(&prev_bytes).len()];

    for (sidx, tree) in stack_trees.iter().enumerate() {
        let cur_bytes = match lineage
            .stack_paths
            .get(sidx)
            .and_then(Option::as_deref)
            .and_then(|p| tree.get(p))
        {
            Some(&(mode, oid)) if mode != TreeMode::Gitlink => repo.get_object(&oid)?.payload,
            _ => Vec::new(),
        };
        if cur_bytes == prev_bytes {
            continue;
        }
        let prev_lines = split_lines_keep_eol(&prev_bytes);
        let cur_lines = split_lines_keep_eol(&cur_bytes);
        let edits = compute_line_edits(&prev_lines, &cur_lines);

        let mut next_prov: Vec<Option<(usize, usize)>> = Vec::with_capacity(cur_lines.len());
        let mut p_cursor = 0usize;
        for e in edits {
            while p_cursor < e.base_start {
                next_prov.push(prov.get(p_cursor).copied().flatten());
                p_cursor += 1;
            }
            for cur_line_idx in e.side_start..e.side_end {
                next_prov.push(Some((sidx, cur_line_idx)));
            }
            p_cursor = e.base_end;
        }
        while p_cursor < prev_lines.len() {
            next_prov.push(prov.get(p_cursor).copied().flatten());
            p_cursor += 1;
        }

        prev_bytes = cur_bytes;
        prov = next_prov;
    }

    Ok(prov)
}

/// Apply `edits` computed against pre-rebase `orig_bytes` onto post-rebase `current_bytes`
/// via 3-way merge, falling back to coordinate-remapped replacement if adjacent boundaries touch.
fn apply_line_replacements_rebased(
    orig_bytes: &[u8],
    current_bytes: &[u8],
    edits: &[LineReplacement],
) -> Vec<u8> {
    let patched_orig = apply_line_replacements(orig_bytes, edits);
    let merged = merge_text_three_way(orig_bytes, current_bytes, &patched_orig);
    if !merged.has_conflicts {
        return merged.bytes;
    }
    // Fallback: remap pre-rebase half-open line coordinates through `compute_line_edits(orig, current)`.
    let orig_lines = split_lines_keep_eol(orig_bytes);
    let cur_lines = split_lines_keep_eol(current_bytes);
    let rebase_edits = compute_line_edits(&orig_lines, &cur_lines);

    let map_pos = |pos: usize, is_end: bool| -> usize {
        let mut delta: isize = 0;
        for re in &rebase_edits {
            if re.base_start == re.base_end {
                // Zero-length insertion in rebase:
                // - A half-open end right at `re.base_start` stops before inserted rebase lines.
                // - Any start at `re.base_start` or position strictly after shifts past them.
                if pos > re.base_start || (pos == re.base_start && !is_end) {
                    let added = re.side_end - re.side_start;
                    delta += added as isize;
                } else {
                    break;
                }
            } else if pos >= re.base_end {
                let removed = re.base_end - re.base_start;
                let added = re.side_end - re.side_start;
                delta += added as isize - removed as isize;
            } else if pos > re.base_start {
                return if is_end { re.side_end } else { re.side_start };
            } else {
                break;
            }
        }
        (pos as isize + delta).clamp(0, cur_lines.len() as isize) as usize
    };

    let remapped: Vec<LineReplacement> = edits
        .iter()
        .map(|e| {
            let start = map_pos(e.target_start, false);
            let end = if e.target_start == e.target_end {
                start
            } else {
                map_pos(e.target_end, true).max(start)
            };
            LineReplacement {
                target_start: start,
                target_end: end,
                replacement: e.replacement.clone(),
            }
        })
        .collect();
    apply_line_replacements(current_bytes, &remapped)
}

fn detect_eol(orig_bytes: &[u8], edits: &[LineReplacement]) -> &'static [u8] {
    if orig_bytes.windows(2).any(|w| w == b"\r\n") {
        return b"\r\n";
    }
    for e in edits {
        if e.replacement.iter().any(|l| l.ends_with(b"\r\n")) {
            return b"\r\n";
        }
    }
    b"\n"
}

fn apply_line_replacements(orig_bytes: &[u8], edits: &[LineReplacement]) -> Vec<u8> {
    let lines = split_lines_keep_eol(orig_bytes);
    let eol = detect_eol(orig_bytes, edits);
    let mut sorted = edits.to_vec();
    sorted.sort_by_key(|e| (e.target_start, e.target_end));

    let mut out = Vec::with_capacity(orig_bytes.len());
    let mut cursor = 0usize;
    for e in sorted {
        let start = e.target_start.min(lines.len());
        let end = e.target_end.min(lines.len()).max(start);
        if start < cursor {
            continue;
        }
        if cursor < start {
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.extend_from_slice(eol);
            }
            for line in &lines[cursor..start] {
                out.extend_from_slice(line);
            }
        }
        if !e.replacement.is_empty() {
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.extend_from_slice(eol);
            }
            for line in &e.replacement {
                out.extend_from_slice(line);
            }
        }
        cursor = end;
    }
    if cursor < lines.len() {
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.extend_from_slice(eol);
        }
        for line in &lines[cursor..] {
            out.extend_from_slice(line);
        }
    }
    out
}

pub(crate) fn flatten_tree_with_mode(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Oid,
) -> Result<BTreeMap<String, (TreeMode, Oid)>, KineticError> {
    let mut out = BTreeMap::new();
    flatten_rec(repo, oid_kind, tree_oid, "", &mut out)?;
    Ok(out)
}

fn flatten_rec(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Oid,
    prefix: &str,
    out: &mut BTreeMap<String, (TreeMode, Oid)>,
) -> Result<(), KineticError> {
    let raw = repo.get_object(&tree_oid)?;
    let tree = Tree::decode(&raw.payload, oid_kind)?;
    for entry in tree.entries {
        let full = if prefix.is_empty() {
            entry.name.clone()
        } else {
            format!("{prefix}/{}", entry.name)
        };
        if entry.mode.is_tree() {
            flatten_rec(repo, oid_kind, entry.oid, &full, out)?;
        } else {
            out.insert(full, (entry.mode, entry.oid));
        }
    }
    Ok(())
}

/// Build nested Git trees from a flat `path -> (TreeMode, Oid)` map and persist to `repo`.
pub fn write_flat_tree(
    repo: &mut Repository,
    format: arks_hash::ObjectFormat,
    flat: &BTreeMap<String, (TreeMode, Oid)>,
) -> Result<Oid, KineticError> {
    #[derive(Default)]
    struct DirNode {
        files: BTreeMap<String, (TreeMode, Oid)>,
        dirs: BTreeMap<String, DirNode>,
    }

    fn insert(node: &mut DirNode, parts: &[&str], val: (TreeMode, Oid)) {
        if let Some((first, rest)) = parts.split_first() {
            if rest.is_empty() {
                node.files.insert((*first).to_string(), val);
            } else {
                let child = node.dirs.entry((*first).to_string()).or_default();
                insert(child, rest, val);
            }
        }
    }

    fn write_node(
        repo: &mut Repository,
        format: arks_hash::ObjectFormat,
        node: &DirNode,
    ) -> Result<Oid, KineticError> {
        let mut entries = Vec::with_capacity(node.files.len() + node.dirs.len());
        for (name, &(mode, oid)) in &node.files {
            entries.push(TreeEntry {
                mode,
                name: name.clone(),
                oid,
            });
        }
        for (name, sub) in &node.dirs {
            let sub_oid = write_node(repo, format, sub)?;
            entries.push(TreeEntry {
                mode: TreeMode::Tree,
                name: name.clone(),
                oid: sub_oid,
            });
        }
        let payload = Tree::new(entries)?.encode()?;
        let oid = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Tree, payload))?;
        Ok(oid)
    }

    let mut root = DirNode::default();
    for (path, &val) in flat {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if !parts.is_empty() {
            insert(&mut root, &parts, val);
        }
    }
    write_node(repo, format, &root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::{ChangeUid, Visibility};
    use arks_hash::ObjectFormat;
    use arks_object::Signature;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn init_repo(dir: &Path) -> Repository {
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            git_dir.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
        )
        .unwrap();
        Repository::open(&git_dir).unwrap()
    }

    fn sig(ts: i64) -> Signature {
        Signature {
            name: "Dev".into(),
            email: "dev@example.com".into(),
            timestamp: ts,
            timezone: "+0000".into(),
        }
    }

    fn mk_commit(
        repo: &mut Repository,
        kstore: &KineticStore,
        parents: Vec<Oid>,
        files: &[(&str, TreeMode, &[u8])],
        msg: &str,
        ts: i64,
    ) -> Oid {
        let mut flat = BTreeMap::new();
        for &(path, mode, bytes) in files {
            let oid = repo
                .store_mut()
                .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
                .unwrap();
            flat.insert(path.to_string(), (mode, oid));
        }
        let tree = write_flat_tree(repo, ObjectFormat::Sha1, &flat).unwrap();
        let (oid, _) = kstore
            .create_kinetic_commit(
                repo,
                KineticCommitSpec {
                    tree_oid: tree,
                    parents,
                    author: sig(ts),
                    committer: sig(ts),
                    message: msg.into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        oid
    }

    fn read_commit_file(
        repo: &Repository,
        commit_oid: Oid,
        path: &str,
    ) -> Option<(TreeMode, Vec<u8>)> {
        let c = Commit::decode(&repo.get_object(&commit_oid).unwrap().payload).unwrap();
        let flat = flatten_tree_with_mode(repo, OidKind::Sha1, c.tree).unwrap();
        let (mode, oid) = flat.get(path).copied()?;
        Some((mode, repo.get_object(&oid).unwrap().payload))
    }

    #[test]
    fn absorb_multi_commit_line_offset_shift_preserves_exact_content() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_commit(
            &mut repo,
            &kstore,
            vec![],
            &[("app.txt", TreeMode::File, b"header\nmiddle\nfooter\n")],
            "base\n",
            1,
        );
        let c0 = mk_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[(
                "app.txt",
                TreeMode::File,
                b"header\nc0_a\nc0_b\nmiddle\nfooter\n",
            )],
            "c0\n",
            2,
        );
        let c1 = mk_commit(
            &mut repo,
            &kstore,
            vec![c0],
            &[(
                "app.txt",
                TreeMode::File,
                b"header\nc0_a\nc0_b\nmiddle\nc1_a\nc1_b\nfooter\n",
            )],
            "c1\n",
            3,
        );
        // Draft expands c0's 2 lines into 5 lines (shifting c1 by +3!) AND edits c1's lines.
        let draft = mk_commit(
            &mut repo,
            &kstore,
            vec![c1],
            &[(
                "app.txt",
                TreeMode::File,
                b"header\nc0_1\nc0_2\nc0_3\nc0_4\nc0_5\nmiddle\nc1_X\nc1_Y\nfooter\n",
            )],
            "draft\n",
            4,
        );

        let outcome = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0, c1],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
            true,
        )
        .unwrap();

        assert_eq!(outcome.plan.absorbed.len(), 2);
        assert!(outcome.plan.unattributed.is_empty());

        let new_c0 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c0)
            .unwrap()
            .1;
        let new_c1 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c1)
            .unwrap()
            .1;

        assert_eq!(
            read_commit_file(&repo, new_c0, "app.txt").unwrap().1,
            b"header\nc0_1\nc0_2\nc0_3\nc0_4\nc0_5\nmiddle\nfooter\n"
        );
        assert_eq!(
            read_commit_file(&repo, new_c1, "app.txt").unwrap().1,
            b"header\nc0_1\nc0_2\nc0_3\nc0_4\nc0_5\nmiddle\nc1_X\nc1_Y\nfooter\n"
        );
        assert_eq!(
            read_commit_file(&repo, outcome.new_tip_oid, "app.txt")
                .unwrap()
                .1,
            b"header\nc0_1\nc0_2\nc0_3\nc0_4\nc0_5\nmiddle\nc1_X\nc1_Y\nfooter\n"
        );
    }

    #[test]
    fn absorb_supports_file_deletion_mode_change_and_symlink_hunks() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_commit(
            &mut repo,
            &kstore,
            vec![],
            &[("base.txt", TreeMode::File, b"immutable\n")],
            "base\n",
            1,
        );
        let c0 = mk_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[
                ("base.txt", TreeMode::File, b"immutable\n"),
                ("temp.txt", TreeMode::File, b"drop me\n"),
                ("run.sh", TreeMode::File, b"#!/bin/sh\necho ok\n"),
                ("latest", TreeMode::Symlink, b"v1"),
            ],
            "c0 adds files\n",
            2,
        );
        let c1 = mk_commit(
            &mut repo,
            &kstore,
            vec![c0],
            &[
                ("base.txt", TreeMode::File, b"immutable\n"),
                ("temp.txt", TreeMode::File, b"drop me\n"),
                ("run.sh", TreeMode::File, b"#!/bin/sh\necho ok\n"),
                ("latest", TreeMode::Symlink, b"v1"),
                ("keep.txt", TreeMode::File, b"c1 file\n"),
            ],
            "c1 adds keep\n",
            3,
        );
        // Draft deletes temp.txt, makes run.sh executable, and retargets symlink latest -> v2.
        let draft = mk_commit(
            &mut repo,
            &kstore,
            vec![c1],
            &[
                ("base.txt", TreeMode::File, b"immutable\n"),
                ("run.sh", TreeMode::Executable, b"#!/bin/sh\necho ok\n"),
                ("latest", TreeMode::Symlink, b"v2"),
                ("keep.txt", TreeMode::File, b"c1 file\n"),
            ],
            "draft fixes\n",
            4,
        );

        let outcome = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0, c1],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
            true,
        )
        .unwrap();

        assert_eq!(outcome.plan.absorbed.len(), 3);
        assert!(outcome.plan.unattributed.is_empty());

        let new_c0 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c0)
            .unwrap()
            .1;
        let new_c1 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c1)
            .unwrap()
            .1;

        assert!(read_commit_file(&repo, new_c0, "temp.txt").is_none());
        assert_eq!(
            read_commit_file(&repo, new_c0, "run.sh").unwrap().0,
            TreeMode::Executable
        );
        assert_eq!(
            read_commit_file(&repo, new_c0, "latest").unwrap(),
            (TreeMode::Symlink, b"v2".to_vec())
        );

        assert!(read_commit_file(&repo, new_c1, "temp.txt").is_none());
        assert_eq!(
            read_commit_file(&repo, new_c1, "run.sh").unwrap().0,
            TreeMode::Executable
        );
        assert_eq!(
            read_commit_file(&repo, new_c1, "latest").unwrap(),
            (TreeMode::Symlink, b"v2".to_vec())
        );
        assert_eq!(
            read_commit_file(&repo, new_c1, "keep.txt").unwrap().1,
            b"c1 file\n"
        );
    }

    #[test]
    fn absorb_preserves_crlf_and_handles_adjacent_multi_hunks() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_commit(
            &mut repo,
            &kstore,
            vec![],
            &[("win.txt", TreeMode::File, b"hdr\r\nsep1\r\nsep2\r\nftr")],
            "base\n",
            1,
        );
        let c0 = mk_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[(
                "win.txt",
                TreeMode::File,
                b"hdr\r\nc0_a\r\nc0_b\r\nsep1\r\nc0_c\r\nsep2\r\nftr",
            )],
            "c0\n",
            2,
        );
        let c1 = mk_commit(
            &mut repo,
            &kstore,
            vec![c0],
            &[(
                "win.txt",
                TreeMode::File,
                b"hdr\r\nc0_a\r\nc0_b\r\nsep1\r\nc0_c\r\nsep2\r\nc1_x\r\nftr_c1",
            )],
            "c1\n",
            3,
        );
        // Draft performs a pure insertion inside c0, expands c0's second hunk, and edits c1's
        // lines including the trailing no-EOF-newline line while preserving CRLF everywhere.
        let draft = mk_commit(
            &mut repo,
            &kstore,
            vec![c1],
            &[(
                "win.txt",
                TreeMode::File,
                b"hdr\r\nc0_a\r\nc0_ins\r\nc0_b\r\nsep1\r\nc0_c1\r\nc0_c2\r\nsep2\r\nc1_X\r\nftr_c1_fixed",
            )],
            "draft\n",
            4,
        );

        let outcome = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0, c1],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
            true,
        )
        .unwrap();

        assert_eq!(outcome.plan.absorbed.len(), 3);
        assert!(outcome.plan.unattributed.is_empty());

        let new_c0 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c0)
            .unwrap()
            .1;
        let new_c1 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c1)
            .unwrap()
            .1;

        let c0_bytes = read_commit_file(&repo, new_c0, "win.txt").unwrap().1;
        let c1_bytes = read_commit_file(&repo, new_c1, "win.txt").unwrap().1;
        let tip_bytes = read_commit_file(&repo, outcome.new_tip_oid, "win.txt")
            .unwrap()
            .1;

        assert_eq!(
            c0_bytes,
            b"hdr\r\nc0_a\r\nc0_ins\r\nc0_b\r\nsep1\r\nc0_c1\r\nc0_c2\r\nsep2\r\nftr"
        );
        assert_eq!(
            c1_bytes,
            b"hdr\r\nc0_a\r\nc0_ins\r\nc0_b\r\nsep1\r\nc0_c1\r\nc0_c2\r\nsep2\r\nc1_X\r\nftr_c1_fixed"
        );
        assert_eq!(tip_bytes, c1_bytes);

        // Direct boundary checks: adjacent insertion + replacements on CRLF.
        let adj = apply_line_replacements(
            b"a\r\nb\r\nc\r\nd\r\n",
            &[
                LineReplacement {
                    target_start: 2,
                    target_end: 3,
                    replacement: vec![b"C\r\n".to_vec()],
                },
                LineReplacement {
                    target_start: 1,
                    target_end: 1,
                    replacement: vec![b"ins\r\n".to_vec()],
                },
                LineReplacement {
                    target_start: 1,
                    target_end: 2,
                    replacement: vec![b"B\r\n".to_vec()],
                },
            ],
        );
        assert_eq!(adj, b"a\r\nins\r\nB\r\nC\r\nd\r\n");

        // Appending after a trailing line with no EOF newline preserves CRLF separator.
        let eof_append = apply_line_replacements(
            b"a\r\nb",
            &[LineReplacement {
                target_start: 2,
                target_end: 2,
                replacement: vec![b"c".to_vec()],
            }],
        );
        assert_eq!(eof_append, b"a\r\nb\r\nc");

        // Rebased fallback: rebase inserts lines right at `target_end` boundary without losing them.
        let rebased = apply_line_replacements_rebased(
            b"a\r\nb\r\nc\r\n",
            b"a\r\nins1\r\nins2\r\nb\r\nc\r\n",
            &[LineReplacement {
                target_start: 0,
                target_end: 1,
                replacement: vec![b"A\r\n".to_vec()],
            }],
        );
        assert_eq!(rebased, b"A\r\nins1\r\nins2\r\nb\r\nc\r\n");
    }

    #[test]
    fn absorb_skips_multi_parent_merge_and_conflicted_stack_commits_fail_closed() {
        // Part 1: multi-parent merge commit in stack must never be mutated, yet preserves
        // its secondary parent when restacked atop an earlier absorbed commit.
        {
            let dir = TempDir::new().unwrap();
            let mut repo = init_repo(dir.path());
            let kstore = KineticStore::open(repo.common_dir()).unwrap();

            let base = mk_commit(
                &mut repo,
                &kstore,
                vec![],
                &[("base.txt", TreeMode::File, b"base\n")],
                "base\n",
                1,
            );
            let side = mk_commit(
                &mut repo,
                &kstore,
                vec![base],
                &[
                    ("base.txt", TreeMode::File, b"base\n"),
                    ("side.txt", TreeMode::File, b"from_side\n"),
                ],
                "side\n",
                2,
            );
            let c0 = mk_commit(
                &mut repo,
                &kstore,
                vec![base],
                &[
                    ("base.txt", TreeMode::File, b"base\n"),
                    ("c0.txt", TreeMode::File, b"c0_orig\n"),
                ],
                "c0\n",
                3,
            );
            let merge_c1 = mk_commit(
                &mut repo,
                &kstore,
                vec![c0, side],
                &[
                    ("base.txt", TreeMode::File, b"base\n"),
                    ("side.txt", TreeMode::File, b"from_side\n"),
                    ("c0.txt", TreeMode::File, b"c0_orig\n"),
                    ("merge_only.txt", TreeMode::File, b"merge_orig\n"),
                ],
                "merge c0 + side\n",
                4,
            );
            let draft = mk_commit(
                &mut repo,
                &kstore,
                vec![merge_c1],
                &[
                    ("base.txt", TreeMode::File, b"base\n"),
                    ("side.txt", TreeMode::File, b"from_side\n"),
                    ("c0.txt", TreeMode::File, b"c0_fixed\n"),
                    ("merge_only.txt", TreeMode::File, b"merge_edited\n"),
                ],
                "draft\n",
                5,
            );

            let outcome = apply_absorb(
                &mut repo,
                &kstore,
                Some(base),
                &[c0, merge_c1],
                draft,
                "dev",
                SameChangePolicy::Accept,
                &ResolverRegistry::default(),
                true,
            )
            .unwrap();

            assert_eq!(outcome.plan.absorbed.len(), 1);
            assert_eq!(outcome.plan.absorbed[0].path, "c0.txt");
            assert_eq!(outcome.plan.absorbed[0].target_commit_oid, c0.to_hex());
            assert_eq!(outcome.plan.unattributed.len(), 1);
            assert_eq!(outcome.plan.unattributed[0].path, "merge_only.txt");
            assert_eq!(
                outcome.plan.unattributed[0].reason,
                "target commit is a multi-parent merge commit"
            );

            let new_c0 = outcome
                .rewritten
                .iter()
                .find(|(old, _, _)| *old == c0)
                .unwrap()
                .1;
            let new_merge = outcome
                .rewritten
                .iter()
                .find(|(old, _, _)| *old == merge_c1)
                .unwrap()
                .1;
            let decoded_merge =
                Commit::decode(&repo.get_object(&new_merge).unwrap().payload).unwrap();
            assert_eq!(decoded_merge.parents, vec![new_c0, side]);
            assert_eq!(
                read_commit_file(&repo, new_merge, "c0.txt").unwrap().1,
                b"c0_fixed\n"
            );
            assert_eq!(
                read_commit_file(&repo, new_merge, "merge_only.txt")
                    .unwrap()
                    .1,
                b"merge_orig\n"
            );
            assert_eq!(
                read_commit_file(&repo, outcome.new_tip_oid, "merge_only.txt")
                    .unwrap()
                    .1,
                b"merge_edited\n"
            );
        }

        // Part 2: stack commit with unresolved algebraic conflict refuses absorption on
        // conflicted paths while preserving its `conflict_ref` when clean paths absorb.
        {
            let dir = TempDir::new().unwrap();
            let mut repo = init_repo(dir.path());
            let kstore = KineticStore::open(repo.common_dir()).unwrap();

            let base = mk_commit(
                &mut repo,
                &kstore,
                vec![],
                &[
                    ("conflict.txt", TreeMode::File, b"orig\n"),
                    ("clean.txt", TreeMode::File, b"base_clean\n"),
                ],
                "base\n",
                1,
            );
            let ours = mk_commit(
                &mut repo,
                &kstore,
                vec![base],
                &[
                    ("conflict.txt", TreeMode::File, b"ours_line\n"),
                    ("clean.txt", TreeMode::File, b"base_clean\n"),
                ],
                "ours\n",
                2,
            );
            let theirs = mk_commit(
                &mut repo,
                &kstore,
                vec![base],
                &[
                    ("conflict.txt", TreeMode::File, b"theirs_line\n"),
                    ("clean.txt", TreeMode::File, b"base_clean\ntarget_clean\n"),
                ],
                "theirs\n",
                3,
            );
            let (conflicted_c, conflicted_env, _) = kstore
                .rebase_commit_algebraic(
                    &mut repo,
                    &theirs,
                    &base,
                    &ours,
                    "dev",
                    MutationCause::Rebase,
                    SameChangePolicy::Accept,
                    &ResolverRegistry::default(),
                    true,
                )
                .unwrap();
            assert!(conflicted_env.conflict_ref.is_some());

            let orig_conflict_bytes = read_commit_file(&repo, conflicted_c, "conflict.txt")
                .unwrap()
                .1;
            let edited_conflict_str = String::from_utf8(orig_conflict_bytes.clone())
                .unwrap()
                .replace("theirs_line\n", "theirs_edited\n");
            let draft = mk_commit(
                &mut repo,
                &kstore,
                vec![conflicted_c],
                &[
                    (
                        "conflict.txt",
                        TreeMode::File,
                        edited_conflict_str.as_bytes(),
                    ),
                    (
                        "clean.txt",
                        TreeMode::File,
                        b"base_clean\ntarget_clean_fixed\n",
                    ),
                ],
                "draft\n",
                4,
            );

            let outcome = apply_absorb(
                &mut repo,
                &kstore,
                Some(ours),
                &[conflicted_c],
                draft,
                "dev",
                SameChangePolicy::Accept,
                &ResolverRegistry::default(),
                true,
            )
            .unwrap();

            assert_eq!(outcome.plan.absorbed.len(), 1);
            assert_eq!(outcome.plan.absorbed[0].path, "clean.txt");
            assert_eq!(outcome.plan.unattributed.len(), 1);
            assert_eq!(outcome.plan.unattributed[0].path, "conflict.txt");
            assert_eq!(
                outcome.plan.unattributed[0].reason,
                "target commit has unresolved conflict on this path"
            );

            let (_, new_conflicted_oid, new_conflicted_env) = outcome
                .rewritten
                .iter()
                .find(|(old, _, _)| *old == conflicted_c)
                .unwrap();
            let preserved_cid = new_conflicted_env
                .conflict_ref
                .as_deref()
                .expect("conflict_ref must be preserved");
            let preserved_manifest = kstore.get_conflict_manifest(preserved_cid).unwrap();
            assert!(
                preserved_manifest
                    .paths
                    .iter()
                    .any(|p| p.path == "conflict.txt")
            );
            assert_eq!(
                read_commit_file(&repo, *new_conflicted_oid, "clean.txt")
                    .unwrap()
                    .1,
                b"base_clean\ntarget_clean_fixed\n"
            );
            assert_eq!(
                read_commit_file(&repo, *new_conflicted_oid, "conflict.txt")
                    .unwrap()
                    .1,
                orig_conflict_bytes
            );
        }
    }

    #[test]
    fn absorb_tracks_lines_through_renamed_file_in_stack() {
        // Part 1: commit k renames `old.txt -> new.txt` with >= 50% line overlap and modifies
        // one line; `@` edits both the line introduced by commit k and an immutable base line.
        {
            let dir = TempDir::new().unwrap();
            let mut repo = init_repo(dir.path());
            let kstore = KineticStore::open(repo.common_dir()).unwrap();

            let base = mk_commit(
                &mut repo,
                &kstore,
                vec![],
                &[("old.txt", TreeMode::File, b"l1\nl2\nl3\nl4\nl5\nl6\n")],
                "base\n",
                1,
            );
            let c0 = mk_commit(
                &mut repo,
                &kstore,
                vec![base],
                &[("new.txt", TreeMode::File, b"l1\nl2\nl3\nl4_c0\nl5\nl6\n")],
                "c0 renames old -> new and edits l4\n",
                2,
            );
            let draft = mk_commit(
                &mut repo,
                &kstore,
                vec![c0],
                &[(
                    "new.txt",
                    TreeMode::File,
                    b"l1_base_change\nl2\nl3\nl4_fixed\nl5\nl6\n",
                )],
                "draft\n",
                3,
            );

            let outcome = apply_absorb(
                &mut repo,
                &kstore,
                Some(base),
                &[c0],
                draft,
                "dev",
                SameChangePolicy::Accept,
                &ResolverRegistry::default(),
                true,
            )
            .unwrap();

            assert_eq!(outcome.plan.absorbed.len(), 1);
            assert_eq!(outcome.plan.absorbed[0].path, "new.txt");
            assert_eq!(outcome.plan.absorbed[0].target_commit_oid, c0.to_hex());
            assert_eq!(outcome.plan.unattributed.len(), 1);
            assert_eq!(
                outcome.plan.unattributed[0].reason,
                "touched line originates in immutable trunk/base"
            );

            let new_c0 = outcome
                .rewritten
                .iter()
                .find(|(old, _, _)| *old == c0)
                .unwrap()
                .1;
            assert!(read_commit_file(&repo, new_c0, "old.txt").is_none());
            assert_eq!(
                read_commit_file(&repo, new_c0, "new.txt").unwrap().1,
                b"l1\nl2\nl3\nl4_fixed\nl5\nl6\n"
            );
            assert_eq!(
                read_commit_file(&repo, outcome.new_tip_oid, "new.txt")
                    .unwrap()
                    .1,
                b"l1_base_change\nl2\nl3\nl4_fixed\nl5\nl6\n"
            );
        }

        // Part 2: `c0` edits `alpha.txt`, `c1` renames `alpha.txt -> beta.txt` (exact OID match),
        // and `@` fixes `c0`'s line inside `beta.txt` -> attributes cleanly back to `c0` (`alpha.txt`).
        {
            let dir = TempDir::new().unwrap();
            let mut repo = init_repo(dir.path());
            let kstore = KineticStore::open(repo.common_dir()).unwrap();

            let base = mk_commit(
                &mut repo,
                &kstore,
                vec![],
                &[("alpha.txt", TreeMode::File, b"a1\na2\na3\na4\na5\na6\n")],
                "base\n",
                1,
            );
            let c0 = mk_commit(
                &mut repo,
                &kstore,
                vec![base],
                &[("alpha.txt", TreeMode::File, b"a1\na2\na3\na4_c0\na5\na6\n")],
                "c0 edits alpha\n",
                2,
            );
            let c1 = mk_commit(
                &mut repo,
                &kstore,
                vec![c0],
                &[("beta.txt", TreeMode::File, b"a1\na2\na3\na4_c0\na5\na6\n")],
                "c1 renames alpha -> beta\n",
                3,
            );
            let draft = mk_commit(
                &mut repo,
                &kstore,
                vec![c1],
                &[(
                    "beta.txt",
                    TreeMode::File,
                    b"a1\na2\na3\na4_fixed\na5\na6\n",
                )],
                "draft\n",
                4,
            );

            let draft_tree = Commit::decode(&repo.get_object(&draft).unwrap().payload)
                .unwrap()
                .tree;
            let dry_plan = plan_absorb(&repo, &kstore, Some(base), &[c0, c1], draft_tree).unwrap();
            assert_eq!(dry_plan.absorbed.len(), 1);
            assert_eq!(dry_plan.absorbed[0].path, "beta.txt");
            assert_eq!(dry_plan.absorbed[0].target_commit_oid, c0.to_hex());
            assert!(dry_plan.unattributed.is_empty());

            let outcome = apply_absorb(
                &mut repo,
                &kstore,
                Some(base),
                &[c0, c1],
                draft,
                "dev",
                SameChangePolicy::Accept,
                &ResolverRegistry::default(),
                true,
            )
            .unwrap();
            let new_c0 = outcome
                .rewritten
                .iter()
                .find(|(old, _, _)| *old == c0)
                .unwrap()
                .1;
            let new_c1 = outcome
                .rewritten
                .iter()
                .find(|(old, _, _)| *old == c1)
                .unwrap()
                .1;
            assert_eq!(
                read_commit_file(&repo, new_c0, "alpha.txt").unwrap().1,
                b"a1\na2\na3\na4_fixed\na5\na6\n"
            );
            assert_eq!(
                read_commit_file(&repo, new_c1, "beta.txt").unwrap().1,
                b"a1\na2\na3\na4_fixed\na5\na6\n"
            );
            assert!(read_commit_file(&repo, new_c1, "alpha.txt").is_none());
            assert_eq!(
                read_commit_file(&repo, outcome.new_tip_oid, "beta.txt")
                    .unwrap()
                    .1,
                b"a1\na2\na3\na4_fixed\na5\na6\n"
            );
        }
    }
}
