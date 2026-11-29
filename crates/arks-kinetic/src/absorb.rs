//! Clean-room `K-Flow` Absorb Engine: line-origin ancestry attribution across
//! mutable commit stacks with automatic non-blocking algebraic restacking.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.2.

use crate::atomic::now_ms;
use crate::conflict::{SameChangePolicy, compute_line_edits, split_lines_keep_eol};
use crate::envelope::{KineticEnvelope, MutationCause, MutationEdge};
use crate::error::KineticError;
use crate::resolvers::ResolverRegistry;
use crate::store::{KineticCommitSpec, KineticStore};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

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
struct PlannedFileEdit {
    target_idx: usize,
    /// Line range in the *target commit's* file to replace.
    target_start: usize,
    target_end: usize,
    replacement: Vec<Vec<u8>>,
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

        // Next, if this commit owns absorbed hunks, patch its tree cleanly.
        if let Some(path_edits) = by_commit.get(&idx) {
            let raw = repo.get_object(&current_oid)?;
            let commit = Commit::decode(&raw.payload)?;
            let mut flat = flatten_tree_with_mode(repo, oid_kind, commit.tree)?;

            for (path, edits) in path_edits {
                if let Some((mode, blob_oid)) = flat.get(path).copied() {
                    let blob_bytes = repo.get_object(&blob_oid)?.payload;
                    let patched = apply_line_replacements(&blob_bytes, edits);
                    let new_blob = repo
                        .store_mut()
                        .put(format, &RawObject::new(ObjectKind::Blob, patched))?;
                    flat.insert(path.clone(), (mode, new_blob));
                }
            }

            let new_tree = write_flat_tree(repo, format, &flat)?;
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
                    tree_oid: new_tree,
                    parents: commit.parents,
                    author: commit.author,
                    committer: commit.committer,
                    message: commit.message,
                    change_uid: current_env.change_uid,
                    predecessors: preds,
                    conflict_manifest: None,
                    provenance: current_env.provenance,
                    visibility: current_env.visibility,
                    emit_change_id_trailer: emit_trailer,
                },
            )?;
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
    for &oid in mutable_stack {
        let c = Commit::decode(&repo.get_object(&oid)?.payload)?;
        stack_trees.push(flatten_tree_with_mode(repo, oid_kind, c.tree)?);
        let env = kstore.get_or_synth_envelope(repo, &oid)?;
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

    for (path, &(draft_mode, draft_blob_oid)) in &draft_files {
        if !matches!(draft_mode, TreeMode::File | TreeMode::Executable) {
            continue;
        }
        let Some(&(_, top_blob_oid)) = top_files.get(path) else {
            plan.unattributed.push(UnattributedHunk {
                path: path.clone(),
                base_start_line: 0,
                base_end_line: 0,
                reason: "new file has no mutable ancestor line origin".into(),
            });
            continue;
        };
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

        // Build per-line provenance through the mutable stack:
        // Each line at the top commit maps to `Option<(stack_idx, line_idx_in_stack_commit)>`.
        let provenance = build_line_provenance(repo, path, &base_files, &stack_trees)?;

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
            let (target_start, target_end) = if edit.base_start < edit.base_end {
                let min_l = target_lines.iter().copied().min().unwrap_or(0);
                let max_l = target_lines.iter().copied().max().unwrap_or(0);
                // Ensure contiguous mapping in target commit (no interleaved lines from later commits).
                if max_l + 1 - min_l != edit.base_end - edit.base_start {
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
                path.clone(),
                PlannedFileEdit {
                    target_idx,
                    target_start,
                    target_end,
                    replacement,
                },
            ));
        }
    }

    Ok((planned, plan))
}

/// Walk forward from `immutable_base` through `stack_trees` computing for each line
/// in the top commit which `(stack_idx, line_idx_in_that_commit)` introduced/modified it.
fn build_line_provenance(
    repo: &Repository,
    path: &str,
    base_files: &BTreeMap<String, (TreeMode, Oid)>,
    stack_trees: &[BTreeMap<String, (TreeMode, Oid)>],
) -> Result<Vec<Option<(usize, usize)>>, KineticError> {
    let mut prev_bytes = match base_files.get(path) {
        Some(&(_, oid)) => repo.get_object(&oid)?.payload,
        None => Vec::new(),
    };
    let mut prov: Vec<Option<(usize, usize)>> = vec![None; split_lines_keep_eol(&prev_bytes).len()];

    for (sidx, tree) in stack_trees.iter().enumerate() {
        let cur_bytes = match tree.get(path) {
            Some(&(_, oid)) => repo.get_object(&oid)?.payload,
            None => Vec::new(),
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

fn apply_line_replacements(orig_bytes: &[u8], edits: &[PlannedFileEdit]) -> Vec<u8> {
    let lines = split_lines_keep_eol(orig_bytes);
    let mut sorted = edits.to_vec();
    sorted.sort_by_key(|e| (e.target_start, e.target_end));

    let mut out = Vec::with_capacity(orig_bytes.len());
    let mut cursor = 0usize;
    for e in sorted {
        let start = e.target_start.min(lines.len());
        let end = e.target_end.min(lines.len());
        if start < cursor {
            continue;
        }
        for line in &lines[cursor..start] {
            out.extend_from_slice(line);
        }
        for line in &e.replacement {
            out.extend_from_slice(line);
        }
        cursor = end;
    }
    for line in &lines[cursor..] {
        out.extend_from_slice(line);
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
