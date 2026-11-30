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
use crate::envelope::{ChangeUid, MutationCause, MutationEdge, Visibility};
use crate::error::KineticError;
use crate::journal::WorkspaceView;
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

    let mut ignore_rules = load_initial_ignore_rules(repo, work_tree);
    let mut new_flat: BTreeMap<String, (TreeMode, Oid)> = BTreeMap::new();
    let mut oversized_skipped = Vec::new();
    let mut secret_findings = Vec::new();

    walk_work_tree(
        repo,
        format,
        work_tree,
        work_tree,
        &mut ignore_rules,
        &prev_files,
        policy,
        &mut new_flat,
        &mut oversized_skipped,
        &mut secret_findings,
    )?;

    // Preserve out-of-cone sparse-checkout entries (`CE_SKIP_WORKTREE = 0x4000`) from the base
    // tree so Kinetic snapshots in sparse clones/worktrees never silently delete excluded files.
    const CE_SKIP_WORKTREE: u16 = 0x4000;
    if let Ok(index) = arks_index::Index::read_path(&repo.index_path(), oid_kind) {
        for entry in &index.entries {
            if entry
                .flags_extended
                .is_some_and(|f| (f & CE_SKIP_WORKTREE) != 0)
                && !new_flat.contains_key(&entry.path)
            {
                if let Some((mode, oid)) = prev_files.get(&entry.path) {
                    new_flat.insert(entry.path.clone(), (*mode, *oid));
                }
            }
        }
    }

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
    let Ok(manifest) = kstore.get_conflict_manifest(cid) else {
        return Ok(None);
    };

    let mut remaining = Vec::new();
    for pc in manifest.paths {
        let new_entry = new_flat.get(&pc.path).copied();
        let prev_entry = prev_files.get(&pc.path).copied();
        let still_conflicted = match new_entry {
            Some((mode, new_oid)) if mode != TreeMode::Gitlink => {
                let new_has_markers = repo
                    .get_object(&new_oid)
                    .ok()
                    .is_some_and(|raw| has_diff3_markers(&raw.payload));
                if new_has_markers {
                    true
                } else if prev_entry == new_entry {
                    // Non-text conflict (binary / mode / symlink / file-dir / modify-delete)
                    // that had no diff3 markers originally and was not modified in this snapshot.
                    let prev_had_markers = prev_entry
                        .and_then(|(_, poid)| repo.get_object(&poid).ok())
                        .is_some_and(|raw| has_diff3_markers(&raw.payload));
                    !prev_had_markers
                } else {
                    false
                }
            }
            Some(_) => prev_entry == new_entry,
            None => {
                // Handle file/dir conflicts where algebraic merge materialized the directory
                // side (`<path>/...` entries exist instead of a direct `<path>` blob entry).
                let dir_prefix = format!("{}/", pc.path);
                let new_sub: Vec<(&String, &(TreeMode, Oid))> = new_flat
                    .iter()
                    .filter(|(k, _)| k.starts_with(&dir_prefix))
                    .collect();
                if new_sub.is_empty() {
                    false
                } else {
                    let prev_sub: Vec<(&String, &(TreeMode, Oid))> = prev_files
                        .iter()
                        .filter(|(k, _)| k.starts_with(&dir_prefix))
                        .collect();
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
    let common_exclude = repo.common_dir().join("info").join("exclude");
    append_ignore_file(&common_exclude, "", &mut rules);
    if repo.git_dir() != repo.common_dir() {
        let private_exclude = repo.git_dir().join("info").join("exclude");
        append_ignore_file(&private_exclude, "", &mut rules);
    }
    append_ignore_file(&work_tree.join(".gitignore"), "", &mut rules);
    rules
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
    } else if let Some(stripped) = line.strip_prefix("\\!") {
        (false, stripped)
    } else if let Some(stripped) = line.strip_prefix("\\#") {
        (false, stripped)
    } else {
        (false, line)
    };

    if rest.is_empty() {
        return None;
    }

    let dir_only = rest.ends_with('/');
    let trimmed = rest.trim_end_matches('/');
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
        pattern: unescape_trailing_space(pattern),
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

fn unescape_trailing_space(s: &str) -> String {
    s.replace("\\ ", " ")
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
    let p_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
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
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            if ch >= p[i] && ch <= p[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == p[i] {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

fn resolve_submodule_head(sub_dir: &Path) -> Option<Oid> {
    let dot_git = sub_dir.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        arks_repo::parse_gitdir_file(&content, sub_dir).ok()?
    } else {
        return None;
    };
    Repository::open(&git_dir).ok()?.head_oid().ok()
}

#[allow(clippy::too_many_arguments)]
fn walk_work_tree(
    repo: &mut Repository,
    format: arks_hash::ObjectFormat,
    root: &Path,
    dir: &Path,
    ignore_rules: &mut Vec<IgnoreRule>,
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
        let is_dir = meta.file_type().is_dir();

        // Submodule / nested Git repository boundary (`160000` gitlink preservation):
        // NEVER recurse into a directory that has a `.git` entry or was a Gitlink in `prev_files`.
        if is_dir {
            let is_prev_gitlink = matches!(prev_files.get(&rel), Some((TreeMode::Gitlink, _)));
            let has_dot_git = fs::symlink_metadata(full.join(".git")).is_ok();
            if is_prev_gitlink || has_dot_git {
                let resolved_head = if has_dot_git {
                    resolve_submodule_head(&full)
                } else {
                    None
                };
                if let Some(sub_oid) = resolved_head {
                    out.insert(rel, (TreeMode::Gitlink, sub_oid));
                } else if let Some(&(TreeMode::Gitlink, prev_oid)) = prev_files.get(&rel) {
                    out.insert(rel, (TreeMode::Gitlink, prev_oid));
                }
                continue;
            }
        }

        let already_tracked =
            prev_files.contains_key(&rel) || policy.explicitly_tracked.contains(&rel);

        if is_dir {
            let dir_prefix = format!("{rel}/");
            let has_tracked_descendant = prev_files.keys().any(|k| k.starts_with(&dir_prefix))
                || policy
                    .explicitly_tracked
                    .iter()
                    .any(|k| k.starts_with(&dir_prefix));
            if !already_tracked
                && !has_tracked_descendant
                && is_ignored_path(&rel, true, ignore_rules)
            {
                continue;
            }
            let saved_len = ignore_rules.len();
            append_ignore_file(&full.join(".gitignore"), &rel, ignore_rules);
            walk_work_tree(
                repo,
                format,
                root,
                &full,
                ignore_rules,
                prev_files,
                policy,
                out,
                oversized,
                secrets,
            )?;
            ignore_rules.truncate(saved_len);
        } else if meta.file_type().is_symlink() {
            if !already_tracked && is_ignored_path(&rel, false, ignore_rules) {
                continue;
            }
            if policy.respect_symlinks {
                let target = fs::read_link(&full)?;
                let target_bytes = target.to_string_lossy().as_bytes().to_vec();
                let oid = repo
                    .store_mut()
                    .put(format, &RawObject::new(ObjectKind::Blob, target_bytes))?;
                out.insert(rel, (TreeMode::Symlink, oid));
            } else {
                let bytes = match fs::metadata(&full) {
                    Ok(target_meta) if target_meta.is_file() => {
                        let size = target_meta.len();
                        if !already_tracked && size > policy.max_file_bytes {
                            oversized.push(OversizedFile {
                                path: rel,
                                bytes: size,
                                limit_bytes: policy.max_file_bytes,
                            });
                            continue;
                        }
                        fs::read(&full)?
                    }
                    _ => fs::read_link(&full)?.to_string_lossy().as_bytes().to_vec(),
                };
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
                let oid = repo
                    .store_mut()
                    .put(format, &RawObject::new(ObjectKind::Blob, bytes))?;
                out.insert(rel, (TreeMode::File, oid));
            }
        } else if meta.file_type().is_file() {
            if !already_tracked && is_ignored_path(&rel, false, ignore_rules) {
                continue;
            }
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
            let mut bytes = fs::read(&full)?;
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
            let mode = if !policy.respect_symlinks
                && matches!(prev_files.get(&rel), Some((TreeMode::Symlink, _)))
            {
                TreeMode::Symlink
            } else if policy.respect_filemode {
                detect_file_mode(&meta)
            } else {
                match prev_files.get(&rel) {
                    Some(&(TreeMode::Executable, _)) => TreeMode::Executable,
                    _ => TreeMode::File,
                }
            };
            if policy.autocrlf
                && mode != TreeMode::Symlink
                && !bytes[..bytes.len().min(8000)].contains(&0)
                && bytes.windows(2).any(|w| w == b"\r\n")
            {
                let prev_had_crlf = prev_files
                    .get(&rel)
                    .and_then(|(_, prev_oid)| repo.get_object(prev_oid).ok())
                    .is_some_and(|raw| raw.payload.windows(2).any(|w| w == b"\r\n"));
                if !prev_had_crlf {
                    bytes = strip_crlf_to_lf(&bytes);
                }
            }
            let oid = repo
                .store_mut()
                .put(format, &RawObject::new(ObjectKind::Blob, bytes))?;
            out.insert(rel, (mode, oid));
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
    use arks_object::{Tree, TreeEntry};
    use tempfile::TempDir;

    fn init_repo(dir: &Path) -> Repository {
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::create_dir_all(git_dir.join("info")).unwrap();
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
}
