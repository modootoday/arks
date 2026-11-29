//! `K-Flow` Guarded Auto-Snapshotting with Three Safety Gates:
//! 1. Size Fence (`10 MiB` default): refuses auto-tracking oversized untracked files.
//! 2. Secret Quarantine: blocks/quarantines untracked `.env*`, private keys, and token files
//!    before they ever touch `.git/objects/`.
//! 3. Build-System HEAD Stabilization: records working-copy snapshots in `.git/arks/v2/journal`
//!    without churning `.git/HEAD` or `.git/index`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.1.

use crate::absorb::{flatten_tree_with_mode, write_flat_tree};
use crate::atomic::now_ms;
use crate::envelope::{ChangeUid, MutationCause, MutationEdge, Visibility};
use crate::error::KineticError;
use crate::journal::WorkspaceView;
use crate::resolvers::glob_match;
use crate::store::{KineticCommitSpec, KineticStore};
use arks_object::{Commit, ObjectKind, RawObject, Signature, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// Default Size Fence threshold: 10 MiB.
pub const DEFAULT_MAX_AUTO_TRACK_BYTES: u64 = 10 * 1024 * 1024;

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
}

impl Default for SnapshotPolicy {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_AUTO_TRACK_BYTES,
            secret_guard: SecretGuardMode::Block,
            stabilize_git_head: true,
            explicitly_tracked: BTreeSet::new(),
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
    if let Ok(text) = std::str::from_utf8(sample) {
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

    let prev_files: BTreeMap<String, (TreeMode, Oid)> = match current_wc_oid {
        Some(coid) => {
            let raw = repo.get_object(&coid)?;
            let commit = Commit::decode(&raw.payload)?;
            flatten_tree_with_mode(repo, oid_kind, commit.tree)?
        }
        None => BTreeMap::new(),
    };

    let ignore_patterns = load_gitignore_patterns(work_tree);
    let mut new_flat: BTreeMap<String, (TreeMode, Oid)> = BTreeMap::new();
    let mut oversized_skipped = Vec::new();
    let mut secret_findings = Vec::new();

    walk_work_tree(
        repo,
        format,
        work_tree,
        work_tree,
        &ignore_patterns,
        &prev_files,
        policy,
        &mut new_flat,
        &mut oversized_skipped,
        &mut secret_findings,
    )?;

    let new_tree_oid = write_flat_tree(repo, format, &new_flat)?;

    // Check whether working tree actually differs from current `@`.
    if let Some(coid) = current_wc_oid {
        let raw = repo.get_object(&coid)?;
        let commit = Commit::decode(&raw.payload)?;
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

        // Amend current draft revision if it is a Draft; otherwise spawn a new draft child.
        let env = kstore.get_or_synth_envelope(repo, &coid)?;
        let is_draft = env.visibility == Visibility::Draft
            && view
                .workspaces
                .get(workspace_id)
                .map(|w| w.commit_oid.as_str())
                == Some(coid.to_hex().as_str());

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
                conflict_manifest: None,
                provenance: env.provenance,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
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
            emit_change_id_trailer: true,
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

fn load_gitignore_patterns(work_tree: &Path) -> Vec<String> {
    let path = work_tree.join(".gitignore");
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('!'))
        .map(|l| l.trim_end_matches('/').to_string())
        .collect()
}

fn is_ignored(rel: &str, patterns: &[String]) -> bool {
    let fname = rel.rsplit('/').next().unwrap_or(rel);
    for pat in patterns {
        if rel == pat
            || rel.starts_with(&format!("{pat}/"))
            || glob_match(pat, rel)
            || glob_match(pat, fname)
        {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn walk_work_tree(
    repo: &mut Repository,
    format: arks_hash::ObjectFormat,
    root: &Path,
    dir: &Path,
    ignore_patterns: &[String],
    prev_files: &BTreeMap<String, (TreeMode, Oid)>,
    policy: &SnapshotPolicy,
    out: &mut BTreeMap<String, (TreeMode, Oid)>,
    oversized: &mut Vec<OversizedFile>,
    secrets: &mut Vec<SecretFinding>,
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
        let rel = full
            .strip_prefix(root)
            .map_err(|e| KineticError::InvalidFormat(e.to_string()))?
            .to_string_lossy()
            .replace('\\', "/");

        let meta = fs::symlink_metadata(&full)?;
        let already_tracked =
            prev_files.contains_key(&rel) || policy.explicitly_tracked.contains(&rel);
        if !already_tracked && is_ignored(&rel, ignore_patterns) {
            continue;
        }

        if meta.file_type().is_dir() {
            walk_work_tree(
                repo,
                format,
                root,
                &full,
                ignore_patterns,
                prev_files,
                policy,
                out,
                oversized,
                secrets,
            )?;
        } else if meta.file_type().is_symlink() {
            let target = fs::read_link(&full)?;
            let target_bytes = target.to_string_lossy().as_bytes().to_vec();
            let oid = repo
                .store_mut()
                .put(format, &RawObject::new(ObjectKind::Blob, target_bytes))?;
            out.insert(rel, (TreeMode::Symlink, oid));
        } else if meta.file_type().is_file() {
            let size = meta.len();
            // Safety Gate 1: Size Fence for untracked files.
            if !already_tracked && size > policy.max_file_bytes {
                oversized.push(OversizedFile {
                    path: rel,
                    bytes: size,
                    limit_bytes: policy.max_file_bytes,
                });
                continue;
            }
            let bytes = fs::read(&full)?;
            // Safety Gate 2: Secret Quarantine for untracked files.
            if !already_tracked {
                if let Some(rule) = detect_secret(&rel, &bytes) {
                    let blocked = policy.secret_guard == SecretGuardMode::Block;
                    secrets.push(SecretFinding {
                        path: rel.clone(),
                        rule,
                        blocked,
                    });
                    if blocked {
                        continue;
                    }
                }
            }
            let mode = detect_file_mode(&meta);
            let oid = repo
                .store_mut()
                .put(format, &RawObject::new(ObjectKind::Blob, bytes))?;
            out.insert(rel, (mode, oid));
        }
    }
    Ok(())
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
