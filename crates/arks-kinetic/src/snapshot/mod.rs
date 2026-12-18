//! `K-Flow` Guarded Auto-Snapshotting with Three Safety Gates:
//! 1. Size Fence (`10 MiB` default): refuses auto-tracking oversized untracked files.
//! 2. Secret Quarantine: blocks/quarantines untracked `.env*`, private keys, and token files
//!    before they ever touch `.git/objects/`.
//! 3. Build-System HEAD Stabilization: records working-copy snapshots in `.git/arks/kinetic/journal`
//!    without churning `.git/HEAD` or `.git/index`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.1.

mod cache_miss;
pub(crate) mod ignore;

pub use cache_miss::detect_secret;
use cache_miss::*;
pub use ignore::is_path_gitignored;
pub(crate) use ignore::resolve_core_symlinks;
use ignore::*;

use crate::absorb::{flatten_tree_with_mode, write_flat_tree};
use crate::atomic::now_ms;
use crate::conflict::ConflictManifest;
use crate::dirstate_v2::{self, CachedBlobEntry, DirstateEntryKind, DirstateV2};
use crate::envelope::{ChangeUid, MutationCause, MutationEdge, Visibility};
use crate::error::KineticError;
use crate::format::is_kinetic_enabled;
use crate::journal::WorkspaceView;
use crate::store::{KineticCommitSpec, KineticStore, peel_to_commit_oid};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs;
use std::ops::Bound;
use std::path::{Path, PathBuf};

/// Default Size Fence threshold: 10 MiB.
pub const DEFAULT_MAX_AUTO_TRACK_BYTES: u64 = 10 * 1024 * 1024;

fn default_true() -> bool {
    true
}

/// Enforcement posture for the Secret Quarantine safety gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretGuardMode {
    /// Quarantine suspicious untracked secret files before they enter `.git/objects/`.
    #[default]
    Block,
    /// Allow tracking while emitting a high-visibility warning.
    Warn,
}

/// Configuration for Guarded Auto-Snapshotting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotPolicy {
    pub max_file_bytes: u64,
    pub secret_guard: SecretGuardMode,
    /// When `true`, keep `.git/HEAD` and `.git/index` untouched during draft snapshots
    /// so Cargo/Bazel/IDE build systems do not experience spurious rebuild cascades.
    pub stabilize_git_head: bool,
    /// Explicit paths opted in by the user (`arks track <path>`), bypassing size fence.
    pub explicitly_tracked: BTreeSet<String>,
    /// Mirror Git `core.filemode`: when `false`, preserve previous executable mode or default `100644`.
    #[serde(default = "default_true")]
    pub respect_filemode: bool,
    /// Mirror Git `core.symlinks`: when `false`, avoid flipping symlink entries on non-symlink filesystems.
    #[serde(default = "default_true")]
    pub respect_symlinks: bool,
    /// Emit portable `Arks-Change-Id: <uid>` trailer on snapshotted draft commits.
    #[serde(default = "default_true")]
    pub emit_change_id_trailer: bool,
    /// Mirror Git `core.autocrlf = true|input`: normalize CRLF to LF on non-binary text
    /// files when the previous tracked blob did not intentionally contain CRLF.
    #[serde(default)]
    pub autocrlf: bool,
}

impl Default for SnapshotPolicy {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_AUTO_TRACK_BYTES,
            secret_guard: SecretGuardMode::Block,
            stabilize_git_head: true,
            explicitly_tracked: BTreeSet::new(),
            respect_filemode: true,
            respect_symlinks: true,
            emit_change_id_trailer: true,
            autocrlf: false,
        }
    }
}

/// Finding emitted when the Secret Quarantine detects a likely secret file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretFinding {
    pub path: String,
    pub rule: String,
    pub blocked: bool,
}

/// Finding emitted when the Size Fence skips auto-tracking a large untracked file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OversizedFile {
    pub path: String,
    pub bytes: u64,
    pub limit_bytes: u64,
}

/// Result of a guarded working-copy snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotReport {
    pub changed: bool,
    pub commit_oid: String,
    pub change_uid: String,
    pub tree_oid: String,
    pub tracked_files: usize,
    pub oversized_skipped: Vec<OversizedFile>,
    pub secret_findings: Vec<SecretFinding>,
    pub git_head_untouched: bool,
}

/// Return `true` when `target` is reachable from any immutable head (`refs/remotes/*`
/// or `refs/tags/*`) so `snapshot_working_copy` never amends published history.
fn is_commit_immutable(repo: &Repository, target: &Oid) -> bool {
    const MAX_IMMUTABLE_SCAN: usize = 65_536;
    let mut tips = Vec::new();
    for prefix in ["refs/remotes/", "refs/tags/"] {
        if let Ok(refs) = repo.refs().list_refs(prefix) {
            for (_, oid) in refs {
                if let Some(commit_oid) = peel_to_commit_oid(repo, &oid) {
                    if commit_oid == *target {
                        return true;
                    }
                    tips.push(commit_oid);
                }
            }
        }
    }
    if tips.is_empty() {
        return false;
    }

    let mut queue = VecDeque::from(tips);
    let mut visited = HashSet::new();
    while let Some(cur) = queue.pop_front() {
        if cur == *target {
            return true;
        }
        if !visited.insert(cur) {
            continue;
        }
        if visited.len() >= MAX_IMMUTABLE_SCAN {
            break;
        }
        let Ok(raw) = repo.get_object(&cur) else {
            continue;
        };
        if raw.kind != ObjectKind::Commit {
            continue;
        }
        let Ok(commit) = Commit::decode(&raw.payload) else {
            continue;
        };
        for p in commit.parents {
            if p == *target {
                return true;
            }
            if !visited.contains(&p) {
                queue.push_back(p);
            }
        }
    }
    false
}

/// Snapshot `work_tree` into the current workspace's Kinetic draft revision `@`,
/// enforcing the Size Fence, Secret Quarantine, and Build-System HEAD Stabilization gates.
pub fn snapshot_working_copy(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    workspace_id: &str,
    actor: &str,
    author: Signature,
    policy: &SnapshotPolicy,
) -> Result<SnapshotReport, KineticError> {
    let oid_kind = match repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let format = repo.object_format();

    let (heads, mut view) = kstore.journal().current_view()?;
    let current_wc_oid: Option<Oid> = view
        .workspaces
        .get(workspace_id)
        .and_then(|w| Oid::from_hex(&w.commit_oid).ok())
        .or_else(|| repo.head_oid().ok());

    let (prev_commit, prev_files): (Option<Commit>, BTreeMap<String, (TreeMode, Oid)>) =
        match current_wc_oid {
            Some(coid) => {
                let raw = repo.get_object(&coid)?;
                let commit = Commit::decode(&raw.payload)?;
                let files = flatten_tree_with_mode(repo, oid_kind, commit.tree)?;
                (Some(commit), files)
            }
            None => (None, BTreeMap::new()),
        };

    // Capture scan timestamp strictly BEFORE reading worktree stat metadata so racy-git
    // smudge checks remain sound across coarse filesystem clocks and concurrent edits.
    let current_scan_ts_ns = dirstate_v2::now_ns();
    let loaded_dirstate = DirstateV2::load(repo.common_dir(), workspace_id)
        .ok()
        .flatten();
    let (prev_blob_scan_ts_ns, racy_window_ns, clock_jumped_back) = match loaded_dirstate.as_ref() {
        Some(ds) if ds.version <= DirstateV2::FORMAT_VERSION => {
            let effective_prev_ts = if ds.scan_ts_ns == 0 {
                0
            } else if ds.blob_scan_ts_ns != 0 {
                ds.blob_scan_ts_ns.min(ds.scan_ts_ns)
            } else {
                ds.scan_ts_ns
            };
            let back_jump = (ds.scan_ts_ns != 0 && current_scan_ts_ns < ds.scan_ts_ns)
                || (ds.blob_scan_ts_ns != 0 && current_scan_ts_ns < ds.blob_scan_ts_ns);
            (effective_prev_ts, ds.racy_window_ns, back_jump)
        }
        _ => (0, DirstateV2::DEFAULT_RACY_WINDOW_NS, false),
    };
    let policy_fp = compute_snapshot_policy_fp(format, policy);

    let mut ignore_rules = load_initial_ignore_rules(repo, work_tree);
    let registered_ws_rels = collect_registered_workspace_rels(repo, work_tree);
    let mut new_flat: BTreeMap<String, (TreeMode, Oid)> = BTreeMap::new();
    let mut new_blob_cache: BTreeMap<String, CachedBlobEntry> = BTreeMap::new();
    let mut oversized_skipped = Vec::new();
    let mut secret_findings = Vec::new();
    let mut pending_misses: Vec<CacheMissTask> = Vec::new();

    {
        let prev_blob_cache = loaded_dirstate
            .as_ref()
            .filter(|ds| ds.version <= DirstateV2::FORMAT_VERSION)
            .map(|ds| &ds.blob_cache);
        let mut walk_ctx = WalkCtx {
            repo,
            format,
            oid_kind,
            prev_files: &prev_files,
            prev_blob_cache,
            prev_blob_scan_ts_ns,
            current_scan_ts_ns,
            racy_window_ns,
            clock_jumped_back,
            policy_fp,
            policy,
            registered_ws_rels: &registered_ws_rels,
            out: &mut new_flat,
            new_blob_cache: &mut new_blob_cache,
            oversized: &mut oversized_skipped,
            secrets: &mut secret_findings,
            pending_misses: &mut pending_misses,
        };
        walk_work_tree(&mut walk_ctx, work_tree, "", &mut ignore_rules, false)?;
    }

    let prepared_misses = process_cache_misses(repo, format, policy, &pending_misses)?;
    for (task, outcome) in pending_misses.into_iter().zip(prepared_misses) {
        if let Some(finding) = outcome.secret {
            secret_findings.push(finding);
        }
        if let Some(oid) = outcome.oid {
            if outcome.orig_read_len == task.size {
                new_blob_cache.insert(
                    task.rel.clone(),
                    CachedBlobEntry {
                        oid_hex: oid.to_hex(),
                        mode: tree_mode_to_u32(task.mode),
                        policy_fp,
                        size: task.size,
                        mtime_ns: task.mt,
                        ctime_ns: task.ct,
                        ino: task.ino,
                        dev: task.dev,
                        kind: DirstateEntryKind::Regular,
                        executable: task.exec,
                    },
                );
            }
            new_flat.insert(task.rel, (task.mode, oid));
        }
    }

    // Preserve out-of-cone sparse-checkout entries (`CE_SKIP_WORKTREE = 0x4000`) from the base
    // tree without introducing file/directory path collisions against working-tree transitions.
    preserve_sparse_skip_worktree(repo, oid_kind, &prev_files, &mut new_flat);

    // Zero-change fast path + incremental tree builder: reuse untouched Git subtrees in O(changed).
    let new_tree_oid = match prev_commit.as_ref() {
        Some(prev_c) => {
            if new_flat == prev_files {
                prev_c.tree
            } else {
                write_incremental_tree(repo, format, oid_kind, prev_c.tree, &prev_files, &new_flat)?
            }
        }
        None => write_flat_tree(repo, format, &new_flat)?,
    };

    // Check whether working tree actually differs from current `@`.
    if let (Some(coid), Some(commit)) = (current_wc_oid, prev_commit) {
        if commit.tree == new_tree_oid {
            let env = kstore.get_or_synth_envelope(repo, &coid)?;
            let uid_str = env.change_uid.to_base32();
            // Ensure workspaces tracks it without rewriting commit or `.git/HEAD`.
            if view
                .workspaces
                .get(workspace_id)
                .map(|w| w.commit_oid.as_str())
                != Some(coid.to_hex().as_str())
            {
                view.workspaces.insert(
                    workspace_id.to_string(),
                    WorkspaceView {
                        workspace_id: workspace_id.to_string(),
                        commit_oid: coid.to_hex(),
                        change_uid: Some(uid_str.clone()),
                    },
                );
                kstore.journal().commit_op(
                    heads,
                    &view,
                    actor,
                    workspace_id,
                    vec!["arks".into(), "snapshot".into()],
                    "bind workspace working copy",
                )?;
            }
            persist_snapshot_dirstate(
                repo.common_dir(),
                workspace_id,
                loaded_dirstate,
                current_scan_ts_ns,
                new_blob_cache,
            );
            return Ok(SnapshotReport {
                changed: false,
                commit_oid: coid.to_hex(),
                change_uid: uid_str,
                tree_oid: new_tree_oid.to_hex(),
                tracked_files: new_flat.len(),
                oversized_skipped,
                secret_findings,
                git_head_untouched: policy.stabilize_git_head,
            });
        }

        // Amend current draft revision ONLY when it has an explicit persisted Draft envelope
        // AND is mutable (Draft visibility and not reachable from refs/remotes/* or refs/tags/*).
        // Otherwise spawn a new draft child commit so published history is never rewritten.
        let env = kstore.get_or_synth_envelope(repo, &coid)?;
        let immutable = env.visibility != Visibility::Draft || is_commit_immutable(repo, &coid);
        let is_draft = !immutable
            && kstore.is_explicit_draft(&coid)
            && view
                .workspaces
                .get(workspace_id)
                .map(|w| w.commit_oid.as_str())
                == Some(coid.to_hex().as_str());

        let preserved_conflict = if is_draft {
            preserve_unresolved_conflicts(
                repo,
                kstore,
                env.conflict_ref.as_deref(),
                &prev_files,
                &new_flat,
            )?
        } else {
            None
        };

        let (parents, change_uid, predecessors, message) = if is_draft {
            let mut preds = env.predecessors.clone();
            preds.push(MutationEdge {
                old_commit_oid: coid.to_hex(),
                cause: MutationCause::Amend,
                timestamp_ms: now_ms(),
                actor: actor.to_string(),
            });
            (commit.parents, env.change_uid, preds, commit.message)
        } else {
            (
                vec![coid],
                ChangeUid::generate(),
                Vec::new(),
                "wip: kinetic working-copy draft\n".to_string(),
            )
        };

        let (new_oid, new_env) = kstore.create_kinetic_commit(
            repo,
            KineticCommitSpec {
                tree_oid: new_tree_oid,
                parents,
                author: author.clone(),
                committer: author,
                message,
                change_uid,
                predecessors,
                conflict_manifest: preserved_conflict,
                provenance: env.provenance,
                visibility: Visibility::Draft,
                emit_change_id_trailer: policy.emit_change_id_trailer,
            },
        )?;
        kstore.pin_gc_keep_ref(repo, &new_oid)?;

        let uid_str = new_env.change_uid.to_base32();
        view.workspaces.insert(
            workspace_id.to_string(),
            WorkspaceView {
                workspace_id: workspace_id.to_string(),
                commit_oid: new_oid.to_hex(),
                change_uid: Some(uid_str.clone()),
            },
        );
        let old_hex = coid.to_hex();
        view.record_change_commit(
            &uid_str,
            &new_oid.to_hex(),
            if is_draft {
                Some(old_hex.as_str())
            } else {
                None
            },
        );
        kstore.journal().commit_op(
            heads,
            &view,
            actor,
            workspace_id,
            vec!["arks".into(), "snapshot".into()],
            "guarded working-copy snapshot",
        )?;

        persist_snapshot_dirstate(
            repo.common_dir(),
            workspace_id,
            loaded_dirstate,
            current_scan_ts_ns,
            new_blob_cache,
        );

        return Ok(SnapshotReport {
            changed: true,
            commit_oid: new_oid.to_hex(),
            change_uid: uid_str,
            tree_oid: new_tree_oid.to_hex(),
            tracked_files: new_flat.len(),
            oversized_skipped,
            secret_findings,
            git_head_untouched: policy.stabilize_git_head,
        });
    }

    // Unborn repo initial draft snapshot (still leaves `.git/HEAD` stabilized!).
    let uid = ChangeUid::generate();
    let (new_oid, new_env) = kstore.create_kinetic_commit(
        repo,
        KineticCommitSpec {
            tree_oid: new_tree_oid,
            parents: Vec::new(),
            author: author.clone(),
            committer: author,
            message: "wip: initial kinetic draft\n".into(),
            change_uid: uid,
            predecessors: Vec::new(),
            conflict_manifest: None,
            provenance: None,
            visibility: Visibility::Draft,
            emit_change_id_trailer: policy.emit_change_id_trailer,
        },
    )?;
    kstore.pin_gc_keep_ref(repo, &new_oid)?;
    let uid_str = new_env.change_uid.to_base32();
    view.workspaces.insert(
        workspace_id.to_string(),
        WorkspaceView {
            workspace_id: workspace_id.to_string(),
            commit_oid: new_oid.to_hex(),
            change_uid: Some(uid_str.clone()),
        },
    );
    view.record_change_commit(&uid_str, &new_oid.to_hex(), None);
    kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec!["arks".into(), "snapshot".into()],
        "initial guarded working-copy snapshot",
    )?;

    persist_snapshot_dirstate(
        repo.common_dir(),
        workspace_id,
        loaded_dirstate,
        current_scan_ts_ns,
        new_blob_cache,
    );

    Ok(SnapshotReport {
        changed: true,
        commit_oid: new_oid.to_hex(),
        change_uid: uid_str,
        tree_oid: new_tree_oid.to_hex(),
        tracked_files: new_flat.len(),
        oversized_skipped,
        secret_findings,
        git_head_untouched: policy.stabilize_git_head,
    })
}

/// Incrementally update `prev_tree_oid` from `prev_files` to `new_flat`, reusing every untouched
/// Git subtree OID directly without re-encoding or rewriting unchanged directories.
///
/// Produces the exact same canonical Git root tree OID as [`write_flat_tree`] across additions,
/// modifications, deletions, empty directory pruning, renames, mode transitions, and file/dir swaps.
pub fn write_incremental_tree(
    repo: &mut Repository,
    format: arks_hash::ObjectFormat,
    oid_kind: OidKind,
    prev_tree_oid: Oid,
    prev_files: &BTreeMap<String, (TreeMode, Oid)>,
    new_flat: &BTreeMap<String, (TreeMode, Oid)>,
) -> Result<Oid, KineticError> {
    let (dirty_root, any_changed) = build_dirty_dir_trie(prev_files, new_flat);
    if !any_changed {
        return Ok(prev_tree_oid);
    }
    match apply_dirty_to_tree(repo, format, oid_kind, Some(prev_tree_oid), &dirty_root)? {
        Some(oid) => Ok(oid),
        None => {
            let empty_payload = Tree::new(Vec::new())?.encode()?;
            Ok(repo
                .store_mut()
                .put(format, &RawObject::new(ObjectKind::Tree, empty_payload))?)
        }
    }
}

#[derive(Default)]
struct DirtyDirNode {
    leaf_changes: BTreeMap<String, Option<(TreeMode, Oid)>>,
    dirty_subdirs: BTreeMap<String, DirtyDirNode>,
}

fn insert_dirty_change(mut node: &mut DirtyDirNode, path: &str, change: Option<(TreeMode, Oid)>) {
    let mut parts = path.split('/').filter(|s| !s.is_empty()).peekable();
    while let Some(seg) = parts.next() {
        if parts.peek().is_none() {
            node.leaf_changes.insert(seg.to_string(), change);
            return;
        }
        node = node.dirty_subdirs.entry(seg.to_string()).or_default();
    }
}

fn build_dirty_dir_trie(
    prev_files: &BTreeMap<String, (TreeMode, Oid)>,
    new_flat: &BTreeMap<String, (TreeMode, Oid)>,
) -> (DirtyDirNode, bool) {
    let mut root = DirtyDirNode::default();
    let mut any_changed = false;

    let mut prev_it = prev_files.iter().peekable();
    let mut new_it = new_flat.iter().peekable();

    loop {
        match (prev_it.peek(), new_it.peek()) {
            (Some(&(pk, pv)), Some(&(nk, nv))) => match pk.cmp(nk) {
                std::cmp::Ordering::Equal => {
                    if pv != nv {
                        insert_dirty_change(&mut root, nk, Some(*nv));
                        any_changed = true;
                    }
                    prev_it.next();
                    new_it.next();
                }
                std::cmp::Ordering::Less => {
                    insert_dirty_change(&mut root, pk, None);
                    any_changed = true;
                    prev_it.next();
                }
                std::cmp::Ordering::Greater => {
                    insert_dirty_change(&mut root, nk, Some(*nv));
                    any_changed = true;
                    new_it.next();
                }
            },
            (Some(&(pk, _)), None) => {
                insert_dirty_change(&mut root, pk, None);
                any_changed = true;
                prev_it.next();
            }
            (None, Some(&(nk, nv))) => {
                insert_dirty_change(&mut root, nk, Some(*nv));
                any_changed = true;
                new_it.next();
            }
            (None, None) => break,
        }
    }

    (root, any_changed)
}

fn apply_dirty_to_tree(
    repo: &mut Repository,
    format: arks_hash::ObjectFormat,
    oid_kind: OidKind,
    prev_tree_oid: Option<Oid>,
    dirty: &DirtyDirNode,
) -> Result<Option<Oid>, KineticError> {
    let mut entries: BTreeMap<String, (TreeMode, Oid)> = BTreeMap::new();
    if let Some(tree_oid) = prev_tree_oid {
        let raw = repo.get_object(&tree_oid)?;
        let tree = Tree::decode(&raw.payload, oid_kind)?;
        for entry in tree.entries {
            entries.insert(entry.name, (entry.mode, entry.oid));
        }
    }

    // 1. Remove deleted leaves first so file -> directory transitions clear old leaf entries.
    for (name, change) in &dirty.leaf_changes {
        if change.is_none() {
            entries.remove(name);
        }
    }

    // 2. Recursively rebuild only dirty subdirectories (skipping names transitioning dir -> leaf).
    for (sub_name, sub_dirty) in &dirty.dirty_subdirs {
        if matches!(dirty.leaf_changes.get(sub_name), Some(Some(_))) {
            continue;
        }
        let prev_sub_oid = match entries.get(sub_name) {
            Some(&(TreeMode::Tree, oid)) => Some(oid),
            _ => None,
        };
        match apply_dirty_to_tree(repo, format, oid_kind, prev_sub_oid, sub_dirty)? {
            Some(new_sub_oid) => {
                entries.insert(sub_name.clone(), (TreeMode::Tree, new_sub_oid));
            }
            None => {
                entries.remove(sub_name);
            }
        }
    }

    // 3. Apply added/modified leaves (including directory -> leaf transitions).
    for (name, change) in &dirty.leaf_changes {
        if let Some(&(mode, oid)) = change.as_ref() {
            entries.insert(name.clone(), (mode, oid));
        }
    }

    if entries.is_empty() {
        return Ok(None);
    }

    let mut tree_entries = Vec::with_capacity(entries.len());
    for (name, (mode, oid)) in entries {
        tree_entries.push(TreeEntry { mode, name, oid });
    }
    let payload = Tree::new(tree_entries)?.encode()?;
    let oid = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Tree, payload))?;
    Ok(Some(oid))
}

fn compute_snapshot_policy_fp(format: arks_hash::ObjectFormat, policy: &SnapshotPolicy) -> u64 {
    // Deterministic FNV-1a 64-bit fingerprint over object format + stat/content normalization policy.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, b: u8| {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x0100_0000_01b3);
    };
    for &b in b"arks-snap-pol-v1" {
        mix(&mut h, b);
    }
    mix(
        &mut h,
        match format {
            arks_hash::ObjectFormat::Sha1 => 1,
            arks_hash::ObjectFormat::Sha256 => 2,
        },
    );
    mix(&mut h, u8::from(policy.respect_filemode));
    mix(&mut h, u8::from(policy.respect_symlinks));
    mix(&mut h, u8::from(policy.autocrlf));
    h
}

fn tree_mode_to_u32(mode: TreeMode) -> u32 {
    match mode {
        TreeMode::File => 0o100644,
        TreeMode::Executable => 0o100755,
        TreeMode::Symlink => 0o120000,
        TreeMode::Tree => 0o040000,
        TreeMode::Gitlink => 0o160000,
    }
}

fn tree_mode_from_u32(mode: u32) -> Option<TreeMode> {
    match mode {
        0o100644 => Some(TreeMode::File),
        0o100755 => Some(TreeMode::Executable),
        0o120000 => Some(TreeMode::Symlink),
        0o040000 => Some(TreeMode::Tree),
        0o160000 => Some(TreeMode::Gitlink),
        _ => None,
    }
}

fn persist_snapshot_dirstate(
    common_dir: &Path,
    workspace_id: &str,
    loaded_dirstate: Option<DirstateV2>,
    current_scan_ts_ns: u128,
    new_blob_cache: BTreeMap<String, CachedBlobEntry>,
) {
    if !is_kinetic_enabled(common_dir) {
        return;
    }
    if let Some(ref existing) = loaded_dirstate {
        let bin_exists = crate::format::workspaces_dir(common_dir)
            .join(format!("{workspace_id}.dirstate.bin"))
            .is_file();
        if bin_exists
            && existing.version == DirstateV2::FORMAT_VERSION
            && existing.blob_scan_ts_ns != 0
            && current_scan_ts_ns >= existing.blob_scan_ts_ns
            && (existing.scan_ts_ns == 0 || current_scan_ts_ns >= existing.scan_ts_ns)
            && existing.blob_cache == new_blob_cache
        {
            let racy_cutoff = existing
                .blob_scan_ts_ns
                .saturating_sub(existing.racy_window_ns);
            let all_strictly_outside_racy = existing
                .blob_cache
                .values()
                .all(|e| e.mtime_ns < racy_cutoff && e.ctime_ns < racy_cutoff);
            if all_strictly_outside_racy {
                return;
            }
        }
    }
    let mut ds = loaded_dirstate.unwrap_or_default();
    if ds.version > DirstateV2::FORMAT_VERSION {
        ds = DirstateV2::default();
    }
    let root_is_empty = ds.root.files.is_empty() && ds.root.subdirs.is_empty();
    if root_is_empty {
        ds.scan_ts_ns = current_scan_ts_ns;
        ds.version = DirstateV2::FORMAT_VERSION;
    }
    ds.blob_scan_ts_ns = current_scan_ts_ns;
    ds.blob_cache = new_blob_cache;
    let _ = ds.save(common_dir, workspace_id);
}

fn preserve_sparse_skip_worktree(
    repo: &Repository,
    oid_kind: OidKind,
    prev_files: &BTreeMap<String, (TreeMode, Oid)>,
    new_flat: &mut BTreeMap<String, (TreeMode, Oid)>,
) {
    const CE_SKIP_WORKTREE: u16 = 0x4000;
    let Ok(index) = arks_index::Index::read_path(&repo.index_path(), oid_kind) else {
        return;
    };
    for entry in &index.entries {
        if entry.stage() != 0
            || !entry
                .flags_extended
                .is_some_and(|f| (f & CE_SKIP_WORKTREE) != 0)
        {
            continue;
        }
        if entry.path.ends_with('/') {
            // Cone-mode sparse directory entry (`040000` tree with trailing `/`): preserve all
            // prior tracked files beneath this excluded directory unless the working tree
            // explicitly materialized a conflicting file or directory entry.
            let prefix = entry.path.as_str();
            for (prev_path, &(mode, oid)) in
                prev_files.range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
            {
                if !prev_path.starts_with(prefix) {
                    break;
                }
                if !has_path_collision(new_flat, prev_path) {
                    new_flat.insert(prev_path.clone(), (mode, oid));
                }
            }
        } else if !has_path_collision(new_flat, &entry.path)
            && let Some(&(mode, oid)) = prev_files.get(&entry.path)
        {
            new_flat.insert(entry.path.clone(), (mode, oid));
        }
    }
}

/// Return `true` when `path` is already present in `flat` OR collides as an ancestor/descendant
/// file-vs-directory entry with any path already present in `flat`.
fn has_path_collision(flat: &BTreeMap<String, (TreeMode, Oid)>, path: &str) -> bool {
    if flat.contains_key(path) {
        return true;
    }
    for (idx, byte) in path.bytes().enumerate() {
        if byte == b'/' && flat.contains_key(&path[..idx]) {
            return true;
        }
    }
    let dir_prefix = format!("{path}/");
    has_key_with_prefix_map(flat, &dir_prefix)
}

fn has_key_with_prefix_map<V>(map: &BTreeMap<String, V>, prefix: &str) -> bool {
    map.range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
        .next()
        .is_some_and(|(k, _)| k.starts_with(prefix))
}

fn has_key_with_prefix_set(set: &BTreeSet<String>, prefix: &str) -> bool {
    set.range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
        .next()
        .is_some_and(|k| k.starts_with(prefix))
}

fn preserve_unresolved_conflicts(
    repo: &Repository,
    kstore: &KineticStore,
    conflict_ref: Option<&str>,
    prev_files: &BTreeMap<String, (TreeMode, Oid)>,
    new_flat: &BTreeMap<String, (TreeMode, Oid)>,
) -> Result<Option<ConflictManifest>, KineticError> {
    let Some(cid) = conflict_ref else {
        return Ok(None);
    };
    let manifest = match kstore.get_conflict_manifest(cid) {
        Ok(m) => m,
        Err(KineticError::NotFound(_)) => return Ok(None),
        Err(err) => return Err(err),
    };

    let mut remaining = Vec::new();
    for pc in manifest.paths {
        let new_entry = new_flat.get(&pc.path).copied();
        let prev_entry = prev_files.get(&pc.path).copied();
        let still_conflicted = match new_entry {
            Some((TreeMode::File | TreeMode::Executable, new_oid)) => {
                // Still conflicted if unchanged from the previous conflicted snapshot
                // (covers non-text conflicts and untouched diff3 files without a redundant ODB read),
                // or if the modified file still contains diff3 conflict markers.
                prev_entry == new_entry
                    || repo
                        .get_object(&new_oid)
                        .ok()
                        .is_some_and(|raw| has_diff3_markers(&raw.payload))
            }
            // Symlink (`120000`) or Gitlink (`160000`): never scan symlink target paths or
            // submodule OIDs for diff3 text markers; resolves cleanly on any mode/target/OID
            // change (including `file -> symlink`, `dir -> symlink`, or link target edit).
            Some(_) => prev_entry == new_entry,
            None => {
                // Handle file/dir conflicts where algebraic merge materialized the directory
                // side (`<path>/...` entries exist instead of a direct `<path>` blob entry),
                // as well as deletion resolution of a previously-present file or directory.
                let dir_prefix = format!("{}/", pc.path);
                let new_sub: Vec<(&String, &(TreeMode, Oid))> = new_flat
                    .range::<str, _>((Bound::Included(dir_prefix.as_str()), Bound::Unbounded))
                    .take_while(|(k, _)| k.starts_with(&dir_prefix))
                    .collect();
                let prev_sub: Vec<(&String, &(TreeMode, Oid))> = prev_files
                    .range::<str, _>((Bound::Included(dir_prefix.as_str()), Bound::Unbounded))
                    .take_while(|(k, _)| k.starts_with(&dir_prefix))
                    .collect();
                if new_sub.is_empty() {
                    // Resolved when a previously-present file or directory was deleted;
                    // preserved only if the conflict materialized as absent and remains absent.
                    prev_entry.is_none() && prev_sub.is_empty()
                } else {
                    new_sub == prev_sub
                }
            }
        };
        if still_conflicted {
            remaining.push(pc);
        }
    }

    if remaining.is_empty() {
        Ok(None)
    } else {
        Ok(Some(ConflictManifest {
            root_tree_expr: manifest.root_tree_expr,
            paths: remaining,
        }))
    }
}

fn has_diff3_markers(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut has_start = false;
    let mut has_end = false;
    for line in text.lines() {
        if line.starts_with("<<<<<<< ") || line == "<<<<<<<" {
            has_start = true;
        } else if line.starts_with(">>>>>>> ") || line == ">>>>>>>" {
            has_end = true;
        }
        if has_start && has_end {
            return true;
        }
    }
    false
}

/// Resolve the checked-out `HEAD` commit OID of an initialized submodule directory,
/// supporting both embedded `.git/` directories and `.git` gitdir pointer files.
pub fn resolve_submodule_head(sub_dir: &Path, expected_oid_kind: OidKind) -> Option<Oid> {
    let dot_git = sub_dir.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        arks_repo::parse_gitdir_file(&content, sub_dir).ok()?
    } else {
        return None;
    };
    let head = Repository::open(&git_dir).ok()?.head_oid().ok()?;
    if head.kind() != expected_oid_kind {
        return None;
    }
    Some(head)
}

fn is_valid_submodule_gitdir(dir: &Path) -> bool {
    dir.is_dir() && dir.join("HEAD").is_file() && dir.join("objects").is_dir()
}

/// Resolve the submodule's Git repository directory from an active worktree entry or
/// `.git/modules/<subpath>` storage (including nested submodule paths).
pub fn resolve_submodule_gitdir(
    common_dir: &Path,
    work_tree: Option<&Path>,
    subpath: &str,
) -> Option<PathBuf> {
    if let Some(wt) = work_tree {
        let sub_wt = wt.join(subpath);
        let dot_git = sub_wt.join(".git");
        if is_valid_submodule_gitdir(&dot_git) {
            return Some(dot_git);
        }
        if dot_git.is_file()
            && let Ok(content) = fs::read_to_string(&dot_git)
            && let Ok(resolved) = arks_repo::parse_gitdir_file(&content, &sub_wt)
            && is_valid_submodule_gitdir(&resolved)
        {
            return Some(resolved);
        }
    }

    let direct_module = common_dir.join("modules").join(subpath);
    if is_valid_submodule_gitdir(&direct_module) {
        return Some(direct_module);
    }

    // Fallback for nested submodules stored under `<common>/modules/<a>/modules/<b>`.
    let mut nested = common_dir.to_path_buf();
    for seg in subpath.split('/').filter(|s| !s.is_empty()) {
        nested = nested.join("modules").join(seg);
    }
    is_valid_submodule_gitdir(&nested).then_some(nested)
}

/// Return `true` iff `older` is reachable as an ancestor of (or equal to) `newer`
/// inside the initialized submodule at `subpath`. Fails closed (`false`) if the
/// submodule is uninitialized or either commit cannot be traversed.
pub fn is_submodule_commit_ancestor(
    common_dir: &Path,
    work_tree: Option<&Path>,
    subpath: &str,
    older: &Oid,
    newer: &Oid,
) -> bool {
    if older == newer {
        return true;
    }
    let Some(sub_gitdir) = resolve_submodule_gitdir(common_dir, work_tree, subpath) else {
        return false;
    };
    let Ok(sub_repo) = Repository::open(&sub_gitdir) else {
        return false;
    };
    const MAX_VISITED: usize = 100_000;
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    queue.push_back(*newer);
    visited.insert(*newer);

    while let Some(cur) = queue.pop_front() {
        let Ok(raw) = sub_repo.get_object(&cur) else {
            return false;
        };
        let Ok(commit) = Commit::decode(&raw.payload) else {
            return false;
        };
        for parent in commit.parents {
            if &parent == older {
                return true;
            }
            if visited.len() < MAX_VISITED && visited.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    false
}

struct WalkCtx<'a> {
    repo: &'a mut Repository,
    format: arks_hash::ObjectFormat,
    oid_kind: OidKind,
    prev_files: &'a BTreeMap<String, (TreeMode, Oid)>,
    prev_blob_cache: Option<&'a BTreeMap<String, CachedBlobEntry>>,
    prev_blob_scan_ts_ns: u128,
    current_scan_ts_ns: u128,
    racy_window_ns: u128,
    clock_jumped_back: bool,
    policy_fp: u64,
    policy: &'a SnapshotPolicy,
    registered_ws_rels: &'a BTreeSet<String>,
    out: &'a mut BTreeMap<String, (TreeMode, Oid)>,
    new_blob_cache: &'a mut BTreeMap<String, CachedBlobEntry>,
    oversized: &'a mut Vec<OversizedFile>,
    secrets: &'a mut Vec<SecretFinding>,
    pending_misses: &'a mut Vec<CacheMissTask>,
}

fn collect_registered_workspace_rels(repo: &Repository, work_tree: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let wt_canon = fs::canonicalize(work_tree).unwrap_or_else(|_| work_tree.to_path_buf());
    if let Ok(records) = crate::cow_ws::list_workspace_records(repo.common_dir()) {
        for rec in records {
            if let Some(ref raw_root) = rec.root_path {
                let p = Path::new(raw_root);
                let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                if let Ok(rel) = canon.strip_prefix(&wt_canon) {
                    let s = rel.to_string_lossy().replace('\\', "/");
                    let trimmed = s.trim_matches('/');
                    if !trimmed.is_empty() {
                        out.insert(trimmed.to_string());
                    }
                }
            }
        }
    }
    out
}

fn walk_work_tree(
    ctx: &mut WalkCtx<'_>,
    dir: &Path,
    prefix: &str,
    ignore_rules: &mut Vec<IgnoreRule>,
    parent_ignored: bool,
) -> Result<(), KineticError> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" {
            continue;
        }
        let full = entry.path();
        let rel = if prefix.is_empty() {
            name_str.into_owned()
        } else {
            let mut s = String::with_capacity(prefix.len() + 1 + name_str.len());
            s.push_str(prefix);
            s.push('/');
            s.push_str(&name_str);
            s
        };

        let meta = fs::symlink_metadata(&full)?;
        let is_dir = meta.file_type().is_dir();

        // Submodule / nested Git repository boundary (`160000` gitlink preservation):
        // NEVER recurse into a directory that has a `.git` entry or was a Gitlink in `prev_files`,
        // and NEVER look up submodule OIDs in the superproject ODB.
        if is_dir {
            if ctx.registered_ws_rels.contains(&rel) {
                continue;
            }
            let is_prev_gitlink = matches!(ctx.prev_files.get(&rel), Some((TreeMode::Gitlink, _)));
            let has_dot_git = fs::symlink_metadata(full.join(".git")).is_ok();
            if is_prev_gitlink || has_dot_git {
                let explicitly_tracked = ctx.policy.explicitly_tracked.contains(&rel);
                if !is_prev_gitlink
                    && !explicitly_tracked
                    && (parent_ignored || is_ignored_path(&rel, true, ignore_rules))
                {
                    continue;
                }
                let resolved_head = if has_dot_git {
                    resolve_submodule_head(&full, ctx.oid_kind)
                } else {
                    None
                };
                if let Some(sub_oid) = resolved_head {
                    ctx.out.insert(rel, (TreeMode::Gitlink, sub_oid));
                } else if let Some(&(TreeMode::Gitlink, prev_oid)) = ctx.prev_files.get(&rel) {
                    ctx.out.insert(rel, (TreeMode::Gitlink, prev_oid));
                }
                continue;
            }
        }

        if is_dir {
            let dir_prefix = format!("{rel}/");
            let has_tracked_descendant = has_key_with_prefix_map(ctx.prev_files, &dir_prefix)
                || has_key_with_prefix_set(&ctx.policy.explicitly_tracked, &dir_prefix);
            let dir_ignored = parent_ignored || is_ignored_path(&rel, true, ignore_rules);
            if dir_ignored
                && !has_tracked_descendant
                && !ctx.policy.explicitly_tracked.contains(&rel)
            {
                continue;
            }
            let saved_len = ignore_rules.len();
            // Per gitignore(5), files inside an excluded parent directory cannot be re-included;
            // only load nested `.gitignore` when this directory itself is not excluded, and pass
            // `dir_ignored` downward so untracked siblings of tracked descendants stay ignored.
            if !dir_ignored {
                append_ignore_file(&full.join(".gitignore"), &rel, ignore_rules);
            }
            walk_work_tree(ctx, &full, &rel, ignore_rules, dir_ignored)?;
            ignore_rules.truncate(saved_len);
            continue;
        }

        let already_tracked =
            ctx.prev_files.contains_key(&rel) || ctx.policy.explicitly_tracked.contains(&rel);

        if meta.file_type().is_symlink() {
            if !already_tracked && (parent_ignored || is_ignored_path(&rel, false, ignore_rules)) {
                continue;
            }
            if ctx.policy.respect_symlinks {
                let target_bytes = read_link_target_bytes(&full)?;
                let oid = ctx
                    .repo
                    .store_mut()
                    .put(ctx.format, &RawObject::new(ObjectKind::Blob, target_bytes))?;
                ctx.out.insert(rel, (TreeMode::Symlink, oid));
            } else {
                let bytes = match fs::metadata(&full) {
                    Ok(target_meta) if target_meta.is_file() => {
                        let size = target_meta.len();
                        if !already_tracked && size > ctx.policy.max_file_bytes {
                            ctx.oversized.push(OversizedFile {
                                path: rel,
                                bytes: size,
                                limit_bytes: ctx.policy.max_file_bytes,
                            });
                            continue;
                        }
                        fs::read(&full)?
                    }
                    _ => read_link_target_bytes(&full)?,
                };
                if !already_tracked && let Some(rule) = detect_secret(&rel, &bytes) {
                    let blocked = ctx.policy.secret_guard == SecretGuardMode::Block;
                    ctx.secrets.push(SecretFinding {
                        path: rel.clone(),
                        rule,
                        blocked,
                    });
                    if blocked {
                        continue;
                    }
                }
                let oid = ctx
                    .repo
                    .store_mut()
                    .put(ctx.format, &RawObject::new(ObjectKind::Blob, bytes))?;
                ctx.out.insert(rel, (TreeMode::File, oid));
            }
        } else if meta.file_type().is_file() {
            if !already_tracked && (parent_ignored || is_ignored_path(&rel, false, ignore_rules)) {
                continue;
            }
            let size = meta.len();
            // Safety Gate 1: Size Fence for untracked files.
            if !already_tracked && size > ctx.policy.max_file_bytes {
                ctx.oversized.push(OversizedFile {
                    path: rel,
                    bytes: size,
                    limit_bytes: ctx.policy.max_file_bytes,
                });
                continue;
            }

            let mt = dirstate_v2::mtime_ns(&meta);
            let ct = dirstate_v2::ctime_ns(&meta);
            let (ino, dev) = dirstate_v2::stat_ino_dev(&meta);
            let exec = dirstate_v2::is_executable(&meta);

            // Fast path: tracked regular file with settled matching stat identity, policy
            // fingerprint, and defense-in-depth `prev_files` match skips `fs::read` + ODB `put`.
            if let Some(&(prev_mode, prev_oid)) = ctx.prev_files.get(&rel)
                && let Some(cached) = ctx.prev_blob_cache.and_then(|c| c.get(&rel))
                && cached.policy_fp == ctx.policy_fp
                && cached.kind == DirstateEntryKind::Regular
                && cached.size == size
                && cached.mtime_ns == mt
                && cached.ctime_ns == ct
                && cached.ino == ino
                && cached.dev == dev
                && cached.executable == exec
                && !ctx.clock_jumped_back
                && !dirstate_v2::is_stat_racy_for_window(
                    mt,
                    ct,
                    ctx.prev_blob_scan_ts_ns,
                    ctx.current_scan_ts_ns,
                    ctx.racy_window_ns,
                )
                && tree_mode_from_u32(cached.mode) == Some(prev_mode)
                && Oid::from_hex(&cached.oid_hex).ok() == Some(prev_oid)
            {
                ctx.new_blob_cache.insert(rel.clone(), cached.clone());
                ctx.out.insert(rel, (prev_mode, prev_oid));
                continue;
            }

            let mode = if !ctx.policy.respect_symlinks
                && matches!(ctx.prev_files.get(&rel), Some((TreeMode::Symlink, _)))
            {
                TreeMode::Symlink
            } else if ctx.policy.respect_filemode {
                detect_file_mode(&meta)
            } else {
                match ctx.prev_files.get(&rel) {
                    Some(&(TreeMode::Executable, _)) => TreeMode::Executable,
                    _ => TreeMode::File,
                }
            };
            let prev_oid = ctx.prev_files.get(&rel).map(|(_, oid)| *oid);
            let prev_regular_oid = ctx
                .prev_files
                .get(&rel)
                .filter(|(pm, _)| matches!(pm, TreeMode::File | TreeMode::Executable))
                .map(|(_, oid)| *oid);
            ctx.pending_misses.push(CacheMissTask {
                rel,
                full,
                already_tracked,
                size,
                mt,
                ct,
                ino,
                dev,
                exec,
                mode,
                prev_oid,
                prev_regular_oid,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
