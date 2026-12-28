//! Built-in Model Context Protocol (MCP) JSON-RPC 2.0 server
//! (`arks mcp serve [--stdio | --http <addr>] [--repo <path>] [--read-only | --allow-write] [--auth-token <token>] [--once]`).
//!
//! Strictly `arks`-personality only (`git` personality exits non-zero via factory layer).
//! Executes all repository, Kinetic, revset, conflict, sandbox, and lease operations
//! purely in-process with zero `git`/`gh` subprocess spawns.
//!
//! Spec: `.spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md` §7.1 #1.

#![forbid(unsafe_code)]

pub mod protocol;
pub mod tools;
pub mod transport;

use crate::cmd::kinetic::{
    colocated, default_actor, load_snapshot_policy, materialize_commit_to_worktree,
    materialize_commit_to_worktree_diff, set_workspace_head,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{
    KineticCommitSpec, KineticEnvelope, KineticStore, RepoView, is_kinetic_enabled,
    snapshot_working_copy,
};
use arks_object::Signature;
use arks_oid::Oid;
use arks_repo::{RepoError, Repository};
use serde_json::{Map, Value};
use std::fmt::Display;
use std::fs;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};

const MCP_HELP: &str = "\
Usage: arks mcp <subcommand> [options]

Built-in Model Context Protocol (MCP) JSON-RPC 2.0 server for autonomous coding agents.

Subcommands:
  serve [--stdio | --http [<addr>]] [--repo <path>] [--read-only | --allow-write]
        [--auth-token <token>] [--once]

Run `arks mcp serve --help` for detailed server options.";

const MCP_SERVE_HELP: &str = "\
Usage: arks mcp serve [--stdio | --http [<addr>]] [--repo <path>] [--read-only | --allow-write] [--auth-token <token>] [--once]

Start the built-in MCP JSON-RPC 2.0 server for the target repository.

Options:
  --stdio                 Serve MCP over stdin/stdout (default; supports Content-Length and NDJSON)
  --http [<addr>]         Serve MCP over HTTP (default address: 127.0.0.1:3931)
  --repo <path>           Target repository root (defaults to current working directory)
  --read-only             Allow read-only tools and resources only (default)
  --allow-write           Enable mutating tools (draft, amend, conflict resolve, sandbox, lease)
  --auth-token <token>    Bearer token for HTTP auth (also via ARKS_MCP_AUTH_TOKEN; mandatory off-loopback)
  --once                  Handle a single MCP request and exit cleanly
  -h, --help              Show this help text";

/// Runtime policy and repository binding shared across protocol, tools, and transport.
#[derive(Debug, Clone)]
pub struct McpContext {
    pub repo_path: PathBuf,
    pub allow_write: bool,
}

/// Active transport selection for `arks mcp serve`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    Stdio,
    Http(SocketAddr),
}

/// Parsed configuration for `arks mcp serve`.
#[derive(Debug, Clone)]
pub struct McpServeConfig {
    pub repo_path: PathBuf,
    pub allow_write: bool,
    pub transport: TransportMode,
    pub auth_token: Option<String>,
    pub once: bool,
}

/// Structured tool / resource error classified for JSON-RPC mapping.
#[derive(Debug, Clone)]
pub enum ToolError {
    InvalidParams(String),
    PolicyDenied(String),
    Exec(String),
}

impl ToolError {
    pub fn message(&self) -> String {
        match self {
            Self::InvalidParams(m) | Self::PolicyDenied(m) | Self::Exec(m) => m.clone(),
        }
    }
}

pub(crate) fn exec_err(e: impl Display) -> ToolError {
    ToolError::Exec(e.to_string())
}

pub(crate) fn short_prefix(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Open a repository from an explicit directory path (never relies on process CWD).
pub fn open_repo_at(repo_path: &Path) -> Result<Repository, ToolError> {
    // A fatal error while setting up the repository found from `repo_path` (an invalid
    // `core.bare`, a missing `core.worktree`) is reported, not retried as a git directory.
    let repo = match Repository::discover(repo_path) {
        Err(e) if !matches!(e, RepoError::Fatal(_)) => Repository::open(repo_path),
        found => found,
    }
    .map_err(|e| ToolError::Exec(format!("failed to open repository: {e}")))?;
    repo.validate_extensions()
        .map_err(|e| ToolError::Exec(format!("unsupported repository extension: {e}")))?;
    Ok(repo)
}

pub(crate) fn repo_work_tree(repo: &Repository) -> Result<PathBuf, ToolError> {
    if let Some(wt) = repo.work_tree() {
        return Ok(wt.to_path_buf());
    }
    Err(ToolError::Exec(
        "operation requires a non-bare repository working tree".into(),
    ))
}

fn sanitize_identity(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | '\r' | '\n' | '\0'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn mcp_signature(repo: &Repository, actor_override: Option<&str>) -> Signature {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let name = actor_override
        .map(str::to_string)
        .or_else(|| std::env::var("GIT_COMMITTER_NAME").ok())
        .or_else(|| std::env::var("GIT_AUTHOR_NAME").ok())
        .or_else(|| cfg.get("user.name"))
        .unwrap_or_else(default_actor);
    let email = std::env::var("GIT_COMMITTER_EMAIL")
        .ok()
        .or_else(|| std::env::var("GIT_AUTHOR_EMAIL").ok())
        .or_else(|| cfg.get("user.email"))
        .unwrap_or_else(|| "arks-mcp-local".to_string());
    Signature {
        name: sanitize_identity(&name, "arks-mcp"),
        email: sanitize_identity(&email, "arks-mcp-local"),
        timestamp: (arks_kinetic::atomic::now_ms() / 1000) as i64,
        timezone: "+0000".to_string(),
    }
}

pub(crate) fn open_kinetic_for_write(
    repo_path: &Path,
    auto_snapshot: bool,
    actor: &str,
) -> Result<(Repository, KineticStore, bool), ToolError> {
    let mut repo = open_repo_at(repo_path)?;
    colocated::guard_no_modal_git_state(&repo).map_err(exec_err)?;
    let kstore = KineticStore::open(repo.common_dir()).map_err(exec_err)?;
    let ws = colocated::workspace_id_for_repo(&repo);
    let _ = kstore
        .reconcile_external_git(&repo, &ws)
        .map_err(exec_err)?;
    let mut snapshotted = false;
    if auto_snapshot
        && is_kinetic_enabled(repo.common_dir())
        && let Ok(wt) = repo_work_tree(&repo)
        && wt.is_dir()
    {
        let policy = load_snapshot_policy(&repo);
        let sig = mcp_signature(&repo, Some(actor));
        let rep = snapshot_working_copy(&mut repo, &kstore, &wt, &ws, actor, sig, &policy)
            .map_err(exec_err)?;
        if rep.changed
            && let Ok(post_wc) = Oid::from_hex(&rep.commit_oid)
        {
            colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &post_wc);
        }
        snapshotted = true;
    }
    Ok((repo, kstore, snapshotted))
}

pub(crate) fn commit_and_pin_kinetic(
    repo: &mut Repository,
    kstore: &KineticStore,
    spec: KineticCommitSpec,
    prior_sig: Option<(&Oid, bool)>,
) -> Result<(Oid, KineticEnvelope), ToolError> {
    let (oid, env) =
        colocated::create_kinetic_commit_honoring_gpgsign(repo, kstore, spec, prior_sig)
            .map_err(exec_err)?;
    kstore.pin_gc_keep_ref(repo, &oid).map_err(exec_err)?;
    colocated::mirror_commit_history_note_best_effort(repo, kstore, &oid);
    Ok((oid, env))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_kinetic_wc_update(
    repo: &mut Repository,
    kstore: &KineticStore,
    view: &mut RepoView,
    ws_id: &str,
    new_wc: &Oid,
    prev_wc: Option<&Oid>,
    uid_str: &str,
    head_branch: Option<&str>,
    use_diff_materialize: bool,
    heads: Vec<String>,
    actor: String,
    op_verb: &str,
    summary: String,
) -> Result<String, ToolError> {
    let _index = crate::cmd::kinetic::user_staging::hold_index(repo).map_err(exec_err)?;
    if use_diff_materialize {
        materialize_commit_to_worktree_diff(repo, new_wc, prev_wc).map_err(exec_err)?;
    } else {
        materialize_commit_to_worktree(repo, new_wc, prev_wc).map_err(exec_err)?;
    }
    colocated::sync_colocated_head_and_index(repo, new_wc, head_branch).map_err(exec_err)?;
    colocated::record_colocated_head_in_view(repo, view);
    set_workspace_head(view, ws_id, new_wc, Some(uid_str.to_string()));
    let op = kstore
        .journal()
        .commit_op(
            heads,
            view,
            actor,
            ws_id,
            vec!["arks".into(), "mcp".into(), op_verb.into()],
            summary,
        )
        .map_err(exec_err)?;
    Ok(op.op_id)
}

pub(crate) fn collect_repo_files(root: &Path, dir: &Path, out: &mut Vec<String>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if out.len() >= limit {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name
                .trim_end_matches(['.', ' '])
                .eq_ignore_ascii_case(".git")
        {
            continue;
        }
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_repo_files(root, &path, out, limit);
        } else if meta.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

pub(crate) fn count_kinetic_conflicts(repo: &Repository) -> usize {
    let Ok(Some(kstore)) = KineticStore::open_readonly(repo.common_dir()) else {
        return 0;
    };
    let Ok((_, view, dag)) = crate::cmd::kinetic::load_view_and_dag_readonly(repo, &kstore) else {
        return 0;
    };
    let rctx = crate::cmd::kinetic::build_revset_ctx(repo, &kstore, &dag, &view);
    let Ok(oids) = arks_revset::evaluate("conflicts()", &rctx) else {
        return 0;
    };
    oids.into_iter()
        .filter(|o| {
            kstore
                .get_envelope(o)
                .ok()
                .flatten()
                .is_some_and(|e| e.conflict_ref.is_some())
        })
        .count()
}

pub(crate) fn resolve_any_commit(repo: &Repository, rev: &str) -> Result<Oid, ToolError> {
    if is_kinetic_enabled(repo.common_dir())
        && let Ok(Some(kstore)) = KineticStore::open_readonly(repo.common_dir())
        && let Ok((_, view, dag)) = crate::cmd::kinetic::load_view_and_dag_readonly(repo, &kstore)
        && let Ok(oid) = crate::cmd::kinetic::resolve_single_rev(rev, repo, &kstore, &dag, &view)
    {
        return Ok(oid);
    }
    crate::cmd::shared::resolve_rev(repo, rev)
        .map_err(|e| ToolError::Exec(format!("cannot resolve `{rev}`: {e}")))
}

pub(crate) fn flatten_commit_blobs(
    repo: &Repository,
    oid: &Oid,
) -> Result<std::collections::BTreeMap<String, Oid>, ToolError> {
    let commit = arks_object::Commit::decode(&repo.get_object(oid).map_err(exec_err)?.payload)
        .map_err(exec_err)?;
    let flat = crate::cmd::kinetic::flatten_tree_local(repo, repo.oid_kind(), commit.tree)
        .map_err(exec_err)?;
    Ok(flat
        .into_iter()
        .filter(|(_, (m, _))| *m != arks_object::TreeMode::Gitlink)
        .map(|(k, (_, o))| (k, o))
        .collect())
}

pub(crate) fn resolve_classic_index_conflict(
    repo: &mut Repository,
    clean_rel: &str,
    abs: &Path,
    content: &str,
) -> Result<Option<Value>, ToolError> {
    use arks_store::ObjectStore as _;
    let _lock = crate::index_lock::hold(repo).map_err(exec_err)?;
    let mut idx = crate::util::read_index_raw(repo).map_err(exec_err)?;
    if !idx
        .entries
        .iter()
        .any(|e| e.path == clean_rel && e.stage() != 0)
    {
        return Ok(None);
    }
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).map_err(exec_err)?;
    }
    fs::write(abs, content.as_bytes()).map_err(exec_err)?;
    let fmt = repo.object_format();
    let blob_oid = repo
        .store_mut()
        .put(
            fmt,
            &arks_object::RawObject::new(arks_object::ObjectKind::Blob, content.as_bytes()),
        )
        .map_err(exec_err)?;
    idx.entries.retain(|e| e.path != clean_rel);
    idx.entries.push(arks_index::IndexEntry {
        ctime_sec: 0,
        ctime_nsec: 0,
        mtime_sec: 0,
        mtime_nsec: 0,
        dev: 0,
        ino: 0,
        mode: 0o100644,
        uid: 0,
        gid: 0,
        size: content.len().min(u32::MAX as usize) as u32,
        oid: blob_oid,
        flags: clean_rel.len().min(0x0fff) as u16,
        flags_extended: None,
        path: clean_rel.to_string(),
    });
    arks_index::sort_entries(&mut idx.entries);
    crate::util::write_index(repo, &idx).map_err(exec_err)?;
    Ok(Some(serde_json::json!({
        "ok": true, "mode": "classic-index", "resolved_paths": [clean_rel], "remaining_conflicts": 0
    })))
}

pub(crate) fn opt_str<'a>(
    args: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(ToolError::InvalidParams(format!(
            "`{key}` must be a string"
        ))),
    }
}

pub(crate) fn req_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, ToolError> {
    match opt_str(args, key)? {
        Some(s) if !s.trim().is_empty() => Ok(s),
        _ => Err(ToolError::InvalidParams(format!(
            "`{key}` must be a non-empty string"
        ))),
    }
}

pub(crate) fn opt_bool(args: &Map<String, Value>, key: &str) -> Result<Option<bool>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(ToolError::InvalidParams(format!(
            "`{key}` must be a boolean"
        ))),
    }
}

pub(crate) fn opt_u64(args: &Map<String, Value>, key: &str) -> Result<Option<u64>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| {
            ToolError::InvalidParams(format!("`{key}` must be an unsigned integer"))
        }),
        Some(_) => Err(ToolError::InvalidParams(format!(
            "`{key}` must be an integer"
        ))),
    }
}

pub(crate) fn validate_identifier(kind: &str, name: &str) -> Result<(), ToolError> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !ok {
        return Err(ToolError::InvalidParams(format!(
            "invalid {kind} `{name}` (use 1..64 ASCII alphanumeric, `-`, or `_`)"
        )));
    }
    Ok(())
}

/// Strictly confine a sandbox promotion branch target (`--onto`) to `refs/heads/<branch>`.
///
/// Accepts either a short branch name (e.g. `main`, `feat/work`) or an explicit
/// `refs/heads/<branch>` ref. Rejects all other namespaces (`refs/tags/`,
/// `refs/notes/`, `refs/arks/`, `refs/remotes/`, etc.) and invalid Git ref syntax
/// (`//`, `@{`, `.lock`, leading `-`, leading `.`, `..`, control/whitespace, metachars).
pub(crate) fn validate_onto_branch_ref(name: &str) -> Result<String, ToolError> {
    if name.is_empty() || name != name.trim() {
        return Err(ToolError::InvalidParams(format!(
            "invalid branch name `{name}`"
        )));
    }
    let short = if name.len() >= 5 && name[..5].eq_ignore_ascii_case("refs/") {
        let Some(rest) = name.strip_prefix("refs/heads/") else {
            return Err(ToolError::InvalidParams(format!(
                "ref `{name}` is outside `refs/heads/` (only local branches under `refs/heads/` are allowed)"
            )));
        };
        rest
    } else {
        name
    };
    let bad = short.is_empty()
        || short == "@"
        || short == "HEAD"
        || short.starts_with('-')
        || short.starts_with('/')
        || short.ends_with('/')
        || short.ends_with('.')
        || short.contains("//")
        || short.contains("..")
        || short.contains("@{")
        || short.contains('\0')
        || short.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
        || short.split('/').any(|comp| {
            comp.is_empty()
                || comp.starts_with('.')
                || comp.ends_with('.')
                || comp.to_ascii_lowercase().ends_with(".lock")
        });
    if bad {
        return Err(ToolError::InvalidParams(format!(
            "invalid branch name `{name}`"
        )));
    }
    Ok(format!("refs/heads/{short}"))
}

/// Percent-decode a URI path segment after `arks://repo/file/`.
/// Rejects malformed `%` escapes and decoded NUL bytes fail-closed.
pub fn decode_uri_rel_path(encoded: &str) -> Result<String, ToolError> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = bytes.get(i + 1).copied().and_then(hex_nibble);
            let lo = bytes.get(i + 2).copied().and_then(hex_nibble);
            let (Some(h), Some(l)) = (hi, lo) else {
                return Err(ToolError::PolicyDenied(
                    "malformed percent-encoding in resource URI".into(),
                ));
            };
            let decoded = (h << 4) | l;
            if decoded == 0 {
                return Err(ToolError::PolicyDenied(
                    "NUL byte rejected in resource URI".into(),
                ));
            }
            out.push(decoded);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| ToolError::PolicyDenied("non-UTF-8 resource URI rejected".into()))
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn has_drive_prefix(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

pub(crate) fn validate_rel_segments(
    rel_path: &str,
    block_git_dir: bool,
) -> Result<Vec<String>, ToolError> {
    let trimmed_raw = rel_path.trim();
    if trimmed_raw.is_empty() {
        return Err(ToolError::PolicyDenied("empty path rejected".into()));
    }
    if rel_path.contains('\0') {
        return Err(ToolError::PolicyDenied(
            "path containing NUL byte rejected".into(),
        ));
    }
    if rel_path.starts_with('/')
        || rel_path.starts_with('\\')
        || trimmed_raw.starts_with('/')
        || trimmed_raw.starts_with('\\')
        || has_drive_prefix(rel_path)
        || has_drive_prefix(trimmed_raw)
    {
        return Err(ToolError::PolicyDenied(format!(
            "absolute or drive-prefixed path rejected: `{rel_path}`"
        )));
    }
    let normalized = rel_path.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() {
            continue;
        }
        let trimmed_seg = seg.trim();
        if seg != trimmed_seg {
            return Err(ToolError::PolicyDenied(format!(
                "path segment with leading/trailing whitespace rejected: `{rel_path}`"
            )));
        }
        if has_drive_prefix(trimmed_seg) {
            return Err(ToolError::PolicyDenied(format!(
                "drive-prefixed path segment rejected: `{rel_path}`"
            )));
        }
        if trimmed_seg == "." {
            continue;
        }
        if trimmed_seg == ".." || trimmed_seg.trim_matches(['.', ' ']).is_empty() {
            return Err(ToolError::PolicyDenied(format!(
                "path traversal `..` rejected: `{rel_path}`"
            )));
        }
        if block_git_dir
            && trimmed_seg
                .trim_end_matches(['.', ' '])
                .eq_ignore_ascii_case(".git")
        {
            return Err(ToolError::PolicyDenied(format!(
                "access to `.git` metadata path rejected: `{rel_path}`"
            )));
        }
        parts.push(trimmed_seg.to_string());
    }
    if parts.is_empty() {
        return Err(ToolError::PolicyDenied(format!(
            "path resolved to empty relative path: `{rel_path}`"
        )));
    }
    Ok(parts)
}

/// Strictly confine `rel_path` inside canonical `repo_root`.
///
/// Rejects empty paths, NUL bytes, leading `/` or `\` or drive prefixes, `..` components,
/// `.git` directory access, dangling symlinks, and any symlink resolving outside canonical root.
pub fn resolve_confined_path(
    repo_root: &Path,
    rel_path: &str,
    for_write: bool,
) -> Result<PathBuf, ToolError> {
    let canon_root = fs::canonicalize(repo_root)
        .map_err(|e| ToolError::Exec(format!("failed to canonicalize repo root: {e}")))?;
    let parts = validate_rel_segments(rel_path, true)?;

    let mut probe = canon_root.clone();
    for (idx, seg) in parts.iter().enumerate() {
        probe.push(seg);
        match fs::symlink_metadata(&probe) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let resolved = fs::canonicalize(&probe).map_err(|_| {
                        ToolError::PolicyDenied(format!(
                            "dangling or unresolvable symlink rejected: `{rel_path}`"
                        ))
                    })?;
                    verify_inside_root(&canon_root, &resolved, rel_path)?;
                }
                if idx + 1 == parts.len() {
                    let resolved = fs::canonicalize(&probe).map_err(|e| {
                        ToolError::PolicyDenied(format!(
                            "confinement canonicalization failed for `{rel_path}`: {e}"
                        ))
                    })?;
                    verify_inside_root(&canon_root, &resolved, rel_path)?;
                    return Ok(resolved);
                }
            }
            Err(_) => {
                if !for_write {
                    return Err(ToolError::Exec(format!(
                        "file not found in repository: `{rel_path}`"
                    )));
                }
                let parent = probe.parent().unwrap_or(&canon_root);
                let canon_parent = fs::canonicalize(parent).map_err(|e| {
                    ToolError::PolicyDenied(format!(
                        "parent directory confinement check failed for `{rel_path}`: {e}"
                    ))
                })?;
                verify_inside_root(&canon_root, &canon_parent, rel_path)?;
                let mut final_path = canon_parent;
                for rem in &parts[idx..] {
                    final_path.push(rem);
                }
                verify_inside_root(&canon_root, &final_path, rel_path)?;
                return Ok(final_path);
            }
        }
    }
    Err(ToolError::PolicyDenied(format!(
        "path confinement resolution failed: `{rel_path}`"
    )))
}

fn verify_inside_root(canon_root: &Path, target: &Path, raw_rel: &str) -> Result<(), ToolError> {
    if !target.starts_with(canon_root) {
        return Err(ToolError::PolicyDenied(format!(
            "path escapes repository root: `{raw_rel}`"
        )));
    }
    if let Ok(rel) = target.strip_prefix(canon_root) {
        for comp in rel.components() {
            if let Component::Normal(os) = comp
                && os
                    .to_string_lossy()
                    .trim_end_matches(['.', ' '])
                    .eq_ignore_ascii_case(".git")
            {
                return Err(ToolError::PolicyDenied(format!(
                    "resolved path enters `.git` metadata directory: `{raw_rel}`"
                )));
            }
        }
    }
    Ok(())
}

/// Entry point for `arks mcp ...`.
pub fn cmd_mcp(args: &[String]) -> CliResult<()> {
    let mut saw_json = false;
    let mut rest_idx = 0;
    while rest_idx < args.len() && args[rest_idx] == "--json" {
        saw_json = true;
        rest_idx += 1;
    }
    match args.get(rest_idx).map(String::as_str) {
        None if saw_json => Err(CliError::Usage(
            "missing `arks mcp` subcommand (expected `serve`); run `arks mcp --help` for usage"
                .into(),
        )),
        None | Some("-h" | "--help" | "help") => {
            println!("{MCP_HELP}");
            Ok(())
        }
        Some("serve") => cmd_mcp_serve(&args[rest_idx + 1..]),
        Some(other) => Err(CliError::Usage(format!(
            "unknown `arks mcp` subcommand `{other}` (expected `serve`)"
        ))),
    }
}

fn parse_socket_addr(raw: &str) -> CliResult<SocketAddr> {
    raw.parse::<SocketAddr>().map_err(|_| {
        CliError::Usage(format!(
            "invalid `--http` socket address `{raw}` (expected `host:port`)"
        ))
    })
}

/// Parse `arks mcp serve` CLI flags with fail-closed conflict validation.
pub fn parse_serve_args(args: &[String]) -> CliResult<McpServeConfig> {
    let (mut saw_stdio, mut saw_ro, mut saw_rw, mut once) = (false, false, false, false);
    let (mut http_addr, mut repo_path, mut auth_token) = (None, None, None);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--stdio" {
            saw_stdio = true;
            i += 1;
        } else if a == "--http" {
            if let Some(raw) = args.get(i + 1).filter(|v| !v.starts_with('-')) {
                http_addr = Some(parse_socket_addr(raw)?);
                i += 2;
            } else {
                http_addr = Some(parse_socket_addr(transport::DEFAULT_HTTP_ADDR)?);
                i += 1;
            }
        } else if let Some(raw) = a.strip_prefix("--http=") {
            http_addr = Some(parse_socket_addr(raw)?);
            i += 1;
        } else if a == "--repo" || a.starts_with("--repo=") {
            let val = match a.strip_prefix("--repo=") {
                Some(v) => {
                    i += 1;
                    v
                }
                None => {
                    i += 2;
                    args.get(i - 1).map(String::as_str).unwrap_or("")
                }
            };
            if val.is_empty() {
                return Err(CliError::Usage("`--repo` requires a non-empty path".into()));
            }
            repo_path = Some(PathBuf::from(val));
        } else if a == "--auth-token" || a.starts_with("--auth-token=") {
            let val = match a.strip_prefix("--auth-token=") {
                Some(v) => {
                    i += 1;
                    v
                }
                None => {
                    i += 2;
                    args.get(i - 1).map(String::as_str).unwrap_or("")
                }
            };
            if val.trim().is_empty() {
                return Err(CliError::Usage(
                    "`--auth-token` requires a non-empty token".into(),
                ));
            }
            auth_token = Some(val.to_string());
        } else if a == "--read-only" {
            saw_ro = true;
            i += 1;
        } else if a == "--allow-write" {
            saw_rw = true;
            i += 1;
        } else if a == "--once" {
            once = true;
            i += 1;
        } else if a == "--json" {
            // CLI error-envelope modifier handled by `cli_result_to_exit_with_json`.
            i += 1;
        } else {
            return Err(CliError::Usage(format!(
                "unrecognized `arks mcp serve` option `{a}`"
            )));
        }
    }
    if saw_stdio && http_addr.is_some() {
        return Err(CliError::Usage(
            "`--stdio` and `--http` cannot be combined".into(),
        ));
    }
    if saw_ro && saw_rw {
        return Err(CliError::Usage(
            "`--read-only` and `--allow-write` cannot be combined".into(),
        ));
    }
    let resolved_token = auth_token.or_else(|| {
        std::env::var("ARKS_MCP_AUTH_TOKEN")
            .ok()
            .filter(|v| !v.trim().is_empty())
    });
    let resolved_repo = match repo_path {
        Some(p) => p,
        None => std::env::current_dir()
            .map_err(|e| CliError::Msg(format!("failed to read current directory: {e}")))?,
    };
    Ok(McpServeConfig {
        repo_path: resolved_repo,
        allow_write: saw_rw,
        transport: http_addr.map_or(TransportMode::Stdio, TransportMode::Http),
        auth_token: resolved_token,
        once,
    })
}

fn cmd_mcp_serve(args: &[String]) -> CliResult<()> {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "-h" || arg == "--help" {
            println!("{MCP_SERVE_HELP}");
            return Ok(());
        }
    }
    let cfg = parse_serve_args(args)?;
    if let TransportMode::Http(addr) = cfg.transport {
        transport::validate_http_security(addr, cfg.auth_token.as_deref())?;
    }
    let _repo = open_repo_at(&cfg.repo_path).map_err(|e| CliError::Msg(e.message()))?;
    let ctx = McpContext {
        repo_path: cfg.repo_path,
        allow_write: cfg.allow_write,
    };
    match cfg.transport {
        TransportMode::Stdio => transport::serve_stdio(&ctx, cfg.once),
        TransportMode::Http(addr) => {
            transport::serve_http(&ctx, addr, cfg.auth_token.as_deref(), cfg.once)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fatal setup error of the repository found from the path is reported; the path is
    /// not retried as a git directory, which hid the error behind "repository not found".
    #[test]
    fn open_repo_at_reports_a_fatal_setup_error() {
        let tmp = tempfile::tempdir().unwrap();
        let git = tmp.path().join(".git");
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(git.join("config"), "[core]\n\tbare = maybe\n").unwrap();
        let err = match open_repo_at(tmp.path()) {
            Err(e) => e.message(),
            Ok(_) => panic!("an invalid core.bare must not open"),
        };
        assert!(
            err.contains("bad boolean config value 'maybe' for 'core.bare'"),
            "{err}"
        );
        fs::write(git.join("config"), "[core]\n\tbare = false\n").unwrap();
        assert!(open_repo_at(tmp.path()).is_ok());
    }
}
