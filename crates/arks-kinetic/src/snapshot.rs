//! `K-Flow` Guarded Auto-Snapshotting with Three Safety Gates:
//! 1. Size Fence (`10 MiB` default): refuses auto-tracking oversized untracked files.
//! 2. Secret Quarantine: blocks/quarantines untracked `.env*`, private keys, and token files
//!    before they ever touch `.git/objects/`.
//! 3. Build-System HEAD Stabilization: records working-copy snapshots in `.git/arks/kinetic/journal`
//!    without churning `.git/HEAD` or `.git/index`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.1.

use crate::absorb::{flatten_tree_with_mode, write_flat_tree};
use crate::atomic::now_ms;
use crate::conflict::ConflictManifest;
use crate::dirstate_v2::{self, CachedBlobEntry, DirstateEntryKind, DirstateV2};
use crate::envelope::{ChangeUid, MutationCause, MutationEdge, Visibility};
use crate::error::KineticError;
use crate::format::is_kinetic_enabled;
use crate::journal::WorkspaceView;
use crate::store::{KineticCommitSpec, KineticStore};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Bound;
use std::path::{Component, Path, PathBuf};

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

/// Inspect a repository-relative path and optional content prefix for high-precision secret signals.
pub fn detect_secret(rel_path: &str, content: &[u8]) -> Option<String> {
    let fname = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let lower_name = fname.to_ascii_lowercase();

    // 1. High-precision secret filenames (allowing benign example/template variants).
    let is_env_template = lower_name.ends_with(".example")
        || lower_name.ends_with(".sample")
        || lower_name.ends_with(".template");
    if !is_env_template && (lower_name == ".env" || lower_name.starts_with(".env.")) {
        return Some("dotenv-secret-file".into());
    }
    if matches!(
        lower_name.as_str(),
        "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa" | "credentials.json"
    ) || lower_name.ends_with(".pem")
        || lower_name.ends_with(".key")
    {
        return Some("private-key-or-credential-filename".into());
    }

    // 2. High-precision content signatures (inspect first 64 KiB for speed).
    let sample = &content[..content.len().min(65_536)];
    let text_opt = match std::str::from_utf8(sample) {
        Ok(s) => Some(s),
        Err(err) if err.error_len().is_none() => {
            std::str::from_utf8(&sample[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    };
    if let Some(text) = text_opt {
        if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
            return Some("pem-private-key-header".into());
        }
        if has_token_prefix(text, "ghp_", 20) || has_token_prefix(text, "github_pat_", 20) {
            return Some("github-personal-access-token".into());
        }
        if has_aws_access_key(text) {
            return Some("aws-access-key-id".into());
        }
        if has_token_prefix(text, "xoxb-", 12) || has_token_prefix(text, "xoxp-", 12) {
            return Some("slack-token".into());
        }
        if lower_name == ".npmrc" && text.contains("_authToken=") {
            return Some("npmrc-auth-token".into());
        }
    }
    None
}

fn has_token_prefix(text: &str, prefix: &str, min_tail_len: usize) -> bool {
    let mut rest = text;
    while let Some(pos) = rest.find(prefix) {
        let after = &rest[pos + prefix.len()..];
        let run = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            .count();
        if run >= min_tail_len {
            return true;
        }
        rest = after;
    }
    false
}

fn has_aws_access_key(text: &str) -> bool {
    let mut rest = text;
    while let Some(pos) = rest.find("AKIA") {
        let after = &rest[pos + 4..];
        if after.len() >= 16
            && after.as_bytes()[..16]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return true;
        }
        rest = after;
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
    let mut new_flat: BTreeMap<String, (TreeMode, Oid)> = BTreeMap::new();
    let mut new_blob_cache: BTreeMap<String, CachedBlobEntry> = BTreeMap::new();
    let mut oversized_skipped = Vec::new();
    let mut secret_findings = Vec::new();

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
            out: &mut new_flat,
            new_blob_cache: &mut new_blob_cache,
            oversized: &mut oversized_skipped,
            secrets: &mut secret_findings,
        };
        walk_work_tree(&mut walk_ctx, work_tree, "", &mut ignore_rules, false)?;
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

        // Amend current draft revision ONLY when it has an explicit persisted Draft envelope;
        // never silently amend stock-Git commits! Otherwise spawn a new draft child.
        let env = kstore.get_or_synth_envelope(repo, &coid)?;
        let is_draft = kstore.is_explicit_draft(&coid)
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

#[derive(Debug, Clone)]
struct IgnoreRule {
    /// Directory relative to worktree root where the `.gitignore` lives (`""` for root / info/exclude).
    base_dir: String,
    pattern: String,
    negated: bool,
    dir_only: bool,
    anchored: bool,
}

fn load_initial_ignore_rules(repo: &Repository, work_tree: &Path) -> Vec<IgnoreRule> {
    let mut rules = Vec::new();
    // Lowest precedence per gitignore(5): `core.excludesFile` (or XDG default).
    if let Some(excludes_path) = resolve_excludes_file_path(repo, work_tree) {
        append_ignore_file(&excludes_path, "", &mut rules);
    }
    let common_exclude = repo.common_dir().join("info").join("exclude");
    append_ignore_file(&common_exclude, "", &mut rules);
    if repo.git_dir() != repo.common_dir() {
        let private_exclude = repo.git_dir().join("info").join("exclude");
        append_ignore_file(&private_exclude, "", &mut rules);
    }
    append_ignore_file(&work_tree.join(".gitignore"), "", &mut rules);
    rules
}

fn env_var_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home_dir() -> Option<PathBuf> {
    env_var_path("HOME").or_else(|| env_var_path("USERPROFILE"))
}

fn resolve_excludes_file_path(repo: &Repository, work_tree: &Path) -> Option<PathBuf> {
    let configured = read_effective_core_excludes_file(repo);
    resolve_excludes_file_value(
        configured.as_deref(),
        work_tree,
        env_var_path("XDG_CONFIG_HOME").as_deref(),
        home_dir().as_deref(),
    )
}

fn join_rel_normalized(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for comp in rel.split(['/', '\\']) {
        match comp {
            "" | "." => {}
            ".." => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            normal => out.push(normal),
        }
    }
    out
}

fn resolve_excludes_file_value(
    configured: Option<&str>,
    work_tree: &Path,
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = configured {
        let val = raw.trim();
        if val.is_empty() {
            // Explicitly setting `core.excludesFile = ""` disables global excludes.
            return None;
        }
        if let Some(rest) = val.strip_prefix("~/").or_else(|| {
            if cfg!(windows) {
                val.strip_prefix("~\\")
            } else {
                None
            }
        }) {
            return home.map(|h| join_rel_normalized(h, rest));
        }
        if val == "~" || val.starts_with('~') {
            // Refuse unresolved `~` / `~user` forms rather than misinterpreting as relative.
            return None;
        }
        let path = PathBuf::from(val);
        return Some(if path.is_absolute() {
            path
        } else {
            join_rel_normalized(work_tree, val)
        });
    }

    // Default per gitignore(5): `$XDG_CONFIG_HOME/git/ignore` or `$HOME/.config/git/ignore`.
    if let Some(xdg) = xdg_config_home {
        return Some(xdg.join("git").join("ignore"));
    }
    home.map(|h| h.join(".config").join("git").join("ignore"))
}

fn read_effective_core_excludes_file(repo: &Repository) -> Option<String> {
    let mut val: Option<String> = None;

    // 1. Global Git config (`$GIT_CONFIG_GLOBAL` replaces XDG + `~/.gitconfig`).
    if let Some(global_override) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if !global_override.is_empty()
            && let Some(found) = read_core_excludes_file_from_path(Path::new(&global_override))
        {
            val = Some(found);
        }
    } else {
        let xdg_cfg = env_var_path("XDG_CONFIG_HOME")
            .map(|x| x.join("git").join("config"))
            .or_else(|| home_dir().map(|h| h.join(".config").join("git").join("config")));
        if let Some(p) = xdg_cfg
            && let Some(found) = read_core_excludes_file_from_path(&p)
        {
            val = Some(found);
        }
        if let Some(h) = home_dir()
            && let Some(found) = read_core_excludes_file_from_path(&h.join(".gitconfig"))
        {
            val = Some(found);
        }
    }

    // 2. Repository-local config (`$GIT_COMMON_DIR/config`, then optional worktree overlay).
    if let Some(found) = read_core_excludes_file_from_path(&repo.common_dir().join("config")) {
        val = Some(found);
    }
    let wt_cfg = repo.git_dir().join("config.worktree");
    if wt_cfg.is_file()
        && let Some(found) = read_core_excludes_file_from_path(&wt_cfg)
    {
        val = Some(found);
    }

    // 3. Environment config overrides (`GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_i` / `GIT_CONFIG_VALUE_i`).
    if let Some(count) = std::env::var("GIT_CONFIG_COUNT")
        .ok()
        .and_then(|c| c.trim().parse::<usize>().ok())
    {
        for i in 0..count {
            let Ok(k) = std::env::var(format!("GIT_CONFIG_KEY_{i}")) else {
                continue;
            };
            if k.trim().eq_ignore_ascii_case("core.excludesfile")
                && let Ok(v) = std::env::var(format!("GIT_CONFIG_VALUE_{i}"))
            {
                val = Some(v);
            }
        }
    }

    val
}

fn read_core_excludes_file_from_path(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    parse_core_excludes_file_from_text(&text)
}

fn parse_core_excludes_file_from_text(text: &str) -> Option<String> {
    let mut in_core = false;
    let mut found: Option<String> = None;
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i].trim_start_matches('\u{feff}');
        i += 1;
        let mut rest = raw.trim_start();
        if rest.is_empty() || rest.starts_with('#') || rest.starts_with(';') {
            continue;
        }
        if let Some(after_open) = rest.strip_prefix('[') {
            let Some(close_idx) = find_section_close(after_open) else {
                in_core = false;
                continue;
            };
            let header = after_open[..close_idx].trim();
            in_core = header.eq_ignore_ascii_case("core");
            rest = after_open[close_idx + 1..].trim_start();
            if rest.is_empty() || rest.starts_with('#') || rest.starts_with(';') {
                continue;
            }
        }
        if !in_core {
            continue;
        }
        let name_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        if !name.eq_ignore_ascii_case("excludesfile") {
            continue;
        }
        let after_name = rest[name_end..].trim_start();
        let Some(val_src) = after_name.strip_prefix('=') else {
            continue;
        };
        let mut logical = val_src.trim_end_matches('\r').to_string();
        while ends_with_unescaped_backslash(&logical) && i < lines.len() {
            logical.pop();
            logical.push_str(lines[i].trim_end_matches('\r'));
            i += 1;
        }
        if let Some(parsed) = parse_git_config_value(&logical) {
            found = Some(parsed);
        }
    }
    found
}

fn find_section_close(after_open: &str) -> Option<usize> {
    let mut in_quote = false;
    let mut escaped = false;
    for (idx, ch) in after_open.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quote => escaped = true,
            '"' => in_quote = !in_quote,
            ']' if !in_quote => return Some(idx),
            _ => {}
        }
    }
    None
}

fn ends_with_unescaped_backslash(s: &str) -> bool {
    s.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
}

fn parse_git_config_value(src: &str) -> Option<String> {
    let mut out = String::new();
    let mut in_quote = false;
    let mut pending_ws = String::new();
    let mut started = false;
    let mut chars = src.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                in_quote = !in_quote;
                started = true;
            }
            '\\' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                started = true;
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('b') => {
                        out.pop();
                    }
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('\n') => {}
                    Some(_) => return None,
                    None => {}
                }
            }
            '#' | ';' if !in_quote => break,
            c if c.is_whitespace() && !in_quote => {
                if started {
                    pending_ws.push(c);
                }
            }
            c => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                out.push(c);
                started = true;
            }
        }
    }
    if in_quote {
        return None;
    }
    Some(out)
}

fn append_ignore_file(path: &Path, base_dir: &str, out: &mut Vec<IgnoreRule>) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    for raw_line in text.lines() {
        if let Some(rule) = parse_ignore_rule(raw_line, base_dir) {
            out.push(rule);
        }
    }
}

fn parse_ignore_rule(raw_line: &str, base_dir: &str) -> Option<IgnoreRule> {
    let line = raw_line.trim_end_matches('\r');
    let line = trim_unescaped_trailing_spaces(line);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }

    let (negated, rest) = if let Some(stripped) = line.strip_prefix('!') {
        (true, stripped)
    } else if line.starts_with("\\!") || line.starts_with("\\#") {
        (false, &line[1..])
    } else {
        (false, line)
    };

    if rest.is_empty() {
        return None;
    }

    let (dir_only, trimmed) = match rest.strip_suffix('/') {
        Some(s) => (true, s),
        None => (false, rest),
    };
    if trimmed.is_empty() {
        return None;
    }

    let anchored = trimmed.contains('/');
    let pattern = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if pattern.is_empty() {
        return None;
    }

    Some(IgnoreRule {
        base_dir: base_dir.to_string(),
        pattern: pattern.to_string(),
        negated,
        dir_only,
        anchored,
    })
}

fn trim_unescaped_trailing_spaces(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == b' ' {
        let mut bs = 0usize;
        let mut i = end - 1;
        while i > 0 && bytes[i - 1] == b'\\' {
            bs += 1;
            i -= 1;
        }
        if bs % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &s[..end]
}

fn is_ignored_path(rel: &str, is_dir: bool, rules: &[IgnoreRule]) -> bool {
    let mut ignored = false;
    for rule in rules {
        if rule.dir_only && !is_dir {
            continue;
        }
        let sub_rel = if rule.base_dir.is_empty() {
            rel
        } else if let Some(rest) = rel.strip_prefix(&rule.base_dir) {
            if let Some(after_slash) = rest.strip_prefix('/') {
                after_slash
            } else {
                continue;
            }
        } else {
            continue;
        };

        let matched = if rule.anchored {
            gitignore_glob_match(&rule.pattern, sub_rel)
        } else {
            let basename = sub_rel.rsplit('/').next().unwrap_or(sub_rel);
            segment_glob_match(&rule.pattern, basename)
        };
        if matched {
            ignored = !rule.negated;
        }
    }
    ignored
}

fn gitignore_glob_match(pattern: &str, path: &str) -> bool {
    let p_segs: Vec<&str> = pattern.split('/').collect();
    let t_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if p_segs.is_empty() {
        return t_segs.is_empty();
    }
    let pn = p_segs.len();
    let tn = t_segs.len();
    let trailing_doublestar = p_segs.last() == Some(&"**") && pn > 1;

    // dp[pi][ti] = whether p_segs[pi..] matches t_segs[ti..].
    let mut dp = vec![vec![false; tn + 1]; pn + 1];
    dp[pn][tn] = true;

    for pi in (0..pn).rev() {
        let is_ds = p_segs[pi] == "**";
        for ti in (0..=tn).rev() {
            if is_ds {
                if trailing_doublestar && pi == pn - 1 {
                    // `foo/**` matches everything strictly inside `foo/` (>= 1 segment).
                    dp[pi][ti] = ti < tn;
                } else {
                    let match_zero = dp[pi + 1][ti];
                    let match_more = ti < tn && dp[pi][ti + 1];
                    dp[pi][ti] = match_zero || match_more;
                }
            } else if ti < tn && segment_glob_match(p_segs[pi], t_segs[ti]) {
                dp[pi][ti] = dp[pi + 1][ti + 1];
            }
        }
    }
    dp[0][0]
}

fn segment_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut memo: Vec<Vec<Option<bool>>> = vec![vec![None; t.len() + 1]; p.len() + 1];
    seg_match_rec(&p, &t, 0, 0, &mut memo)
}

fn seg_match_rec(
    p: &[char],
    t: &[char],
    pi: usize,
    ti: usize,
    memo: &mut [Vec<Option<bool>>],
) -> bool {
    if let Some(cached) = memo[pi][ti] {
        return cached;
    }
    let ans = if pi == p.len() {
        ti == t.len()
    } else if p[pi] == '*' {
        seg_match_rec(p, t, pi + 1, ti, memo)
            || (ti < t.len() && seg_match_rec(p, t, pi, ti + 1, memo))
    } else if ti == t.len() {
        false
    } else if p[pi] == '?' {
        seg_match_rec(p, t, pi + 1, ti + 1, memo)
    } else if p[pi] == '[' {
        if let Some((matched, next_pi)) = match_char_class(p, pi, t[ti]) {
            matched && seg_match_rec(p, t, next_pi, ti + 1, memo)
        } else {
            t[ti] == '[' && seg_match_rec(p, t, pi + 1, ti + 1, memo)
        }
    } else if p[pi] == '\\' && pi + 1 < p.len() {
        t[ti] == p[pi + 1] && seg_match_rec(p, t, pi + 2, ti + 1, memo)
    } else {
        p[pi] == t[ti] && seg_match_rec(p, t, pi + 1, ti + 1, memo)
    };
    memo[pi][ti] = Some(ans);
    ans
}

fn match_char_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    if i >= p.len() {
        return None;
    }
    let negated = p[i] == '!' || p[i] == '^';
    if negated {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < p.len() {
        if p[i] == ']' && !first {
            return Some((if negated { !matched } else { matched }, i + 1));
        }
        first = false;
        let lo = if p[i] == '\\' && i + 1 < p.len() {
            i += 1;
            p[i]
        } else {
            p[i]
        };
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let (hi, next_i) = if p[i + 2] == '\\' && i + 3 < p.len() {
                (p[i + 3], i + 4)
            } else {
                (p[i + 2], i + 3)
            };
            if (lo..=hi).contains(&ch) {
                matched = true;
            }
            i = next_i;
        } else {
            if ch == lo {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

fn resolve_submodule_head(sub_dir: &Path, expected_oid_kind: OidKind) -> Option<Oid> {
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

#[cfg(unix)]
fn read_link_target_bytes(path: &Path) -> Result<Vec<u8>, std::io::Error> {
    use std::os::unix::ffi::OsStrExt;
    let target = fs::read_link(path)?;
    Ok(target.as_os_str().as_bytes().to_vec())
}

#[cfg(not(unix))]
fn read_link_target_bytes(path: &Path) -> Result<Vec<u8>, std::io::Error> {
    let target = fs::read_link(path)?;
    Ok(target.to_string_lossy().into_owned().into_bytes())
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
    out: &'a mut BTreeMap<String, (TreeMode, Oid)>,
    new_blob_cache: &'a mut BTreeMap<String, CachedBlobEntry>,
    oversized: &'a mut Vec<OversizedFile>,
    secrets: &'a mut Vec<SecretFinding>,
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

            let mut bytes = fs::read(&full)?;
            let orig_read_len = bytes.len() as u64;
            // Safety Gate 2: Secret Quarantine for untracked files.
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
            if ctx.policy.autocrlf
                && mode != TreeMode::Symlink
                && !bytes[..bytes.len().min(8000)].contains(&0)
                && bytes.windows(2).any(|w| w == b"\r\n")
            {
                let prev_had_crlf = ctx
                    .prev_files
                    .get(&rel)
                    .filter(|(pm, _)| matches!(pm, TreeMode::File | TreeMode::Executable))
                    .and_then(|(_, prev_oid)| ctx.repo.get_object(prev_oid).ok())
                    .is_some_and(|raw| raw.payload.windows(2).any(|w| w == b"\r\n"));
                if !prev_had_crlf {
                    bytes = strip_crlf_to_lf(&bytes);
                }
            }
            let oid = ctx
                .repo
                .store_mut()
                .put(ctx.format, &RawObject::new(ObjectKind::Blob, bytes))?;
            if orig_read_len == size {
                ctx.new_blob_cache.insert(
                    rel.clone(),
                    CachedBlobEntry {
                        oid_hex: oid.to_hex(),
                        mode: tree_mode_to_u32(mode),
                        policy_fp: ctx.policy_fp,
                        size,
                        mtime_ns: mt,
                        ctime_ns: ct,
                        ino,
                        dev,
                        kind: DirstateEntryKind::Regular,
                        executable: exec,
                    },
                );
            }
            ctx.out.insert(rel, (mode, oid));
        }
    }
    Ok(())
}

fn strip_crlf_to_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

#[cfg(unix)]
fn detect_file_mode(meta: &fs::Metadata) -> TreeMode {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 {
        TreeMode::Executable
    } else {
        TreeMode::File
    }
}

#[cfg(not(unix))]
fn detect_file_mode(_meta: &fs::Metadata) -> TreeMode {
    TreeMode::File
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conflict::{ConflictExpr, SameChangePolicy, merge_trees_algebraic};
    use crate::resolvers::ResolverRegistry;
    use arks_hash::ObjectFormat;
    use tempfile::TempDir;

    fn init_repo(dir: &Path) -> Repository {
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::create_dir_all(git_dir.join("info")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            git_dir.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\texcludesFile =\n",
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

    #[test]
    fn snapshot_never_silently_amends_stock_git_commit() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        fs::write(dir.path().join("a.txt"), b"v1\n").unwrap();
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"v1\n"),
            )
            .unwrap();
        let tree_bytes = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "a.txt".into(),
            oid: blob,
        }])
        .unwrap()
        .encode()
        .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree_bytes),
            )
            .unwrap();
        let stock_commit = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree: tree_oid,
                        parents: vec![],
                        author: sig(100),
                        committer: sig(100),
                        gpgsig: None,
                        message: "stock git commit\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &stock_commit, None)
            .unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();

        // Modify working tree and snapshot: MUST spawn a child draft commit, NEVER amend stock_commit.
        fs::write(dir.path().join("a.txt"), b"v2\n").unwrap();
        let policy = SnapshotPolicy::default();
        let rep1 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(101),
            &policy,
        )
        .unwrap();
        assert!(rep1.changed);
        let draft1_oid = Oid::from_hex(&rep1.commit_oid).unwrap();
        assert_ne!(draft1_oid, stock_commit);
        let draft1_commit = Commit::decode(&repo.get_object(&draft1_oid).unwrap().payload).unwrap();
        assert_eq!(draft1_commit.parents, vec![stock_commit]);
        assert_eq!(repo.head_oid().unwrap(), stock_commit);

        // Second working tree edit DOES amend the explicit draft1 commit (preserving ChangeUid).
        fs::write(dir.path().join("a.txt"), b"v3\n").unwrap();
        let rep2 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(102),
            &policy,
        )
        .unwrap();
        assert!(rep2.changed);
        assert_eq!(rep2.change_uid, rep1.change_uid);
        let draft2_commit = Commit::decode(
            &repo
                .get_object(&Oid::from_hex(&rep2.commit_oid).unwrap())
                .unwrap()
                .payload,
        )
        .unwrap();
        assert_eq!(draft2_commit.parents, vec![stock_commit]);
    }

    #[test]
    fn snapshot_preserves_submodules_without_recursing_or_storing_submodule_blobs() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        // Create an initialized submodule directory with its own `.git` and commit.
        let sub_dir = dir.path().join("vendor/sub");
        fs::create_dir_all(&sub_dir).unwrap();
        let mut sub_repo = init_repo(&sub_dir);
        fs::write(sub_dir.join("secret_inner.txt"), b"inside-submodule\n").unwrap();
        let sub_blob = sub_repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"inside-submodule\n"),
            )
            .unwrap();
        let sub_tree = sub_repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![TreeEntry {
                        mode: TreeMode::File,
                        name: "secret_inner.txt".into(),
                        oid: sub_blob,
                    }])
                    .unwrap()
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        let sub_commit = sub_repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree: sub_tree,
                        parents: vec![],
                        author: sig(50),
                        committer: sig(50),
                        gpgsig: None,
                        message: "sub init\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        sub_repo
            .refs_mut()
            .update("refs/heads/main", &sub_commit, None)
            .unwrap();

        // Also seed an uninitialized empty submodule dir tracked in prev_files.
        let empty_sub = dir.path().join("vendor/empty_sub");
        fs::create_dir_all(&empty_sub).unwrap();
        let empty_sub_oid = Oid::from_hex("2222222222222222222222222222222222222222").unwrap();
        fs::write(dir.path().join("root.txt"), b"root\n").unwrap();

        let mut init_flat = BTreeMap::new();
        let root_blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"root\n"),
            )
            .unwrap();
        init_flat.insert("root.txt".into(), (TreeMode::File, root_blob));
        init_flat.insert("vendor/sub".into(), (TreeMode::Gitlink, sub_commit));
        init_flat.insert(
            "vendor/empty_sub".into(),
            (TreeMode::Gitlink, empty_sub_oid),
        );
        let init_tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &init_flat).unwrap();

        let (base_oid, _) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: init_tree,
                    parents: vec![],
                    author: sig(100),
                    committer: sig(100),
                    message: "draft with submodules\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &base_oid, None)
            .unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();

        fs::write(dir.path().join("root.txt"), b"root-edited\n").unwrap();
        let rep = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(101),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        assert!(rep.changed);

        let snapped_tree = Oid::from_hex(&rep.tree_oid).unwrap();
        let flat = flatten_tree_with_mode(&repo, OidKind::Sha1, snapped_tree).unwrap();
        assert_eq!(
            flat.get("vendor/sub"),
            Some(&(TreeMode::Gitlink, sub_commit))
        );
        assert_eq!(
            flat.get("vendor/empty_sub"),
            Some(&(TreeMode::Gitlink, empty_sub_oid))
        );
        assert!(!flat.contains_key("vendor/sub/secret_inner.txt"));
        // Submodule inner blob must NOT have been written into superproject ODB.
        assert!(repo.get_object(&sub_blob).is_err());
    }

    #[test]
    fn snapshot_preserves_conflict_manifest_until_diff3_markers_resolved() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let mk_tree = |repo: &mut Repository, content: &[u8]| {
            let b = repo
                .store_mut()
                .put(
                    ObjectFormat::Sha1,
                    &RawObject::new(ObjectKind::Blob, content),
                )
                .unwrap();
            let mut m = BTreeMap::new();
            m.insert("conflict.txt".into(), (TreeMode::File, b));
            write_flat_tree(repo, ObjectFormat::Sha1, &m).unwrap()
        };
        let t_base = mk_tree(&mut repo, b"a\nbase\nc\n");
        let t_ours = mk_tree(&mut repo, b"a\nours\nc\n");
        let t_theirs = mk_tree(&mut repo, b"a\ntheirs\nc\n");

        let outcome = merge_trees_algebraic(
            repo.store_mut(),
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
        )
        .unwrap();
        let (c_conf, _) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: outcome.git_tree_oid,
                    parents: vec![],
                    author: sig(100),
                    committer: sig(100),
                    message: "conflicted draft\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: outcome.conflict_manifest,
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &c_conf, None)
            .unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();

        // Materialize conflicted blob to working tree and edit an unrelated file.
        let conf_flat = flatten_tree_with_mode(&repo, OidKind::Sha1, outcome.git_tree_oid).unwrap();
        let conf_bytes = repo
            .get_object(&conf_flat.get("conflict.txt").unwrap().1)
            .unwrap()
            .payload;
        fs::write(dir.path().join("conflict.txt"), &conf_bytes).unwrap();
        fs::write(dir.path().join("other.txt"), b"unrelated edit\n").unwrap();

        let rep1 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(101),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        let env1 = kstore
            .get_envelope(&Oid::from_hex(&rep1.commit_oid).unwrap())
            .unwrap()
            .unwrap();
        assert!(
            env1.has_conflicts(),
            "conflict manifest must be preserved while diff3 markers remain"
        );

        // Now resolve the diff3 markers cleanly and snapshot again.
        fs::write(dir.path().join("conflict.txt"), b"a\nresolved\nc\n").unwrap();
        let rep2 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(102),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        let env2 = kstore
            .get_envelope(&Oid::from_hex(&rep2.commit_oid).unwrap())
            .unwrap()
            .unwrap();
        assert!(
            !env2.has_conflicts(),
            "conflict manifest must clear once diff3 markers are resolved"
        );
    }

    #[test]
    fn snapshot_full_gitignore_and_policy_flags() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        fs::write(repo.common_dir().join("info/exclude"), b"excluded.txt\n").unwrap();
        fs::write(
            dir.path().join(".gitignore"),
            b"*.log\n!keep.log\n/root-only.txt\nout/\n**/cache/*.tmp\n",
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("sub/cache")).unwrap();
        fs::create_dir_all(dir.path().join("out")).unwrap();
        fs::write(dir.path().join("sub/.gitignore"), b"*.gen\n!allow.gen\n").unwrap();

        fs::write(dir.path().join("excluded.txt"), b"x").unwrap();
        fs::write(dir.path().join("drop.log"), b"x").unwrap();
        fs::write(dir.path().join("keep.log"), b"x").unwrap();
        fs::write(dir.path().join("root-only.txt"), b"x").unwrap();
        fs::write(dir.path().join("sub/root-only.txt"), b"x").unwrap();
        fs::write(dir.path().join("out/ignored.bin"), b"x").unwrap();
        fs::write(dir.path().join("sub/cache/a.tmp"), b"x").unwrap();
        fs::write(dir.path().join("sub/bad.gen"), b"x").unwrap();
        fs::write(dir.path().join("sub/allow.gen"), b"x").unwrap();

        let policy = SnapshotPolicy {
            respect_filemode: false,
            respect_symlinks: false,
            emit_change_id_trailer: false,
            ..SnapshotPolicy::default()
        };

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.path().join("script.sh");
            fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("keep.log", dir.path().join("sym.txt")).unwrap();
        }

        let rep = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(100),
            &policy,
        )
        .unwrap();
        let flat =
            flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep.tree_oid).unwrap())
                .unwrap();

        assert!(!flat.contains_key("excluded.txt"));
        assert!(!flat.contains_key("drop.log"));
        assert!(flat.contains_key("keep.log"));
        assert!(!flat.contains_key("root-only.txt"));
        assert!(flat.contains_key("sub/root-only.txt"));
        assert!(!flat.contains_key("out/ignored.bin"));
        assert!(!flat.contains_key("sub/cache/a.tmp"));
        assert!(!flat.contains_key("sub/bad.gen"));
        assert!(flat.contains_key("sub/allow.gen"));

        #[cfg(unix)]
        {
            // respect_filemode = false => new executable file stored as TreeMode::File
            assert_eq!(flat.get("script.sh").map(|(m, _)| *m), Some(TreeMode::File));
            // respect_symlinks = false => symlink stored as TreeMode::File
            assert_eq!(flat.get("sym.txt").map(|(m, _)| *m), Some(TreeMode::File));
        }

        // emit_change_id_trailer = false => no Arks-Change-Id trailer in commit message
        let snapped_commit = Commit::decode(
            &repo
                .get_object(&Oid::from_hex(&rep.commit_oid).unwrap())
                .unwrap()
                .payload,
        )
        .unwrap();
        assert!(!snapped_commit.message.contains("Arks-Change-Id:"));
    }

    #[test]
    fn snapshot_autocrlf_normalizes_text_but_preserves_binary_and_existing_crlf() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let format = repo.object_format();

        let lf_blob = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(ObjectKind::Blob, b"base\n".to_vec()),
            )
            .unwrap();
        let crlf_blob = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(ObjectKind::Blob, b"keep\r\n".to_vec()),
            )
            .unwrap();
        let bin_blob = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(ObjectKind::Blob, b"\x00\x01\r\n".to_vec()),
            )
            .unwrap();
        let mut init_files = BTreeMap::new();
        init_files.insert("base.txt".into(), (TreeMode::File, lf_blob));
        init_files.insert("keep_crlf.txt".into(), (TreeMode::File, crlf_blob));
        init_files.insert("data.bin".into(), (TreeMode::File, bin_blob));
        let init_tree = write_flat_tree(&mut repo, format, &init_files).unwrap();
        let c1 = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree: init_tree,
                        parents: vec![],
                        author: sig(10),
                        committer: sig(10),
                        gpgsig: None,
                        message: "base\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();

        // Simulate Windows Git checkout: base.txt gets CRLF on disk even though blob is LF.
        fs::write(dir.path().join("base.txt"), b"base\r\n").unwrap();
        fs::write(dir.path().join("keep_crlf.txt"), b"keep\r\n").unwrap();
        fs::write(dir.path().join("data.bin"), b"\x00\x01\r\n").unwrap();

        let policy = SnapshotPolicy {
            autocrlf: true,
            ..SnapshotPolicy::default()
        };
        let rep = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(20),
            &policy,
        )
        .unwrap();
        assert!(
            !rep.changed,
            "CRLF checkout of LF blob must not trigger spurious snapshot diff under core.autocrlf=true"
        );
        assert_eq!(rep.commit_oid, c1.to_hex());

        // Adding a new text file with CRLF normalizes it to LF while leaving keep_crlf.txt and data.bin untouched.
        fs::write(dir.path().join("new.txt"), b"hello\r\nworld\r\n").unwrap();
        let rep2 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(30),
            &policy,
        )
        .unwrap();
        assert!(rep2.changed);
        let flat2 =
            flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep2.tree_oid).unwrap())
                .unwrap();
        assert_eq!(
            repo.get_object(&flat2["new.txt"].1).unwrap().payload,
            b"hello\nworld\n"
        );
        assert_eq!(
            repo.get_object(&flat2["keep_crlf.txt"].1).unwrap().payload,
            b"keep\r\n"
        );
        assert_eq!(
            repo.get_object(&flat2["data.bin"].1).unwrap().payload,
            b"\x00\x01\r\n"
        );
    }

    #[test]
    fn snapshot_type_transitions_file_symlink_dir_produce_exact_trees() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let policy = SnapshotPolicy::default();

        fs::write(dir.path().join("stable.txt"), b"keep\n").unwrap();
        fs::write(dir.path().join("entry"), b"target_path").unwrap();

        let rep1 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(100),
            &policy,
        )
        .unwrap();
        assert!(rep1.changed);
        let flat1 =
            flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep1.tree_oid).unwrap())
                .unwrap();
        assert_eq!(flat1.len(), 2);
        assert_eq!(flat1.get("entry").map(|(m, _)| *m), Some(TreeMode::File));

        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;

            // 1. file -> symlink with identical blob payload bytes (`100644` -> `120000`).
            fs::remove_file(dir.path().join("entry")).unwrap();
            std::os::unix::fs::symlink("target_path", dir.path().join("entry")).unwrap();
            let rep_sym = snapshot_working_copy(
                &mut repo,
                &kstore,
                dir.path(),
                "default",
                "dev",
                sig(101),
                &policy,
            )
            .unwrap();
            assert!(rep_sym.changed);
            let flat_sym = flatten_tree_with_mode(
                &repo,
                OidKind::Sha1,
                Oid::from_hex(&rep_sym.tree_oid).unwrap(),
            )
            .unwrap();
            assert_eq!(flat_sym.len(), 2);
            assert_eq!(
                flat_sym.get("entry").map(|(m, _)| *m),
                Some(TreeMode::Symlink)
            );
            assert_eq!(
                repo.get_object(&flat_sym["entry"].1).unwrap().payload,
                b"target_path"
            );

            // 2. Lossless non-UTF-8 Unix symlink target bytes preserved verbatim.
            fs::remove_file(dir.path().join("entry")).unwrap();
            let raw_target = Path::new(OsStr::from_bytes(b"raw/\xff/link"));
            std::os::unix::fs::symlink(raw_target, dir.path().join("entry")).unwrap();
            let rep_raw = snapshot_working_copy(
                &mut repo,
                &kstore,
                dir.path(),
                "default",
                "dev",
                sig(102),
                &policy,
            )
            .unwrap();
            assert!(rep_raw.changed);
            let flat_raw = flatten_tree_with_mode(
                &repo,
                OidKind::Sha1,
                Oid::from_hex(&rep_raw.tree_oid).unwrap(),
            )
            .unwrap();
            assert_eq!(
                flat_raw.get("entry").map(|(m, _)| *m),
                Some(TreeMode::Symlink)
            );
            assert_eq!(
                repo.get_object(&flat_raw["entry"].1).unwrap().payload,
                b"raw/\xff/link"
            );

            // 3. symlink -> directory (zero stale symlink leaf).
            fs::remove_file(dir.path().join("entry")).unwrap();
            fs::create_dir_all(dir.path().join("entry/nested")).unwrap();
            fs::write(dir.path().join("entry/nested/leaf.txt"), b"inside-dir\n").unwrap();
            let rep_dir = snapshot_working_copy(
                &mut repo,
                &kstore,
                dir.path(),
                "default",
                "dev",
                sig(103),
                &policy,
            )
            .unwrap();
            assert!(rep_dir.changed);
            let flat_dir = flatten_tree_with_mode(
                &repo,
                OidKind::Sha1,
                Oid::from_hex(&rep_dir.tree_oid).unwrap(),
            )
            .unwrap();
            assert_eq!(flat_dir.len(), 2);
            assert!(!flat_dir.contains_key("entry"));
            assert_eq!(
                flat_dir.get("entry/nested/leaf.txt").map(|(m, _)| *m),
                Some(TreeMode::File)
            );

            // 4. directory -> symlink (zero stale descendant entries).
            fs::remove_dir_all(dir.path().join("entry")).unwrap();
            std::os::unix::fs::symlink("stable.txt", dir.path().join("entry")).unwrap();
            let rep_d2s = snapshot_working_copy(
                &mut repo,
                &kstore,
                dir.path(),
                "default",
                "dev",
                sig(104),
                &policy,
            )
            .unwrap();
            assert!(rep_d2s.changed);
            let flat_d2s = flatten_tree_with_mode(
                &repo,
                OidKind::Sha1,
                Oid::from_hex(&rep_d2s.tree_oid).unwrap(),
            )
            .unwrap();
            assert_eq!(flat_d2s.len(), 2);
            assert!(!flat_d2s.contains_key("entry/nested/leaf.txt"));
            assert_eq!(
                flat_d2s.get("entry").map(|(m, _)| *m),
                Some(TreeMode::Symlink)
            );

            // 5. symlink -> regular file with identical payload bytes (`120000` -> `100644`).
            fs::remove_file(dir.path().join("entry")).unwrap();
            fs::write(dir.path().join("entry"), b"stable.txt").unwrap();
            let rep_s2f = snapshot_working_copy(
                &mut repo,
                &kstore,
                dir.path(),
                "default",
                "dev",
                sig(105),
                &policy,
            )
            .unwrap();
            assert!(rep_s2f.changed);
            let flat_s2f = flatten_tree_with_mode(
                &repo,
                OidKind::Sha1,
                Oid::from_hex(&rep_s2f.tree_oid).unwrap(),
            )
            .unwrap();
            assert_eq!(flat_s2f.len(), 2);
            assert_eq!(flat_s2f.get("entry").map(|(m, _)| *m), Some(TreeMode::File));
        }

        // Cross-platform file -> directory -> file transitions with zero stale entries.
        fs::remove_file(dir.path().join("entry")).unwrap();
        fs::create_dir_all(dir.path().join("entry")).unwrap();
        fs::write(dir.path().join("entry/sub.txt"), b"dir-entry\n").unwrap();
        let rep_f2d = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(106),
            &policy,
        )
        .unwrap();
        assert!(rep_f2d.changed);
        let flat_f2d = flatten_tree_with_mode(
            &repo,
            OidKind::Sha1,
            Oid::from_hex(&rep_f2d.tree_oid).unwrap(),
        )
        .unwrap();
        assert_eq!(flat_f2d.len(), 2);
        assert!(!flat_f2d.contains_key("entry"));
        assert_eq!(
            flat_f2d.get("entry/sub.txt").map(|(m, _)| *m),
            Some(TreeMode::File)
        );

        fs::remove_dir_all(dir.path().join("entry")).unwrap();
        fs::write(dir.path().join("entry"), b"file-again\n").unwrap();
        let rep_d2f = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(107),
            &policy,
        )
        .unwrap();
        assert!(rep_d2f.changed);
        let flat_d2f = flatten_tree_with_mode(
            &repo,
            OidKind::Sha1,
            Oid::from_hex(&rep_d2f.tree_oid).unwrap(),
        )
        .unwrap();
        assert_eq!(flat_d2f.len(), 2);
        assert!(!flat_d2f.contains_key("entry/sub.txt"));
        assert_eq!(flat_d2f.get("entry").map(|(m, _)| *m), Some(TreeMode::File));
    }

    #[test]
    fn snapshot_core_filemode_false_preserves_prior_executable_mode_without_false_diffs() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let format = repo.object_format();

        let exec_blob = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(ObjectKind::Blob, b"#!/bin/sh\necho v1\n".to_vec()),
            )
            .unwrap();
        let plain_blob = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(ObjectKind::Blob, b"hello\n".to_vec()),
            )
            .unwrap();
        let mut init_files = BTreeMap::new();
        init_files.insert("run.sh".into(), (TreeMode::Executable, exec_blob));
        init_files.insert("plain.txt".into(), (TreeMode::File, plain_blob));
        let init_tree = write_flat_tree(&mut repo, format, &init_files).unwrap();
        let base_commit = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree: init_tree,
                        parents: vec![],
                        author: sig(10),
                        committer: sig(10),
                        gpgsig: None,
                        message: "base with executable\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &base_commit, None)
            .unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();

        let run_path = dir.path().join("run.sh");
        let plain_path = dir.path().join("plain.txt");
        fs::write(&run_path, b"#!/bin/sh\necho v1\n").unwrap();
        fs::write(&plain_path, b"hello\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Flip both executable bits opposite to the tracked modes on disk.
            fs::set_permissions(&run_path, fs::Permissions::from_mode(0o644)).unwrap();
            fs::set_permissions(&plain_path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let no_filemode = SnapshotPolicy {
            respect_filemode: false,
            ..SnapshotPolicy::default()
        };
        let rep1 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(20),
            &no_filemode,
        )
        .unwrap();
        assert!(
            !rep1.changed,
            "core.filemode=false must preserve prior executable modes without false diffs"
        );
        assert_eq!(rep1.commit_oid, base_commit.to_hex());

        // Editing content of `run.sh` (still 0o644 on disk) must retain `100755`.
        fs::write(&run_path, b"#!/bin/sh\necho v2\n").unwrap();
        let rep2 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(30),
            &no_filemode,
        )
        .unwrap();
        assert!(rep2.changed);
        let flat2 =
            flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep2.tree_oid).unwrap())
                .unwrap();
        assert_eq!(
            flat2.get("run.sh").map(|(m, _)| *m),
            Some(TreeMode::Executable)
        );
        assert_eq!(
            flat2.get("plain.txt").map(|(m, _)| *m),
            Some(TreeMode::File)
        );
        assert_eq!(
            repo.get_object(&flat2["run.sh"].1).unwrap().payload,
            b"#!/bin/sh\necho v2\n"
        );

        #[cfg(unix)]
        {
            // With `respect_filemode = true`, the flipped permissions ARE recorded.
            let rep3 = snapshot_working_copy(
                &mut repo,
                &kstore,
                dir.path(),
                "default",
                "dev",
                sig(40),
                &SnapshotPolicy::default(),
            )
            .unwrap();
            assert!(rep3.changed);
            let flat3 = flatten_tree_with_mode(
                &repo,
                OidKind::Sha1,
                Oid::from_hex(&rep3.tree_oid).unwrap(),
            )
            .unwrap();
            assert_eq!(flat3.get("run.sh").map(|(m, _)| *m), Some(TreeMode::File));
            assert_eq!(
                flat3.get("plain.txt").map(|(m, _)| *m),
                Some(TreeMode::Executable)
            );
        }
    }

    #[test]
    fn snapshot_nested_gitignore_negation_ignored_parent_and_core_excludes_file() {
        let excludes_dir = TempDir::new().unwrap();
        let excludes_path = excludes_dir.path().join("global ignore.txt");
        fs::write(&excludes_path, b"*.bak\n*.global\n").unwrap();

        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let excludes_cfg_val = excludes_path.display().to_string().replace('\\', "/");
        fs::write(
            repo.common_dir().join("config"),
            format!(
                "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\texcludesFile = \"{excludes_cfg_val}\" # global excludes\n"
            ),
        )
        .unwrap();
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let format = repo.object_format();

        // Seed a tracked file inside `blocked_dir/` to verify that even when traversal must
        // visit an ignored directory for a tracked descendant, untracked files and `!` rules
        // inside that ignored parent directory can NEVER be re-included.
        let tracked_blob = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, b"v1\n".to_vec()))
            .unwrap();
        let mut init_files = BTreeMap::new();
        init_files.insert(
            "blocked_dir/tracked.txt".into(),
            (TreeMode::File, tracked_blob),
        );
        let init_tree = write_flat_tree(&mut repo, format, &init_files).unwrap();
        let base_commit = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree: init_tree,
                        parents: vec![],
                        author: sig(10),
                        committer: sig(10),
                        gpgsig: None,
                        message: "seed tracked inside ignored dir\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &base_commit, None)
            .unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();

        fs::write(
            dir.path().join(".gitignore"),
            b"*.log\n!keep.global\nblocked_dir/\n!blocked_dir/reinclude.txt\npure_blocked/\n!pure_blocked/nope.txt\npartial_dir/*\n!partial_dir/allowed.txt\n",
        )
        .unwrap();

        fs::create_dir_all(dir.path().join("blocked_dir/nested")).unwrap();
        fs::write(dir.path().join("blocked_dir/.gitignore"), b"!inner.txt\n").unwrap();
        fs::write(dir.path().join("blocked_dir/tracked.txt"), b"v2-updated\n").unwrap();
        fs::write(dir.path().join("blocked_dir/reinclude.txt"), b"nope").unwrap();
        fs::write(dir.path().join("blocked_dir/inner.txt"), b"nope").unwrap();
        fs::write(dir.path().join("blocked_dir/untracked.txt"), b"nope").unwrap();
        fs::write(dir.path().join("blocked_dir/nested/deep.txt"), b"nope").unwrap();

        // Untracked nested Git repo inside an ignored parent must NOT become a gitlink.
        let ignored_sub = dir.path().join("blocked_dir/nested_repo");
        fs::create_dir_all(&ignored_sub).unwrap();
        let mut ignored_sub_repo = init_repo(&ignored_sub);
        let sub_empty_tree =
            write_flat_tree(&mut ignored_sub_repo, ObjectFormat::Sha1, &BTreeMap::new()).unwrap();
        let sub_commit = ignored_sub_repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree: sub_empty_tree,
                        parents: vec![],
                        author: sig(11),
                        committer: sig(11),
                        gpgsig: None,
                        message: "ignored sub\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        ignored_sub_repo
            .refs_mut()
            .update("refs/heads/main", &sub_commit, None)
            .unwrap();

        fs::create_dir_all(dir.path().join("pure_blocked")).unwrap();
        fs::write(dir.path().join("pure_blocked/nope.txt"), b"nope").unwrap();

        fs::create_dir_all(dir.path().join("partial_dir")).unwrap();
        fs::write(dir.path().join("partial_dir/dropped.txt"), b"drop").unwrap();
        fs::write(dir.path().join("partial_dir/allowed.txt"), b"allow").unwrap();

        fs::create_dir_all(dir.path().join("pkg/deep")).unwrap();
        fs::write(
            dir.path().join("pkg/.gitignore"),
            b"*.tmp\n!important.tmp\n!sub.log\n/anchored_in_pkg.txt\n",
        )
        .unwrap();
        fs::write(dir.path().join("pkg/drop.tmp"), b"drop").unwrap();
        fs::write(dir.path().join("pkg/important.tmp"), b"keep").unwrap();
        fs::write(dir.path().join("pkg/sub.log"), b"keep").unwrap();
        fs::write(dir.path().join("pkg/anchored_in_pkg.txt"), b"drop").unwrap();
        fs::write(dir.path().join("pkg/deep/anchored_in_pkg.txt"), b"keep").unwrap();

        fs::create_dir_all(dir.path().join("other")).unwrap();
        fs::write(dir.path().join("other/important.tmp"), b"keep").unwrap();
        fs::write(dir.path().join("other/sub.log"), b"drop").unwrap();

        fs::write(dir.path().join("drop.bak"), b"drop").unwrap();
        fs::write(dir.path().join("drop.global"), b"drop").unwrap();
        fs::write(dir.path().join("keep.global"), b"keep").unwrap();

        let rep = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(20),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        assert!(rep.changed);
        let flat =
            flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep.tree_oid).unwrap())
                .unwrap();

        // `core.excludesFile` applied at lowest precedence; root `.gitignore` can negate it.
        assert!(!flat.contains_key("drop.bak"));
        assert!(!flat.contains_key("drop.global"));
        assert!(flat.contains_key("keep.global"));

        // Ignored parent dir: already-tracked file updates, NOTHING untracked is re-included.
        assert_eq!(
            repo.get_object(&flat["blocked_dir/tracked.txt"].1)
                .unwrap()
                .payload,
            b"v2-updated\n"
        );
        assert!(!flat.contains_key("blocked_dir/reinclude.txt"));
        assert!(!flat.contains_key("blocked_dir/inner.txt"));
        assert!(!flat.contains_key("blocked_dir/untracked.txt"));
        assert!(!flat.contains_key("blocked_dir/nested/deep.txt"));
        assert!(!flat.contains_key("blocked_dir/nested_repo"));
        assert!(!flat.contains_key("pure_blocked/nope.txt"));

        // Non-ignored parent (`partial_dir/*`) allows `!partial_dir/allowed.txt`.
        assert!(!flat.contains_key("partial_dir/dropped.txt"));
        assert!(flat.contains_key("partial_dir/allowed.txt"));

        // Nested `pkg/.gitignore` scoping & negation.
        assert!(!flat.contains_key("pkg/drop.tmp"));
        assert!(flat.contains_key("pkg/important.tmp"));
        assert!(flat.contains_key("pkg/sub.log"));
        assert!(!flat.contains_key("pkg/anchored_in_pkg.txt"));
        assert!(flat.contains_key("pkg/deep/anchored_in_pkg.txt"));
        assert!(flat.contains_key("other/important.tmp"));
        assert!(!flat.contains_key("other/sub.log"));

        // Unit-check `core.excludesFile` config parser and safe path resolution directly.
        let parsed = parse_core_excludes_file_from_text(
            "[core \"sub\"]\n\texcludesFile = /wrong\n[core]\n\texcludesFile = /first\n\texcludesfile = \"~/my ignore\" ; comment\n",
        );
        assert_eq!(parsed.as_deref(), Some("~/my ignore"));
        let wt = Path::new("/repo");
        assert_eq!(
            resolve_excludes_file_value(
                Some("~/my ignore"),
                wt,
                None,
                Some(Path::new("/srv/test-home"))
            ),
            Some(PathBuf::from("/srv/test-home/my ignore"))
        );
        assert_eq!(
            resolve_excludes_file_value(Some("~/my ignore"), wt, None, None),
            None
        );
        assert_eq!(
            resolve_excludes_file_value(
                Some("~other/ignore"),
                wt,
                None,
                Some(Path::new("/srv/test-home"))
            ),
            None
        );
        assert_eq!(
            resolve_excludes_file_value(
                Some(""),
                wt,
                Some(Path::new("/xdg")),
                Some(Path::new("/srv/test-home"))
            ),
            None
        );
        assert_eq!(
            resolve_excludes_file_value(Some("rel/ex.ignore"), wt, None, None),
            Some(PathBuf::from("/repo/rel/ex.ignore"))
        );
        assert_eq!(
            resolve_excludes_file_value(
                None,
                wt,
                Some(Path::new("/xdg")),
                Some(Path::new("/srv/test-home"))
            ),
            Some(PathBuf::from("/xdg/git/ignore"))
        );
        assert_eq!(
            resolve_excludes_file_value(None, wt, None, Some(Path::new("/srv/test-home"))),
            Some(PathBuf::from("/srv/test-home/.config/git/ignore"))
        );
        assert_eq!(
            resolve_excludes_file_value(
                Some("~/.config/./git/../git\\ignore"),
                wt,
                None,
                Some(Path::new("/srv/test-home"))
            ),
            Some(
                Path::new("/srv/test-home")
                    .join(".config")
                    .join("git")
                    .join("ignore")
            )
        );
        let rel_norm =
            resolve_excludes_file_value(Some("./sub/../rel\\ex.ignore"), wt, None, None).unwrap();
        assert_eq!(rel_norm, wt.join("rel").join("ex.ignore"));
        assert!(!rel_norm.to_string_lossy().contains(".."));
    }

    #[test]
    fn parse_ignore_rule_preserves_escaped_leading_hash_and_bang() {
        let hash_rule = parse_ignore_rule("\\#notes.txt", "").unwrap();
        assert!(!hash_rule.negated);
        assert_eq!(hash_rule.pattern, "#notes.txt");
        assert!(is_ignored_path(
            "#notes.txt",
            false,
            std::slice::from_ref(&hash_rule)
        ));
        assert!(!is_ignored_path(
            "notes.txt",
            false,
            std::slice::from_ref(&hash_rule)
        ));

        let bang_rule = parse_ignore_rule("\\!important.txt", "").unwrap();
        assert!(!bang_rule.negated);
        assert_eq!(bang_rule.pattern, "!important.txt");
        assert!(is_ignored_path(
            "!important.txt",
            false,
            std::slice::from_ref(&bang_rule)
        ));
        assert!(!is_ignored_path(
            "important.txt",
            false,
            std::slice::from_ref(&bang_rule)
        ));

        let bang_inner_rule = parse_ignore_rule("\\!important!.txt", "").unwrap();
        assert_eq!(bang_inner_rule.pattern, "!important!.txt");
        assert!(is_ignored_path(
            "!important!.txt",
            false,
            std::slice::from_ref(&bang_inner_rule)
        ));
        assert!(!is_ignored_path(
            "important!.txt",
            false,
            std::slice::from_ref(&bang_inner_rule)
        ));

        let bare_hash = parse_ignore_rule("\\#", "").unwrap();
        assert_eq!(bare_hash.pattern, "#");
        assert!(is_ignored_path(
            "#",
            false,
            std::slice::from_ref(&bare_hash)
        ));

        let bare_bang = parse_ignore_rule("\\!", "").unwrap();
        assert_eq!(bare_bang.pattern, "!");
        assert!(is_ignored_path(
            "!",
            false,
            std::slice::from_ref(&bare_bang)
        ));

        // End-to-end working copy snapshot verifies literal `#` and `!` filenames are ignored
        // while unprefixed names remain tracked.
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        fs::write(
            dir.path().join(".gitignore"),
            b"\\#notes.txt\n\\!important.txt\n",
        )
        .unwrap();
        fs::write(dir.path().join("#notes.txt"), b"ignored-hash").unwrap();
        fs::write(dir.path().join("notes.txt"), b"tracked-notes").unwrap();
        fs::write(dir.path().join("!important.txt"), b"ignored-bang").unwrap();
        fs::write(dir.path().join("important.txt"), b"tracked-important").unwrap();

        let rep = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(100),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        let flat =
            flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep.tree_oid).unwrap())
                .unwrap();
        assert!(!flat.contains_key("#notes.txt"));
        assert!(flat.contains_key("notes.txt"));
        assert!(!flat.contains_key("!important.txt"));
        assert!(flat.contains_key("important.txt"));
    }

    #[test]
    fn snapshot_detects_same_tick_same_length_file_edit() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let policy = SnapshotPolicy::default();

        let racy_path = dir.path().join("racy.txt");
        fs::write(&racy_path, b"alpha-12345\n").unwrap();
        let rep1 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(100),
            &policy,
        )
        .unwrap();
        assert!(rep1.changed);

        let orig_mtime = fs::metadata(&racy_path).unwrap().modified().unwrap();
        // Rewrite with identical byte length (12 bytes) and explicitly restore identical mtime.
        fs::write(&racy_path, b"omega-98765\n").unwrap();
        let file = fs::File::options().write(true).open(&racy_path).unwrap();
        file.set_modified(orig_mtime).unwrap();
        drop(file);
        assert_eq!(fs::metadata(&racy_path).unwrap().len(), 12);
        assert_eq!(
            fs::metadata(&racy_path).unwrap().modified().unwrap(),
            orig_mtime
        );

        let rep2 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(101),
            &policy,
        )
        .unwrap();
        assert!(
            rep2.changed,
            "same-tick same-length file edit must be detected cleanly"
        );
        let flat2 =
            flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep2.tree_oid).unwrap())
                .unwrap();
        assert_eq!(
            repo.get_object(&flat2["racy.txt"].1).unwrap().payload,
            b"omega-98765\n"
        );

        let rep3 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(102),
            &policy,
        )
        .unwrap();
        assert!(!rep3.changed);
    }

    #[test]
    fn snapshot_conflict_resolution_and_gitfile_submodule_and_sparse_collision() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let format = repo.object_format();

        // 1. file/dir conflict resolved cleanly by replacing directory with regular file.
        let t_base = write_flat_tree(&mut repo, format, &BTreeMap::new()).unwrap();
        let dir_side_blob = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, b"dir-side\n"))
            .unwrap();
        let mut ours_map = BTreeMap::new();
        ours_map.insert("item/child.txt".into(), (TreeMode::File, dir_side_blob));
        let t_ours = write_flat_tree(&mut repo, format, &ours_map).unwrap();

        let file_side_blob = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, b"file-side\n"))
            .unwrap();
        let mut theirs_map = BTreeMap::new();
        theirs_map.insert("item".into(), (TreeMode::File, file_side_blob));
        let t_theirs = write_flat_tree(&mut repo, format, &theirs_map).unwrap();

        let outcome = merge_trees_algebraic(
            repo.store_mut(),
            format,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
        )
        .unwrap();
        assert!(outcome.conflict_manifest.is_some());
        let (c_conf, _) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: outcome.git_tree_oid,
                    parents: vec![],
                    author: sig(100),
                    committer: sig(100),
                    message: "file-dir conflicted draft\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: outcome.conflict_manifest,
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &c_conf, None)
            .unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();

        // Materialize directory side and edit an unrelated file -> conflict MUST remain.
        fs::create_dir_all(dir.path().join("item")).unwrap();
        fs::write(dir.path().join("item/child.txt"), b"dir-side\n").unwrap();
        fs::write(dir.path().join("other.txt"), b"unrelated\n").unwrap();
        let rep1 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(101),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        let env1 = kstore
            .get_envelope(&Oid::from_hex(&rep1.commit_oid).unwrap())
            .unwrap()
            .unwrap();
        assert!(env1.has_conflicts());

        // Resolve file/dir conflict by replacing directory `item/` with regular file `item`.
        fs::remove_dir_all(dir.path().join("item")).unwrap();
        fs::write(dir.path().join("item"), b"resolved-as-file\n").unwrap();
        let rep2 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(102),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        let env2 = kstore
            .get_envelope(&Oid::from_hex(&rep2.commit_oid).unwrap())
            .unwrap()
            .unwrap();
        assert!(!env2.has_conflicts());

        // 2. On Unix, resolving a conflicted file by replacing it with a symlink clears conflict.
        #[cfg(unix)]
        {
            let b_base = repo
                .store_mut()
                .put(format, &RawObject::new(ObjectKind::Blob, b"a\nbase\nc\n"))
                .unwrap();
            let b_ours = repo
                .store_mut()
                .put(format, &RawObject::new(ObjectKind::Blob, b"a\nours\nc\n"))
                .unwrap();
            let b_theirs = repo
                .store_mut()
                .put(format, &RawObject::new(ObjectKind::Blob, b"a\ntheirs\nc\n"))
                .unwrap();
            let mk = |r: &mut Repository, oid: Oid| {
                let mut m = BTreeMap::new();
                m.insert("doc.txt".into(), (TreeMode::File, oid));
                write_flat_tree(r, format, &m).unwrap()
            };
            let tb = mk(&mut repo, b_base);
            let to = mk(&mut repo, b_ours);
            let tt = mk(&mut repo, b_theirs);
            let txt_outcome = merge_trees_algebraic(
                repo.store_mut(),
                format,
                &ConflictExpr::three_way(Some(tb), Some(to), Some(tt)),
                SameChangePolicy::Accept,
                &ResolverRegistry::default(),
            )
            .unwrap();
            let (c_txt_conf, _) = kstore
                .create_kinetic_commit(
                    &mut repo,
                    KineticCommitSpec {
                        tree_oid: txt_outcome.git_tree_oid,
                        parents: vec![],
                        author: sig(110),
                        committer: sig(110),
                        message: "text conflicted draft\n".into(),
                        change_uid: ChangeUid::generate(),
                        predecessors: vec![],
                        conflict_manifest: txt_outcome.conflict_manifest,
                        provenance: None,
                        visibility: Visibility::Draft,
                        emit_change_id_trailer: true,
                    },
                )
                .unwrap();
            repo.refs_mut()
                .update("refs/heads/main", &c_txt_conf, None)
                .unwrap();
            kstore.reconcile_external_git(&repo, "default").unwrap();

            // Replace conflicted `doc.txt` with a symlink pointing to `other.txt`.
            std::os::unix::fs::symlink("other.txt", dir.path().join("doc.txt")).unwrap();
            let rep_sym = snapshot_working_copy(
                &mut repo,
                &kstore,
                dir.path(),
                "default",
                "dev",
                sig(111),
                &SnapshotPolicy::default(),
            )
            .unwrap();
            let env_sym = kstore
                .get_envelope(&Oid::from_hex(&rep_sym.commit_oid).unwrap())
                .unwrap()
                .unwrap();
            assert!(!env_sym.has_conflicts());
            let flat_sym = flatten_tree_with_mode(
                &repo,
                OidKind::Sha1,
                Oid::from_hex(&rep_sym.tree_oid).unwrap(),
            )
            .unwrap();
            assert_eq!(
                flat_sym.get("doc.txt").map(|(m, _)| *m),
                Some(TreeMode::Symlink)
            );
        }

        // 3. Absorbed `.git` file submodule resolves its own HEAD without touching superproject ODB.
        let sub_git_dir = repo.common_dir().join("modules/libsub");
        fs::create_dir_all(sub_git_dir.join("objects")).unwrap();
        fs::create_dir_all(sub_git_dir.join("refs/heads")).unwrap();
        fs::write(sub_git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            sub_git_dir.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
        )
        .unwrap();
        let mut sub_repo = Repository::open(&sub_git_dir).unwrap();
        let sub_blob = sub_repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"sub-gitfile-inner\n"),
            )
            .unwrap();
        let mut sub_flat = BTreeMap::new();
        sub_flat.insert("inner.txt".into(), (TreeMode::File, sub_blob));
        let sub_tree = write_flat_tree(&mut sub_repo, ObjectFormat::Sha1, &sub_flat).unwrap();
        let sub_commit = sub_repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree: sub_tree,
                        parents: vec![],
                        author: sig(120),
                        committer: sig(120),
                        gpgsig: None,
                        message: "gitfile submodule\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        sub_repo
            .refs_mut()
            .update("refs/heads/main", &sub_commit, None)
            .unwrap();

        let sub_wt = dir.path().join("vendor/libsub");
        fs::create_dir_all(&sub_wt).unwrap();
        fs::write(sub_wt.join(".git"), b"gitdir: ../../.git/modules/libsub\n").unwrap();
        fs::write(sub_wt.join("inner.txt"), b"sub-gitfile-inner\n").unwrap();
        let rep_sub = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(121),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        let flat_sub = flatten_tree_with_mode(
            &repo,
            OidKind::Sha1,
            Oid::from_hex(&rep_sub.tree_oid).unwrap(),
        )
        .unwrap();
        assert_eq!(
            flat_sub.get("vendor/libsub"),
            Some(&(TreeMode::Gitlink, sub_commit))
        );
        assert!(!flat_sub.contains_key("vendor/libsub/inner.txt"));
        assert!(repo.get_object(&sub_blob).is_err());

        // 4. Sparse path collision guard rejects ancestor/descendant collisions cleanly.
        let dummy_oid = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
        let mut sparse_flat = BTreeMap::new();
        sparse_flat.insert("a".into(), (TreeMode::File, dummy_oid));
        sparse_flat.insert("dir/file.txt".into(), (TreeMode::File, dummy_oid));
        assert!(has_path_collision(&sparse_flat, "a"));
        assert!(has_path_collision(&sparse_flat, "a/child.txt"));
        assert!(has_path_collision(&sparse_flat, "dir"));
        assert!(has_path_collision(&sparse_flat, "dir/file.txt"));
        assert!(!has_path_collision(&sparse_flat, "dir/other.txt"));
        assert!(!has_path_collision(&sparse_flat, "ab/child.txt"));
        assert!(!has_path_collision(&sparse_flat, "di"));
    }
}
