//! Unified `RefUpdateGate` for all server-side Git and Kinetic ref mutations.
//!
//! Enforces per-repository in-process + cross-process serialization (`arks/locks/ref-gate.lock`),
//! internal `refs/arks/*` confidentiality, archived repository immutability, branch
//! protection rules (`block_delete`, `block_force_push`, `require_attestation`),
//! [`PushPolicy`](crate::push_policy::PushPolicy), non-bare checkout safety
//! (`receive.denyCurrentBranch`), Git receive hooks (`pre-receive`, `update`,
//! `post-receive`, `post-update`), atomic CAS ref mutation, dumb HTTP `info/refs`
//! refresh, conditional OD-1 `K-Journal` reconciliation, webhooks, and Actions CI.
//!
//! Spec: `.spec/sot/arks-self-host-server.sot.md` §38–§43.

use crate::hooks::{
    HookEnv, HookGate, run_post_receive, run_post_update, run_pre_receive, run_update,
};
use crate::push_policy::{Pusher, RefUpdate, installed_push_policy, verdicts};
use crate::web_ui::store::ForgeStore;
use arks_config::ConfigSet;
use arks_object::{Commit, ObjectKind, RawObject, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_refs::RefTarget;
use arks_repo::{Repository, commit_tree_map};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

const REF_GATE_STALE_SECS: u64 = 30;
const REF_GATE_TIMEOUT_SECS: u64 = 30;

/// Canonical `$GIT_COMMON_DIR/arks/locks/ref-gate.lock` path built with chained `.join(...)`
/// for Windows `\\?\` verbatim path safety.
pub(crate) fn ref_gate_lock_path(common_dir: &Path) -> PathBuf {
    common_dir.join("arks").join("locks").join("ref-gate.lock")
}

#[derive(Default)]
struct RepoSlot {
    locked: Mutex<bool>,
    cvar: Condvar,
}

struct OwnedRepoSlotGuard {
    slot: Arc<RepoSlot>,
}

impl OwnedRepoSlotGuard {
    fn lock(slot: Arc<RepoSlot>) -> Self {
        let mut locked = slot.locked.lock().unwrap_or_else(|e| e.into_inner());
        while *locked {
            locked = slot.cvar.wait(locked).unwrap_or_else(|e| e.into_inner());
        }
        *locked = true;
        drop(locked);
        Self { slot }
    }
}

impl Drop for OwnedRepoSlotGuard {
    fn drop(&mut self) {
        let mut locked = self.slot.locked.lock().unwrap_or_else(|e| e.into_inner());
        *locked = false;
        self.slot.cvar.notify_one();
    }
}

struct FileLockGuard {
    lock_path: PathBuf,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// RAII lock guard serializing ref updates per repository across both threads
/// (via an `Arc`-backed slot map with zero `Box::leak`) and OS processes
/// (via sibling lockfile `<common_dir>/arks/locks/ref-gate.lock`).
pub struct RefGateGuard {
    common_dir_key: PathBuf,
    // Drop order is declaration order: remove the lockfile BEFORE releasing the in-process guard.
    _file_lock: FileLockGuard,
    _in_proc: OwnedRepoSlotGuard,
}

/// Canonical description of one server-side ref create, update, or delete.
#[derive(Debug, Clone)]
pub struct GatedRefUpdate {
    pub refname: String,
    pub old_oid: Option<Oid>,
    pub new_oid: Option<Oid>,
    pub allow_non_ff: bool,
    pub pusher: Pusher,
    pub allow_internal_arks_ref: bool,
    pub trigger_ci: bool,
}

/// Structured rejection reason returned by [`RefUpdateGate`](apply_gated_ref_update).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateReject {
    Forbidden(String),
    Conflict(String),
    PreconditionFailed(String),
    Internal(String),
}

impl GateReject {
    pub fn message(&self) -> &str {
        match self {
            Self::Forbidden(m)
            | Self::Conflict(m)
            | Self::PreconditionFailed(m)
            | Self::Internal(m) => m.as_str(),
        }
    }

    pub fn http_status(&self) -> u16 {
        match self {
            Self::Forbidden(_) => 403,
            Self::Conflict(_) => 409,
            Self::PreconditionFailed(_) => 412,
            Self::Internal(_) => 500,
        }
    }
}

impl fmt::Display for GateReject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for GateReject {}

fn canonical_repo_key(common_dir: &Path) -> PathBuf {
    common_dir
        .canonicalize()
        .unwrap_or_else(|_| common_dir.to_path_buf())
}

fn acquire_in_process_repo_lock(key: &Path) -> OwnedRepoSlotGuard {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<RepoSlot>>>> = OnceLock::new();
    let map_lock = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let slot = {
        let mut map = map_lock.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(key).and_then(Weak::upgrade) {
            Some(existing) => existing,
            None => {
                if map.len() > 64 {
                    map.retain(|_, w| w.strong_count() > 0);
                }
                let fresh = Arc::new(RepoSlot::default());
                map.insert(key.to_path_buf(), Arc::downgrade(&fresh));
                fresh
            }
        }
    };
    OwnedRepoSlotGuard::lock(slot)
}

fn is_lock_stale(lock_path: &Path, stale_after: Duration) -> bool {
    if let Some(pid) = crate::web_ui::store::parse_lockfile_pid(lock_path)
        && crate::web_ui::store::is_other_pid_alive_strict(pid) == Some(false)
    {
        return true;
    }
    match fs::metadata(lock_path).and_then(|m| m.modified()) {
        Ok(mtime) => mtime
            .elapsed()
            .map(|age| age >= stale_after)
            .unwrap_or(false),
        Err(_) => false,
    }
}

fn acquire_file_lock_with(
    lock_path: &Path,
    stale_after: Duration,
    timeout: Duration,
) -> Result<FileLockGuard, String> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to prepare lock directory {}: {e}", parent.display()))?;
    }
    let deadline = Instant::now() + timeout;
    let mut backoff_ms = 2u64;
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock_path)
        {
            Ok(mut f) => {
                let payload = format!("pid={}\n", std::process::id());
                let _ = f.write_all(payload.as_bytes());
                drop(f);
                return Ok(FileLockGuard {
                    lock_path: lock_path.to_path_buf(),
                });
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    || (cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied) =>
            {
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    && is_lock_stale(lock_path, stale_after)
                {
                    let _ = fs::remove_file(lock_path);
                    continue;
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timed out acquiring repository ref gate lock {}",
                        lock_path.display()
                    ));
                }
                std::thread::sleep(Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(20);
            }
            Err(e) => {
                return Err(format!(
                    "failed to create repository ref gate lock {}: {e}",
                    lock_path.display()
                ));
            }
        }
    }
}

/// Acquire the per-repository serialization lock (both in-process and cross-process
/// `<common_dir>/arks/locks/ref-gate.lock`).
pub fn acquire_repo_ref_lock(common_dir: &Path) -> Result<RefGateGuard, String> {
    let key = canonical_repo_key(common_dir);
    let in_proc = acquire_in_process_repo_lock(&key);
    let lock_path = ref_gate_lock_path(common_dir);
    let file_lock = acquire_file_lock_with(
        &lock_path,
        Duration::from_secs(REF_GATE_STALE_SECS),
        Duration::from_secs(REF_GATE_TIMEOUT_SECS),
    )?;
    Ok(RefGateGuard {
        common_dir_key: key,
        _file_lock: file_lock,
        _in_proc: in_proc,
    })
}

fn zero_oid(kind: OidKind) -> Result<Oid, GateReject> {
    let zeros = [0u8; 32];
    Oid::from_bytes(kind, &zeros[..kind.digest_len()])
        .map_err(|e| GateReject::Internal(format!("zero oid error: {e}")))
}

fn zero_hex(kind: OidKind) -> String {
    "0".repeat(kind.hex_len())
}

pub(crate) fn branch_rule_matches(pattern: &str, branch: &str) -> bool {
    pattern == "*" || pattern == branch || arks_kinetic::glob_match(pattern, branch)
}

fn is_valid_refname(refname: &str) -> bool {
    !refname.is_empty()
        && !refname.starts_with('/')
        && !refname.ends_with('/')
        && !refname.contains("..")
        && !refname.contains('\\')
        && !refname.contains("@{")
        && !refname.bytes().any(|b| b <= 0x20 || b == 0x7f)
}

fn is_internal_arks_ref(refname: &str) -> bool {
    crate::advertise::is_internal_arks_ref(refname)
}

fn is_commit_ancestor(repo: &Repository, ancestor: Oid, descendant: Oid) -> bool {
    if ancestor == descendant {
        return true;
    }
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    queue.push_back(descendant);
    visited.insert(descendant);
    let mut steps = 0usize;
    while let Some(cur) = queue.pop_front() {
        steps += 1;
        if steps > 100_000 {
            break;
        }
        let Ok(obj) = repo.get_object(&cur) else {
            continue;
        };
        if obj.kind != ObjectKind::Commit {
            continue;
        }
        let Ok(commit) = Commit::decode(&obj.payload) else {
            continue;
        };
        for parent in commit.parents {
            if parent == ancestor {
                return true;
            }
            if visited.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    false
}

/// Verify that `commit_oid` exists as a `Commit` in `repo` and has a valid,
/// integrity-verified, chain-verified, passing (`exit_code == 0`) attestation in
/// `arks_kinetic::attest` bound to both `commit_oid` and its true `commit.tree`.
pub fn has_valid_passing_attestation(repo: &Repository, commit_oid: &Oid) -> bool {
    let Ok(raw) = repo.get_object(commit_oid) else {
        return false;
    };
    if raw.kind != ObjectKind::Commit {
        return false;
    }
    let Ok(commit) = Commit::decode(&raw.payload) else {
        return false;
    };
    let commit_hex = commit_oid.to_hex();
    let tree_hex = commit.tree.to_hex();
    let Ok(list) = arks_kinetic::list_attestations(repo.common_dir()) else {
        return false;
    };
    list.iter().any(|rec| {
        rec.commit_oid == commit_hex
            && rec.tree_oid == tree_hex
            && rec.passed()
            && rec.verify_integrity().unwrap_or(false)
            && arks_kinetic::verify_attestation_chain(repo.common_dir(), &rec.attest_oid).is_ok()
    })
}

/// Verify that `commit_oid` exists as a `Commit` in `repo` and has a valid,
/// integrity-verified, chain-verified, passing (`exit_code == 0`) attestation carrying
/// a cryptographically verified Ed25519 DSSE/SLSA v1.0 signature from a trusted key
/// bound to both `commit_oid` and its true `commit.tree`.
///
/// Fails closed if `commit_oid` is missing/non-commit, if no valid trusted key can be
/// resolved (falling back to `<active_forge_dir>/attestation_signing.pub` only when
/// `raw_keys` is empty), or if no signed passing attestation verifies cleanly.
pub fn has_valid_signed_dsse_attestation(
    repo: &Repository,
    commit_oid: &Oid,
    raw_keys: &[String],
) -> bool {
    let Ok(raw) = repo.get_object(commit_oid) else {
        return false;
    };
    if raw.kind != ObjectKind::Commit {
        return false;
    }
    let Ok(commit) = Commit::decode(&raw.payload) else {
        return false;
    };
    let mut trusted = Vec::new();
    if raw_keys.is_empty() {
        let active_pub =
            crate::web_ui::active_forge_dir(repo.common_dir()).join("attestation_signing.pub");
        let pub_path = if active_pub.exists() {
            active_pub
        } else {
            crate::web_ui::resolve_forge_file_for_read(repo.common_dir(), "attestation_signing.pub")
        };
        if let Ok(pub_raw) = fs::read_to_string(&pub_path)
            && let Ok(vk) = arks_kinetic::dsse::parse_ed25519_verifying_key(&pub_raw)
        {
            trusted.push(vk);
        }
    } else {
        for raw_key in raw_keys {
            if let Ok(vk) = arks_kinetic::dsse::parse_ed25519_verifying_key(raw_key) {
                trusted.push(vk);
            }
        }
    }
    if trusted.is_empty() {
        return false;
    }
    arks_kinetic::attest::has_valid_signed_attestation(
        repo.common_dir(),
        &commit_oid.to_hex(),
        &commit.tree.to_hex(),
        &trusted,
    )
    .unwrap_or(false)
}

/// Check non-bare checkout safety per `receive.denyCurrentBranch` / `receive.denyDeleteCurrent`.
///
/// Returns:
/// - `Ok(true)` when `receive.denyCurrentBranch=updateInstead` is configured, `refname` is
///   currently checked out, and the working tree is clean (caller must sync worktree after CAS).
/// - `Ok(false)` when bare, `refname` is not checked out, or config allows update without sync.
/// - `Err(GateReject::Conflict(..))` when updating/deleting the checked-out branch is refused
///   (default `refuse`) or the working tree has uncommitted changes under `updateInstead`.
pub fn check_non_bare_deny_current_branch(
    repo: &Repository,
    refname: &str,
    new_oid: Option<&Oid>,
) -> Result<bool, GateReject> {
    check_non_bare_deny_current_branch_with_default(repo, refname, new_oid, false)
}

/// Like [`check_non_bare_deny_current_branch`], except when `receive.denyCurrentBranch` is
/// unset in repository config and `default_update_instead` is `true` (used for interactive
/// Web UI merges/edits on a local non-bare checkout), defaults to guarded `updateInstead`
/// (still failing closed on dirty working trees and syncing both worktree and `.git/index`).
pub(crate) fn check_non_bare_deny_current_branch_with_default(
    repo: &Repository,
    refname: &str,
    new_oid: Option<&Oid>,
    default_update_instead: bool,
) -> Result<bool, GateReject> {
    let cfg = ConfigSet::load(Some(repo.git_dir()));
    if cfg.get_bool("core.bare") == Some(true) {
        return Ok(false);
    }
    let Some(work_tree) = repo.work_tree() else {
        return Ok(false);
    };
    let head_matches =
        matches!(repo.head_target(), Ok(RefTarget::Symbolic(ref sym)) if sym == refname);
    if !head_matches {
        return Ok(false);
    }

    if new_oid.is_none() {
        let mode = cfg
            .get("receive.denydeletecurrent")
            .unwrap_or_else(|| "refuse".to_string());
        return match mode.trim().to_ascii_lowercase().as_str() {
            "ignore" | "false" | "warn" => Ok(false),
            _ => Err(GateReject::Conflict(format!(
                "refusing to delete checked-out branch '{refname}' in non-bare repository (receive.denyDeleteCurrent)"
            ))),
        };
    }

    let mode = cfg.get("receive.denycurrentbranch").unwrap_or_else(|| {
        if default_update_instead {
            "updateInstead".to_string()
        } else {
            "refuse".to_string()
        }
    });
    match mode.trim().to_ascii_lowercase().as_str() {
        "ignore" | "false" | "warn" => Ok(false),
        "updateinstead" => {
            verify_worktree_clean_for_update_instead(
                repo,
                work_tree,
                refname,
                new_oid,
                cfg.autocrlf_to_lf(),
            )?;
            Ok(true)
        }
        _ => Err(GateReject::Conflict(format!(
            "refusing to update checked-out branch '{refname}' in non-bare repository (receive.denyCurrentBranch=refuse)"
        ))),
    }
}

fn read_worktree_entry_bytes(path: &Path) -> Option<(Vec<u8>, bool)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path).ok()?;
        Some((target.to_string_lossy().as_bytes().to_vec(), true))
    } else if meta.is_file() {
        Some((fs::read(path).ok()?, false))
    } else {
        None
    }
}

fn crlf_to_lf(bytes: &[u8]) -> Vec<u8> {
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

fn worktree_bytes_match_blob(
    repo: &Repository,
    disk_bytes: &[u8],
    is_symlink: bool,
    expected_oid: &Oid,
    autocrlf: bool,
) -> Result<bool, GateReject> {
    let format = repo.object_format();
    let actual_oid = RawObject::new(ObjectKind::Blob, disk_bytes.to_vec())
        .oid(format)
        .map_err(|e| GateReject::Internal(format!("blob hash error: {e}")))?;
    if actual_oid == *expected_oid {
        return Ok(true);
    }
    if !is_symlink
        && autocrlf
        && !disk_bytes[..disk_bytes.len().min(8000)].contains(&0)
        && disk_bytes.windows(2).any(|w| w == b"\r\n")
    {
        let normalized = crlf_to_lf(disk_bytes);
        let norm_oid = RawObject::new(ObjectKind::Blob, normalized)
            .oid(format)
            .map_err(|e| GateReject::Internal(format!("blob hash error: {e}")))?;
        return Ok(norm_oid == *expected_oid);
    }
    Ok(false)
}

fn verify_worktree_clean_for_update_instead(
    repo: &Repository,
    work_tree: &Path,
    refname: &str,
    new_oid: Option<&Oid>,
    autocrlf: bool,
) -> Result<(), GateReject> {
    let head_files = match repo.refs().resolve(refname).ok() {
        Some(cur_head) => commit_tree_map(repo, &cur_head)
            .map_err(|e| GateReject::Internal(format!("failed to read HEAD tree: {e}")))?,
        None => HashMap::new(),
    };

    for (rel_path, expected_oid) in &head_files {
        if !is_safe_worktree_rel_path(rel_path) {
            return Err(GateReject::Conflict(format!(
                "refusing updateInstead on '{refname}': unsafe path '{rel_path}'"
            )));
        }
        let full = work_tree.join(rel_path);
        let Some((disk_bytes, is_symlink)) = read_worktree_entry_bytes(&full) else {
            return Err(GateReject::Conflict(format!(
                "refusing updateInstead on '{refname}': working tree has missing or modified tracked path '{rel_path}'"
            )));
        };
        if !worktree_bytes_match_blob(repo, &disk_bytes, is_symlink, expected_oid, autocrlf)? {
            return Err(GateReject::Conflict(format!(
                "refusing updateInstead on '{refname}': working tree has uncommitted modifications at '{rel_path}'"
            )));
        }
    }

    if let Some(target_oid) = new_oid
        && let Ok(new_files) = commit_tree_map(repo, target_oid)
    {
        for (rel_path, new_blob_oid) in new_files {
            if head_files.contains_key(&rel_path) {
                continue;
            }
            if !is_safe_worktree_rel_path(&rel_path) {
                return Err(GateReject::Conflict(format!(
                    "refusing updateInstead on '{refname}': unsafe target path '{rel_path}'"
                )));
            }
            let full = work_tree.join(&rel_path);
            if fs::symlink_metadata(&full).is_ok() {
                let matches_new = read_worktree_entry_bytes(&full)
                    .and_then(|(b, is_sym)| {
                        worktree_bytes_match_blob(repo, &b, is_sym, &new_blob_oid, autocrlf).ok()
                    })
                    .unwrap_or(false);
                if !matches_new {
                    return Err(GateReject::Conflict(format!(
                        "refusing updateInstead on '{refname}': untracked working tree file '{rel_path}' would be overwritten"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn is_safe_worktree_rel_path(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.ends_with('/')
        && !rel.contains('\\')
        && !rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == ".." || seg == ".git")
}

fn flatten_tree_with_modes(
    repo: &Repository,
    tree_oid: &Oid,
    prefix: &str,
    out: &mut HashMap<String, (TreeMode, Oid)>,
) -> Result<(), GateReject> {
    let raw = repo
        .get_object(tree_oid)
        .map_err(|e| GateReject::Internal(format!("worktree sync load tree: {e}")))?;
    if raw.kind != ObjectKind::Tree {
        return Err(GateReject::Internal(
            "worktree sync: object is not a tree".into(),
        ));
    }
    let tree = arks_object::Tree::decode(&raw.payload, repo.oid_kind())
        .map_err(|e| GateReject::Internal(format!("worktree sync decode tree: {e}")))?;
    for entry in tree.entries {
        let path = if prefix.is_empty() {
            entry.name
        } else {
            format!("{prefix}/{}", entry.name)
        };
        if entry.mode == TreeMode::Tree {
            flatten_tree_with_modes(repo, &entry.oid, &path, out)?;
        } else {
            out.insert(path, (entry.mode, entry.oid));
        }
    }
    Ok(())
}

pub(crate) fn sync_worktree_for_update_instead(
    repo: &Repository,
    old_head: Option<&Oid>,
    new_oid: &Oid,
) -> Result<(), GateReject> {
    let Some(work_tree) = repo.work_tree() else {
        return Ok(());
    };
    let old_files = old_head
        .and_then(|o| commit_tree_map(repo, o).ok())
        .unwrap_or_default();
    let new_commit_raw = repo
        .get_object(new_oid)
        .map_err(|e| GateReject::Internal(format!("worktree sync load commit: {e}")))?;
    let new_commit = Commit::decode(&new_commit_raw.payload)
        .map_err(|e| GateReject::Internal(format!("worktree sync decode commit: {e}")))?;
    let mut new_map: HashMap<String, (TreeMode, Oid)> = HashMap::new();
    flatten_tree_with_modes(repo, &new_commit.tree, "", &mut new_map)?;

    // Remove tracked files deleted in the new commit.
    for old_path in old_files.keys() {
        if !new_map.contains_key(old_path) && is_safe_worktree_rel_path(old_path) {
            let full = work_tree.join(old_path);
            let _ = fs::remove_file(&full);
            let mut cur = full.parent();
            while let Some(dir) = cur {
                if dir == work_tree {
                    break;
                }
                if fs::remove_dir(dir).is_err() {
                    break;
                }
                cur = dir.parent();
            }
        }
    }

    // Materialize added or modified files in the new commit.
    for (rel_path, (mode, blob_oid)) in &new_map {
        if !is_safe_worktree_rel_path(rel_path) {
            continue;
        }
        if mode == &TreeMode::Gitlink {
            continue;
        }
        if old_files.get(rel_path) == Some(blob_oid) && work_tree.join(rel_path).exists() {
            continue;
        }
        let Ok(blob) = repo.get_object(blob_oid) else {
            continue;
        };
        let full = work_tree.join(rel_path);
        if let Some(parent) = full.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::remove_file(&full);
        #[cfg(unix)]
        if mode == &TreeMode::Symlink {
            let target = String::from_utf8_lossy(&blob.payload);
            let _ = std::os::unix::fs::symlink(target.as_ref(), &full);
            continue;
        }
        if fs::write(&full, &blob.payload).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perm = if mode == &TreeMode::Executable {
                    0o755
                } else {
                    0o644
                };
                let _ = fs::set_permissions(&full, fs::Permissions::from_mode(perm));
            }
        }
    }

    // Atomically synchronize `.git/index` to `new_commit.tree` so `git status` and
    // `git diff --cached` never see reverse-deletions after non-bare checkout updates.
    sync_index_for_tree_map(repo, work_tree, &new_map)?;
    Ok(())
}

fn sync_index_for_tree_map(
    repo: &Repository,
    work_tree: &Path,
    new_map: &HashMap<String, (TreeMode, Oid)>,
) -> Result<(), GateReject> {
    let mut entries = Vec::with_capacity(new_map.len());
    for (rel_path, (mode, oid)) in new_map {
        let mode_u32 = match mode {
            TreeMode::Gitlink => 0o160000,
            TreeMode::Symlink => 0o120000,
            TreeMode::Executable => 0o100755,
            TreeMode::File | TreeMode::Tree => 0o100644,
        };
        let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec, dev, ino, uid, gid, size) =
            if *mode == TreeMode::Gitlink {
                (0, 0, 0, 0, 0, 0, 0, 0, 0)
            } else if let Ok(meta) = fs::symlink_metadata(work_tree.join(rel_path)) {
                let (ms, mn) = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| (d.as_secs() as u32, d.subsec_nanos()))
                    .unwrap_or((0, 0));
                let sz = meta.len().min(u32::MAX as u64) as u32;
                #[cfg(unix)]
                let (cs, cn, d, i, u, g) = {
                    use std::os::unix::fs::MetadataExt;
                    (
                        meta.ctime() as u32,
                        meta.ctime_nsec() as u32,
                        meta.dev() as u32,
                        meta.ino() as u32,
                        meta.uid(),
                        meta.gid(),
                    )
                };
                #[cfg(not(unix))]
                let (cs, cn, d, i, u, g) = (ms, mn, 0u32, 0u32, 0u32, 0u32);
                (cs, cn, ms, mn, d, i, u, g, sz)
            } else {
                (0, 0, 0, 0, 0, 0, 0, 0, 0)
            };
        let flags = rel_path.len().min(0x0fff) as u16;
        entries.push(arks_index::IndexEntry {
            ctime_sec,
            ctime_nsec,
            mtime_sec,
            mtime_nsec,
            dev,
            ino,
            mode: mode_u32,
            uid,
            gid,
            size,
            oid: *oid,
            flags,
            flags_extended: None,
            path: rel_path.clone(),
        });
    }
    arks_index::sort_entries(&mut entries);
    let idx = arks_index::Index {
        version: 2,
        entries,
        extensions: Vec::new(),
    };
    let encoded = idx
        .write(repo.oid_kind())
        .map_err(|e| GateReject::Internal(format!("index encode failed: {e}")))?;
    arks_index::write_index_locked(&repo.index_path(), &encoded)
        .map_err(|e| GateReject::Internal(format!("index write failed: {e}")))?;
    Ok(())
}

/// Enforce internal ref isolation, archived-repo immutability, `ForgeStore.branch_rules`
/// (`block_delete`, `block_force_push`, `require_attestation`, `require_signed_attestation`),
/// non-ff rules, and the installed process-wide [`PushPolicy`](crate::push_policy::PushPolicy).
pub fn enforce_branch_rules_and_policy(
    repo: &Repository,
    upd: &GatedRefUpdate,
) -> Result<(), GateReject> {
    if !is_valid_refname(&upd.refname) {
        return Err(GateReject::Forbidden(format!(
            "invalid ref name '{}'",
            upd.refname
        )));
    }
    // (a) Internal `refs/arks/*` confidentiality unless explicitly allowed.
    if !upd.allow_internal_arks_ref && is_internal_arks_ref(&upd.refname) {
        return Err(GateReject::Forbidden(format!(
            "ref '{}' is reserved for internal arks metadata",
            upd.refname
        )));
    }

    // (b) ForgeStore corrupt (fail-closed) and archived checks.
    let store = ForgeStore::load_shared(repo.common_dir());
    if store.corrupt {
        return Err(GateReject::Internal(
            "forge store is corrupted; refusing ref update (fail-closed)".into(),
        ));
    }
    if store.archived {
        return Err(GateReject::Forbidden(
            "repository is archived (read-only)".into(),
        ));
    }

    let live_old = repo.refs().resolve(&upd.refname).ok();

    // Enforce fast-forward unless caller explicitly opted in to non-ff.
    if let (Some(old_oid), Some(new_oid)) = (live_old, upd.new_oid)
        && old_oid != new_oid
        && !upd.allow_non_ff
        && !is_commit_ancestor(repo, old_oid, new_oid)
    {
        return Err(GateReject::Conflict(format!(
            "non-fast-forward update rejected for '{}'",
            upd.refname
        )));
    }

    // (c) `ForgeStore.branch_rules` enforcement for `refs/heads/<branch>`.
    if let Some(branch) = upd.refname.strip_prefix("refs/heads/") {
        let matching: Vec<_> = store
            .branch_rules
            .iter()
            .filter(|r| branch_rule_matches(&r.pattern, branch))
            .collect();

        if upd.new_oid.is_none() {
            if matching.iter().any(|r| r.block_delete) {
                return Err(GateReject::Forbidden(format!(
                    "branch deletion of '{branch}' blocked by branch protection rule"
                )));
            }
        } else if let Some(new_oid) = upd.new_oid {
            if let Some(old_oid) = live_old
                && old_oid != new_oid
                && matching.iter().any(|r| r.block_force_push)
                && !is_commit_ancestor(repo, old_oid, new_oid)
            {
                return Err(GateReject::Forbidden(format!(
                    "force push to '{branch}' blocked by branch protection rule"
                )));
            }
            if matching.iter().any(|r| r.require_attestation)
                && !has_valid_passing_attestation(repo, &new_oid)
            {
                return Err(GateReject::PreconditionFailed(format!(
                    "branch '{branch}' requires a valid passing verification attestation for commit {}",
                    new_oid.to_hex()
                )));
            }
            for rule in matching.iter().filter(|r| r.require_signed_attestation) {
                if !has_valid_signed_dsse_attestation(
                    repo,
                    &new_oid,
                    &rule.trusted_attestation_keys,
                ) {
                    return Err(GateReject::PreconditionFailed(format!(
                        "branch '{branch}' requires a cryptographically signed DSSE/SLSA verification attestation for commit {}",
                        new_oid.to_hex()
                    )));
                }
            }
        }
    }

    // (d) Process-wide `installed_push_policy()` rulesets.
    if let Some(policy) = installed_push_policy() {
        let zero = zero_oid(repo.oid_kind())?;
        let old = upd.old_oid.or(live_old).unwrap_or(zero);
        let new = upd.new_oid.unwrap_or(zero);
        let ref_upd = RefUpdate {
            name: upd.refname.clone(),
            old,
            new,
        };
        let results = verdicts(Some(policy.as_ref()), repo, &upd.pusher, &[ref_upd]);
        if let Some(Some(reason)) = results.into_iter().next() {
            return Err(GateReject::Forbidden(reason));
        }
    }

    Ok(())
}

/// Apply a single gated ref update acquiring the per-repository [`RefGateGuard`].
/// Drops [`RefGateGuard`] BEFORE dispatching synchronous webhooks and CI workflows.
pub fn apply_gated_ref_update(
    repo: &mut Repository,
    upd: &GatedRefUpdate,
) -> Result<(), GateReject> {
    let guard = acquire_repo_ref_lock(repo.common_dir()).map_err(GateReject::Internal)?;
    let live_old = apply_gated_ref_update_locked_full(repo, upd, &guard, true, false)?;
    drop(guard);
    post_receive_external_effects(
        repo,
        &[(upd.refname.clone(), live_old, upd.new_oid)],
        upd.trigger_ci,
    );
    Ok(())
}

/// Apply a single gated ref update when the caller already holds [`RefGateGuard`]
/// for `repo.common_dir()`. Executes only lock-scoped effects (`update_server_info` +
/// OD-1 conditional `K-Journal` reconciliation); callers needing external webhooks/CI
/// should invoke [`post_receive_external_effects`] after dropping `guard`.
pub fn apply_gated_ref_update_locked(
    repo: &mut Repository,
    upd: &GatedRefUpdate,
    guard: &RefGateGuard,
) -> Result<(), GateReject> {
    apply_gated_ref_update_locked_full(repo, upd, guard, true, false).map(|_| ())
}

/// Interactive Web UI / local `arks ui` entry point: respects explicit `receive.denyCurrentBranch`
/// config, and when unset defaults to guarded `updateInstead` (failing closed on dirty worktrees
/// while syncing both working tree and `.git/index` when clean).
/// Drops [`RefGateGuard`] BEFORE dispatching synchronous webhooks and CI workflows.
pub(crate) fn apply_gated_ref_update_interactive(
    repo: &mut Repository,
    upd: &GatedRefUpdate,
) -> Result<(), GateReject> {
    let guard = acquire_repo_ref_lock(repo.common_dir()).map_err(GateReject::Internal)?;
    let live_old = apply_gated_ref_update_locked_full(repo, upd, &guard, true, true)?;
    drop(guard);
    post_receive_external_effects(
        repo,
        &[(upd.refname.clone(), live_old, upd.new_oid)],
        upd.trigger_ci,
    );
    Ok(())
}

pub(crate) fn apply_gated_ref_update_locked_interactive_opts(
    repo: &mut Repository,
    upd: &GatedRefUpdate,
    guard: &RefGateGuard,
    reconcile_kinetic: bool,
) -> Result<(), GateReject> {
    apply_gated_ref_update_locked_full(repo, upd, guard, reconcile_kinetic, true).map(|_| ())
}

fn apply_gated_ref_update_locked_full(
    repo: &mut Repository,
    upd: &GatedRefUpdate,
    guard: &RefGateGuard,
    reconcile_kinetic: bool,
    default_update_instead: bool,
) -> Result<Option<Oid>, GateReject> {
    let repo_key = canonical_repo_key(repo.common_dir());
    if guard.common_dir_key != repo_key {
        return Err(GateReject::Internal(
            "RefGateGuard held for a different repository".into(),
        ));
    }

    let live_old = repo.refs().resolve(&upd.refname).ok();
    if let Some(expected_old) = upd.old_oid {
        match live_old {
            Some(actual) if actual == expected_old => {}
            Some(actual) => {
                return Err(GateReject::Conflict(format!(
                    "CAS mismatch on '{}': expected {}, found {}",
                    upd.refname,
                    expected_old.to_hex(),
                    actual.to_hex()
                )));
            }
            None => {
                return Err(GateReject::Conflict(format!(
                    "CAS mismatch on '{}': expected {}, ref does not exist",
                    upd.refname,
                    expected_old.to_hex()
                )));
            }
        }
    }

    if let Some(new_oid) = upd.new_oid
        && repo.get_object(&new_oid).is_err()
    {
        return Err(GateReject::PreconditionFailed(format!(
            "target object {} missing from repository object store",
            new_oid.to_hex()
        )));
    }

    enforce_branch_rules_and_policy(repo, upd)?;
    let should_update_worktree = check_non_bare_deny_current_branch_with_default(
        repo,
        &upd.refname,
        upd.new_oid.as_ref(),
        default_update_instead,
    )?;

    let old_hex = live_old
        .map(|o| o.to_hex())
        .unwrap_or_else(|| zero_hex(repo.oid_kind()));
    let new_hex = upd
        .new_oid
        .map(|o| o.to_hex())
        .unwrap_or_else(|| zero_hex(repo.oid_kind()));
    let stdin_line = format!("{old_hex} {new_hex} {}\n", upd.refname);
    let hook_env = HookEnv::default();

    if run_pre_receive(repo.git_dir(), stdin_line.as_bytes(), &hook_env)
        .map_err(|e| GateReject::Internal(e.to_string()))?
        == HookGate::Decline
    {
        return Err(GateReject::Forbidden("pre-receive hook declined".into()));
    }
    if run_update(repo.git_dir(), &upd.refname, &old_hex, &new_hex, &hook_env)
        .map_err(|e| GateReject::Internal(e.to_string()))?
        == HookGate::Decline
    {
        return Err(GateReject::Forbidden("update hook declined".into()));
    }

    if let Some(new_oid) = upd.new_oid {
        repo.refs_mut()
            .update(&upd.refname, &new_oid, live_old.as_ref())
            .map_err(|e| GateReject::Conflict(format!("atomic ref update failed: {e}")))?;
        if should_update_worktree
            && let Err(rej) = sync_worktree_for_update_instead(repo, live_old.as_ref(), &new_oid)
        {
            if let Some(prev) = live_old.as_ref() {
                let _ = repo.refs_mut().update(&upd.refname, prev, Some(&new_oid));
            } else {
                let _ = repo.refs_mut().delete(&upd.refname, Some(&new_oid));
            }
            return Err(rej);
        }
    } else {
        repo.refs_mut()
            .delete(&upd.refname, live_old.as_ref())
            .map_err(|e| GateReject::Conflict(format!("atomic ref delete failed: {e}")))?;
    }

    run_post_receive(repo.git_dir(), stdin_line.as_bytes(), &hook_env);
    run_post_update(repo.git_dir(), &[upd.refname.as_str()], &hook_env);

    post_receive_locked_effects(
        repo,
        &[(upd.refname.clone(), live_old, upd.new_oid)],
        reconcile_kinetic,
    );
    Ok(live_old)
}

/// Shared post-receive side effects combining lock-scoped repository refreshes and
/// external notifications:
/// 1. Refresh dumb HTTP `info/refs` & `objects/info/packs` (best-effort).
/// 2. Conditional `K-Journal` reconciliation ONLY when `arks_kinetic::is_kinetic_enabled`
///    is already true on the repository (**OD-1 zero-coercion invariant**).
/// 3. Dispatch signed `"push"` webhook events for non-internal refs.
/// 4. Trigger opt-in local Actions CI workflows when `trigger_ci` is true.
pub fn post_receive_side_effects(
    repo: &Repository,
    updates: &[(String, Option<Oid>, Option<Oid>)],
    trigger_ci: bool,
) {
    post_receive_locked_effects(repo, updates, true);
    post_receive_external_effects(repo, updates, trigger_ci);
}

/// Lock-scoped post-receive effects (run while holding [`RefGateGuard`]):
/// 1. Best-effort dumb HTTP `info/refs` & `objects/info/packs` refresh.
/// 2. Conditional OD-1 `K-Journal` reconciliation when Kinetic Mode is already enabled.
pub(crate) fn post_receive_locked_effects(
    repo: &Repository,
    updates: &[(String, Option<Oid>, Option<Oid>)],
    reconcile_kinetic: bool,
) {
    if updates.is_empty() {
        return;
    }

    // 1. Best-effort dumb HTTP metadata refresh (`info/refs`, `objects/info/packs`).
    let _ = crate::dumb::update_server_info(repo);

    // 2. OD-1: reconcile into K-Journal ONLY when Kinetic Mode is already enabled.
    if reconcile_kinetic
        && arks_kinetic::is_kinetic_enabled(repo.common_dir())
        && let Ok(kstore) = arks_kinetic::KineticStore::open(repo.common_dir())
    {
        let _ = kstore.reconcile_external_git(repo, "server");
    }
}

/// External post-receive effects (MUST run AFTER dropping [`RefGateGuard`]):
/// 3. Dispatch signed `"push"` webhook events for public/normal refs.
/// 4. Trigger opt-in local Actions CI workflows when `trigger_ci` is true.
pub(crate) fn post_receive_external_effects(
    repo: &Repository,
    updates: &[(String, Option<Oid>, Option<Oid>)],
    trigger_ci: bool,
) {
    if updates.is_empty() {
        return;
    }

    // 3. Dispatch `"push"` webhooks for public/normal refs (skip internal `refs/arks/*`).
    let zero = zero_hex(repo.oid_kind());
    let mut has_non_internal_update = false;
    for (refname, old_oid, new_oid) in updates {
        if is_internal_arks_ref(refname) {
            continue;
        }
        if new_oid.is_some() {
            has_non_internal_update = true;
        }
        let before = old_oid.map(|o| o.to_hex()).unwrap_or_else(|| zero.clone());
        let after = new_oid.map(|o| o.to_hex()).unwrap_or_else(|| zero.clone());
        let payload = serde_json::json!({
            "event": "push",
            "ref": refname,
            "before": before,
            "after": after,
        })
        .to_string();
        crate::web_ui::dispatch_webhook_event(repo.common_dir(), "push", &payload);
    }

    // 4. Trigger opt-in local Actions CI workflows.
    if trigger_ci && has_non_internal_update {
        crate::web_ui::trigger_event_workflows(repo.common_dir(), "push");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::store::BranchRule;
    use arks_kinetic::{AttestationSpec, ChangeUid, record_attestation};
    use arks_object::{Signature, Tree, TreeEntry};
    use arks_store::ObjectStore;
    use tempfile::TempDir;

    fn make_commit(
        repo: &mut Repository,
        parents: Vec<Oid>,
        files: &[(&str, &[u8])],
        msg: &str,
    ) -> (Oid, Oid) {
        let fmt = repo.object_format();
        let mut entries = Vec::new();
        for (name, content) in files {
            let blob_oid = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Blob, content.to_vec()))
                .unwrap();
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: (*name).to_string(),
                oid: blob_oid,
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let tree_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Tree, Tree { entries }.encode().unwrap()),
            )
            .unwrap();
        let sig = Signature {
            name: "test".into(),
            email: "test@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: tree_oid,
            parents,
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: msg.into(),
        };
        let oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();
        (oid, tree_oid)
    }

    fn init_bare_classic(root: &Path) -> (Repository, Oid) {
        fs::create_dir_all(root.join("objects")).unwrap();
        fs::create_dir_all(root.join("refs/heads")).unwrap();
        fs::write(root.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(root.join("config"), b"[core]\n\tbare = true\n").unwrap();
        let mut repo = Repository::open(root).unwrap();
        let (c1, _) = make_commit(&mut repo, Vec::new(), &[("a.txt", b"v1\n")], "init\n");
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();
        (repo, c1)
    }

    fn init_non_bare(root: &Path) -> (Repository, Oid) {
        let git_dir = root.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(git_dir.join("config"), b"[core]\n\tbare = false\n").unwrap();
        fs::write(root.join("a.txt"), b"v1\n").unwrap();
        let mut repo = Repository::open(&git_dir).unwrap();
        let (c1, _) = make_commit(&mut repo, Vec::new(), &[("a.txt", b"v1\n")], "init\n");
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();
        (repo, c1)
    }

    #[test]
    fn ref_gate_rejects_internal_refs_and_archived_and_respects_od1() {
        let tmp = TempDir::new().unwrap();
        let (mut repo, c1) = init_bare_classic(tmp.path());
        let (c2, _) = make_commit(&mut repo, vec![c1], &[("a.txt", b"v2\n")], "second\n");

        // Internal refs/arks/* rejected unless allow_internal_arks_ref is true.
        let bad_internal = GatedRefUpdate {
            refname: "refs/arks/keep/fake".into(),
            old_oid: None,
            new_oid: Some(c2),
            allow_non_ff: true,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &bad_internal),
            Err(GateReject::Forbidden(_))
        ));

        // Normal update succeeds AND preserves OD-1 (does not create `.git/arks/kinetic/`).
        let good = GatedRefUpdate {
            refname: "refs/heads/main".into(),
            old_oid: Some(c1),
            new_oid: Some(c2),
            allow_non_ff: false,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        apply_gated_ref_update(&mut repo, &good).unwrap();
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c2);
        assert!(
            !arks_kinetic::kinetic_root(repo.common_dir()).exists(),
            "OD-1 violated: RefUpdateGate created arks/kinetic/ on a classic repository"
        );
        assert!(
            !repo.common_dir().join("arks-ref-gate.lock").exists(),
            "legacy arks-ref-gate.lock must never be created"
        );
        assert!(
            repo.common_dir().join("info/refs").is_file(),
            "RefUpdateGate must refresh dumb HTTP info/refs"
        );

        // Archived repo rejects updates.
        ForgeStore::update(repo.common_dir(), |s| s.archived = true).unwrap();
        let (c3, _) = make_commit(&mut repo, vec![c2], &[("a.txt", b"v3\n")], "third\n");
        let archived_upd = GatedRefUpdate {
            refname: "refs/heads/main".into(),
            old_oid: Some(c2),
            new_oid: Some(c3),
            allow_non_ff: false,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &archived_upd),
            Err(GateReject::Forbidden(_))
        ));
    }

    #[test]
    fn ref_gate_permits_refs_notes_arks_meta_while_blocking_internal_refs_arks() {
        assert!(!is_internal_arks_ref("refs/notes/arks/meta"));
        assert!(!is_internal_arks_ref("refs/notes/arks/ops"));
        assert!(!crate::advertise::is_internal_arks_ref(
            "refs/notes/arks/meta"
        ));
        assert!(is_internal_arks_ref("refs/arks/keep/abc123"));
        assert!(is_internal_arks_ref("refs/arks/fabric/alice/change1"));
        assert!(is_internal_arks_ref("REFS/ARKS/keep/mixed"));

        let tmp = TempDir::new().unwrap();
        let (mut repo, c1) = init_bare_classic(tmp.path());

        // Standard git-notes ref `refs/notes/arks/meta` MUST pass through RefUpdateGate.
        let notes_upd = GatedRefUpdate {
            refname: "refs/notes/arks/meta".into(),
            old_oid: None,
            new_oid: Some(c1),
            allow_non_ff: true,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        apply_gated_ref_update(&mut repo, &notes_upd)
            .expect("refs/notes/arks/meta must be allowed through RefUpdateGate");
        assert_eq!(repo.refs().resolve("refs/notes/arks/meta").unwrap(), c1);

        // Internal `refs/arks/keep/*` and `refs/arks/fabric/*` remain strictly forbidden.
        for blocked in ["refs/arks/keep/pin1", "refs/arks/fabric/alice/uid1"] {
            let upd = GatedRefUpdate {
                refname: blocked.into(),
                old_oid: None,
                new_oid: Some(c1),
                allow_non_ff: true,
                pusher: Pusher::local(),
                allow_internal_arks_ref: false,
                trigger_ci: false,
            };
            assert!(
                matches!(
                    apply_gated_ref_update(&mut repo, &upd),
                    Err(GateReject::Forbidden(_))
                ),
                "internal ref {blocked} must be rejected by RefUpdateGate"
            );
        }
    }

    #[test]
    fn ref_gate_enforces_branch_rules_delete_force_push_and_attestation() {
        let tmp = TempDir::new().unwrap();
        let (mut repo, c1) = init_bare_classic(tmp.path());
        let (c2, c2_tree) = make_commit(&mut repo, vec![c1], &[("a.txt", b"v2\n")], "c2\n");
        let (c_div, _) = make_commit(&mut repo, Vec::new(), &[("a.txt", b"div\n")], "div\n");

        ForgeStore::update(repo.common_dir(), |s| {
            s.branch_rules.push(BranchRule {
                pattern: "main".into(),
                require_pr: false,
                block_force_push: true,
                block_delete: true,
                required_reviews: 0,
                require_attestation: true,
                require_signed_attestation: false,
                trusted_attestation_keys: Vec::new(),
            });
        })
        .unwrap();

        // Deletion blocked.
        let del = GatedRefUpdate {
            refname: "refs/heads/main".into(),
            old_oid: Some(c1),
            new_oid: None,
            allow_non_ff: true,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &del),
            Err(GateReject::Forbidden(_))
        ));

        // Force-push blocked even when allow_non_ff is true.
        let force = GatedRefUpdate {
            refname: "refs/heads/main".into(),
            old_oid: Some(c1),
            new_oid: Some(c_div),
            allow_non_ff: true,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &force),
            Err(GateReject::Forbidden(_))
        ));

        // Fast-forward without attestation blocked with PreconditionFailed.
        let ff = GatedRefUpdate {
            refname: "refs/heads/main".into(),
            old_oid: Some(c1),
            new_oid: Some(c2),
            allow_non_ff: false,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &ff),
            Err(GateReject::PreconditionFailed(_))
        ));

        // Failing attestation still rejected.
        record_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: ChangeUid::generate().to_base32(),
                commit_oid: c2.to_hex(),
                tree_oid: c2_tree.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 1,
                stdout_digest: arks_kinetic::atomic::sha256_hex(b"fail"),
                policy_id: "ci".into(),
                actor: "bot".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &ff),
            Err(GateReject::PreconditionFailed(_))
        ));

        // Passing attestation bound to true commit.tree allows the update!
        record_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: ChangeUid::generate().to_base32(),
                commit_oid: c2.to_hex(),
                tree_oid: c2_tree.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: arks_kinetic::atomic::sha256_hex(b"ok"),
                policy_id: "ci".into(),
                actor: "bot".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();
        apply_gated_ref_update(&mut repo, &ff).unwrap();
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c2);
    }

    #[test]
    fn non_bare_deny_current_branch_refuses_by_default_and_handles_update_instead() {
        let tmp = TempDir::new().unwrap();
        let (mut repo, c1) = init_non_bare(tmp.path());
        let (c2, _) = make_commit(&mut repo, vec![c1], &[("a.txt", b"v2\n")], "v2\n");

        // Default receive.denyCurrentBranch=refuse rejects checked-out main.
        let upd = GatedRefUpdate {
            refname: "refs/heads/main".into(),
            old_oid: Some(c1),
            new_oid: Some(c2),
            allow_non_ff: false,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &upd),
            Err(GateReject::Conflict(_))
        ));
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c1);

        // Configure updateInstead: dirty worktree must still be refused!
        fs::write(
            repo.git_dir().join("config"),
            b"[core]\n\tbare = false\n[receive]\n\tdenyCurrentBranch = updateInstead\n",
        )
        .unwrap();
        fs::write(tmp.path().join("a.txt"), b"dirty local edit\n").unwrap();
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &upd),
            Err(GateReject::Conflict(_))
        ));

        // Clean worktree succeeds and updates worktree file to v2!
        fs::write(tmp.path().join("a.txt"), b"v1\n").unwrap();
        apply_gated_ref_update(&mut repo, &upd).unwrap();
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c2);
        assert_eq!(
            fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
            "v2\n"
        );
    }

    #[test]
    fn ref_gate_reclaims_stale_lockfile() {
        let tmp = TempDir::new().unwrap();
        let lock_path = ref_gate_lock_path(tmp.path());
        assert_eq!(
            lock_path,
            tmp.path().join("arks").join("locks").join("ref-gate.lock")
        );
        fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        fs::write(&lock_path, b"pid=999999\n").unwrap();
        std::thread::sleep(Duration::from_millis(15));
        let guard =
            acquire_file_lock_with(&lock_path, Duration::from_millis(5), Duration::from_secs(2))
                .expect("stale ref gate lockfile must be reclaimed");
        assert!(lock_path.is_file());
        drop(guard);
        assert!(!lock_path.exists());

        #[cfg(target_os = "linux")]
        {
            fs::write(&lock_path, b"pid=999999999\n").unwrap();
            let guard = acquire_file_lock_with(
                &lock_path,
                Duration::from_secs(300),
                Duration::from_secs(2),
            )
            .expect("dead-PID ref-gate.lock must be reclaimed immediately");
            drop(guard);
            assert!(!lock_path.exists());
        }
    }

    #[test]
    fn ref_gate_drops_lock_before_webhook_dispatch() {
        use crate::web_ui::allow_loopback_webhooks_for_repo;
        use crate::web_ui::store::WebhookRecord;
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let tmp = TempDir::new().unwrap();
        let (mut repo, c1) = init_bare_classic(tmp.path());
        let (c2, _) = make_commit(&mut repo, vec![c1], &[("a.txt", b"v2\n")], "v2\n");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let common_dir_bg = repo.common_dir().to_path_buf();
        let lock_path_bg = ref_gate_lock_path(&common_dir_bg);

        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut req = Vec::new();
            let mut buf = [0u8; 2048];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        req.extend_from_slice(&buf[..n]);
                        if header_end.is_none()
                            && let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            header_end = Some(pos + 4);
                            let hdrs = String::from_utf8_lossy(&req[..pos]);
                            for line in hdrs.lines() {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.trim().eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        if let Some(end) = header_end
                            && req.len() >= end + content_len
                        {
                            break;
                        }
                    }
                }
            }
            let lock_file_absent = !lock_path_bg.exists();
            // Acquiring the repository ref gate lock inside the synchronous webhook receiver
            // would deadlock if RefGateGuard were still held during webhook dispatch.
            let acquired_while_in_webhook = acquire_repo_ref_lock(&common_dir_bg).is_ok();
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            (lock_file_absent, acquired_while_in_webhook)
        });

        let _loopback_guard = allow_loopback_webhooks_for_repo(repo.common_dir());
        ForgeStore::update(repo.common_dir(), |s| {
            s.next_webhook_id = 2;
            s.webhooks.push(WebhookRecord {
                id: 1,
                url: format!("http://{addr}/hook"),
                secret: "sec".into(),
                events: vec!["push".into()],
                active: true,
                created_at: 1,
            });
        })
        .unwrap();

        let upd = GatedRefUpdate {
            refname: "refs/heads/main".into(),
            old_oid: Some(c1),
            new_oid: Some(c2),
            allow_non_ff: false,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        apply_gated_ref_update(&mut repo, &upd).unwrap();

        let (lock_file_absent, acquired_while_in_webhook) = srv.join().unwrap();
        assert!(
            lock_file_absent,
            "arks/locks/ref-gate.lock must be removed before synchronous webhook dispatch"
        );
        assert!(
            acquired_while_in_webhook,
            "RefGateGuard must be dropped before synchronous webhook dispatch"
        );
        let st = ForgeStore::load_shared(repo.common_dir());
        assert_eq!(st.webhook_deliveries.len(), 1);
        assert_eq!(st.webhook_deliveries[0].status, 200);
    }

    #[test]
    fn update_instead_accepts_crlf_checkout_when_core_autocrlf_enabled() {
        let tmp = TempDir::new().unwrap();
        let wt = tmp.path();
        let git_dir = wt.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            git_dir.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tautocrlf = true\n[receive]\n\tdenyCurrentBranch = updateInstead\n",
        )
        .unwrap();
        let mut repo = Repository::open(&git_dir).unwrap();
        let (c1, _) = make_commit(&mut repo, vec![], &[("f.txt", b"line1\nline2\n")], "c1\n");
        let (c2, _) = make_commit(&mut repo, vec![c1], &[("f.txt", b"line1\nline3\n")], "c2\n");
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();

        // Simulate Windows Git checkout with CRLF on disk matching LF blob in HEAD.
        fs::write(wt.join("f.txt"), b"line1\r\nline2\r\n").unwrap();
        assert!(
            check_non_bare_deny_current_branch(&repo, "refs/heads/main", Some(&c2)).unwrap(),
            "CRLF checkout of LF blob must be considered clean when core.autocrlf=true"
        );

        // Actual content modification must still fail closed with 409 Conflict.
        fs::write(wt.join("f.txt"), b"line1\r\ndirty\r\n").unwrap();
        assert!(
            matches!(
                check_non_bare_deny_current_branch(&repo, "refs/heads/main", Some(&c2)),
                Err(GateReject::Conflict(_))
            ),
            "actual uncommitted edit must still be rejected"
        );
    }

    #[test]
    fn ref_gate_enforces_require_signed_attestation_dsse() {
        let tmp = TempDir::new().unwrap();
        let (mut repo, c1) = init_bare_classic(tmp.path());
        let (c2, c2_tree) = make_commit(&mut repo, vec![c1], &[("a.txt", b"v2\n")], "c2\n");
        let (c3, c3_tree) = make_commit(&mut repo, vec![c2], &[("a.txt", b"v3\n")], "c3\n");

        let trusted_sk = ed25519_dalek::SigningKey::from_bytes(&[0x11u8; 32]);
        let untrusted_sk = ed25519_dalek::SigningKey::from_bytes(&[0x22u8; 32]);
        let trusted_vk_hex: String = trusted_sk
            .verifying_key()
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();

        ForgeStore::update(repo.common_dir(), |s| {
            s.branch_rules.push(BranchRule {
                pattern: "main".into(),
                require_pr: false,
                block_force_push: false,
                block_delete: false,
                required_reviews: 0,
                require_attestation: false,
                require_signed_attestation: true,
                trusted_attestation_keys: vec![trusted_vk_hex.clone()],
            });
        })
        .unwrap();

        let ff_c2 = GatedRefUpdate {
            refname: "refs/heads/main".into(),
            old_oid: Some(c1),
            new_oid: Some(c2),
            allow_non_ff: false,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };

        // (a) Unsigned passing attestation MUST be rejected with PreconditionFailed.
        record_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: ChangeUid::generate().to_base32(),
                commit_oid: c2.to_hex(),
                tree_oid: c2_tree.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: arks_kinetic::atomic::sha256_hex(b"unsigned-ok"),
                policy_id: "g69".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &ff_c2),
            Err(GateReject::PreconditionFailed(_))
        ));

        // (b) Untrusted-key DSSE attestation MUST be rejected with PreconditionFailed.
        arks_kinetic::attest::record_signed_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: ChangeUid::generate().to_base32(),
                commit_oid: c2.to_hex(),
                tree_oid: c2_tree.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: arks_kinetic::atomic::sha256_hex(b"untrusted-ok"),
                policy_id: "g69".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
            &untrusted_sk,
        )
        .unwrap();
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &ff_c2),
            Err(GateReject::PreconditionFailed(_))
        ));

        // (c) Valid trusted-key DSSE/SLSA attestation MUST be accepted.
        arks_kinetic::attest::record_signed_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: ChangeUid::generate().to_base32(),
                commit_oid: c2.to_hex(),
                tree_oid: c2_tree.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: arks_kinetic::atomic::sha256_hex(b"trusted-ok"),
                policy_id: "g69".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
            &trusted_sk,
        )
        .unwrap();
        apply_gated_ref_update(&mut repo, &ff_c2).unwrap();
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c2);

        // (d) Empty trusted_attestation_keys fails closed when attestation_signing.pub is absent,
        // and falls back to <active_forge_dir>/attestation_signing.pub when present.
        ForgeStore::update(repo.common_dir(), |s| {
            s.branch_rules[0].trusted_attestation_keys.clear();
        })
        .unwrap();
        arks_kinetic::attest::record_signed_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: ChangeUid::generate().to_base32(),
                commit_oid: c3.to_hex(),
                tree_oid: c3_tree.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: arks_kinetic::atomic::sha256_hex(b"repo-key-ok"),
                policy_id: "g69".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
            &trusted_sk,
        )
        .unwrap();
        let ff_c3 = GatedRefUpdate {
            refname: "refs/heads/main".into(),
            old_oid: Some(c2),
            new_oid: Some(c3),
            allow_non_ff: false,
            pusher: Pusher::local(),
            allow_internal_arks_ref: false,
            trigger_ci: false,
        };
        assert!(matches!(
            apply_gated_ref_update(&mut repo, &ff_c3),
            Err(GateReject::PreconditionFailed(_))
        ));

        let pub_path =
            crate::web_ui::active_forge_dir(repo.common_dir()).join("attestation_signing.pub");
        fs::create_dir_all(pub_path.parent().unwrap()).unwrap();
        fs::write(&pub_path, format!("{trusted_vk_hex}\n")).unwrap();
        apply_gated_ref_update(&mut repo, &ff_c3).unwrap();
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c3);
    }
}
