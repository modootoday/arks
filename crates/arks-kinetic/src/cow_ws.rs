//! `K-Scale` Tier 1B: Versioned Sparse Profiles (`.arks/profiles/*.toml`) &
//! Instant CoW/Cone Workspaces + Durable Workspace Registry.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §6.1, §6.3.

use crate::atomic::now_ms;
use crate::error::KineticError;
use crate::format::{ensure_kinetic_layout, workspaces_dir};
use crate::mem_ws::InMemoryWorkspace;
use crate::resolvers::glob_match;
use arks_object::{Commit, ObjectKind, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Execution tier of a registered Kinetic workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceTier {
    /// Tier 1A: 0-disk headless in-memory overlay over `arks-store`.
    InMemory,
    /// Tier 1B: OS CoW / sparse-cone physical workspace.
    Cow,
    /// Tier 2: Userspace VFS virtual projection mount (`--features vfs`).
    Vfs,
    /// Tier 3: Standard physical checkout accelerated by Merkle `dirstate-v2`.
    Physical,
}

/// Declarative sparse checkout profile parsed from `.arks/profiles/<name>.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparseProfile {
    pub name: String,
    pub extends: Vec<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl SparseProfile {
    /// Parse a minimal declarative `.arks/profiles/<name>.toml` file.
    ///
    /// Supports string arrays `extends = [...]`, `include = [...]`, `exclude = [...]`
    /// (both single-line and multi-line TOML arrays, with `#` comments).
    pub fn parse_toml(name: impl Into<String>, input: &str) -> Result<Self, KineticError> {
        let mut prof = Self {
            name: name.into(),
            ..Self::default()
        };
        let mut current_key: Option<String> = None;
        let mut buf = String::new();

        for raw_line in input.lines() {
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() || line.starts_with('[') {
                continue;
            }
            if let Some(ref key) = current_key {
                buf.push(' ');
                buf.push_str(line);
                if line.contains(']') {
                    let vals = parse_toml_string_array(&buf)?;
                    assign_profile_key(&mut prof, key, vals);
                    current_key = None;
                    buf.clear();
                }
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim().to_string();
            let val = v.trim();
            if val.starts_with('[') && !val.contains(']') {
                current_key = Some(key);
                buf.clear();
                buf.push_str(val);
            } else if val.starts_with('[') {
                let vals = parse_toml_string_array(val)?;
                assign_profile_key(&mut prof, &key, vals);
            }
        }
        if current_key.is_some() {
            return Err(KineticError::InvalidFormat(
                "unterminated array in sparse profile TOML".into(),
            ));
        }
        Ok(prof)
    }

    /// Load and recursively resolve `extends = [...]` inheritance from a directory
    /// containing `.arks/profiles/<name>.toml` (or directly from a Git commit tree!).
    pub fn load_resolved_from_tree(
        repo: &Repository,
        commit_oid: &Oid,
        profile_name: &str,
    ) -> Result<Self, KineticError> {
        let oid_kind = match repo.object_format() {
            arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
            arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
        };
        let raw = repo.get_object(commit_oid)?;
        let commit = Commit::decode(&raw.payload)?;
        let mut visited = BTreeSet::new();
        load_profile_rec_tree(repo, oid_kind, commit.tree, profile_name, &mut visited)
    }

    /// Load and recursively resolve `extends = [...]` from `<work_tree>/.arks/profiles/<name>.toml`.
    pub fn load_resolved_from_dir(
        work_tree: &Path,
        profile_name: &str,
    ) -> Result<Self, KineticError> {
        let mut visited = BTreeSet::new();
        load_profile_rec_dir(work_tree, profile_name, &mut visited)
    }

    /// True iff repository-relative `path` belongs to this sparse profile cone.
    pub fn matches_path(&self, rel_path: &str) -> bool {
        let norm = rel_path.replace('\\', "/");
        let norm = norm.trim_start_matches("./");
        let included = if self.include.is_empty() {
            true
        } else {
            self.include.iter().any(|p| cone_pattern_matches(p, norm))
        };
        if !included {
            return false;
        }
        !self.exclude.iter().any(|p| cone_pattern_matches(p, norm))
    }

    /// True if a directory prefix could possibly contain any included file (allows lazy subtree skip!).
    pub fn may_contain_dir(&self, rel_dir: &str) -> bool {
        if self.include.is_empty() {
            return true;
        }
        let d = rel_dir.trim_matches('/');
        if d.is_empty() {
            return true;
        }
        for pat in &self.include {
            let p = pat.trim_matches('/');
            if p.contains('*') || p.contains('?') {
                // Conservative when wildcard is at or above directory level.
                if let Some(static_prefix) = p.split('*').next() {
                    let sp = static_prefix.trim_end_matches('/');
                    if sp.is_empty() || d.starts_with(sp) || sp.starts_with(d) {
                        return true;
                    }
                } else {
                    return true;
                }
            } else if d == p || d.starts_with(&format!("{p}/")) || p.starts_with(&format!("{d}/")) {
                return true;
            }
        }
        false
    }
}

fn cone_pattern_matches(pattern: &str, path: &str) -> bool {
    let p = pattern.trim_matches('/');
    if p.is_empty() {
        return true;
    }
    if !p.contains('*') && !p.contains('?') {
        return path == p || path.starts_with(&format!("{p}/"));
    }
    if p.ends_with("/**") {
        let prefix = p.trim_end_matches("/**");
        return path == prefix || path.starts_with(&format!("{prefix}/"));
    }
    glob_match(p, path)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut quote = b'"';
    for (idx, b) in line.bytes().enumerate() {
        if in_str {
            if b == quote {
                in_str = false;
            }
        } else if b == b'"' || b == b'\'' {
            in_str = true;
            quote = b;
        } else if b == b'#' {
            return &line[..idx];
        }
    }
    line
}

fn parse_toml_string_array(raw: &str) -> Result<Vec<String>, KineticError> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| KineticError::InvalidFormat(format!("invalid TOML array `{raw}`")))?;
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    for ch in inner.chars() {
        match in_quote {
            Some(q) if ch == q => {
                out.push(cur.clone());
                cur.clear();
                in_quote = None;
            }
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => in_quote = Some(ch),
            None => {}
        }
    }
    Ok(out)
}

fn assign_profile_key(prof: &mut SparseProfile, key: &str, vals: Vec<String>) {
    match key {
        "extends" => prof.extends = vals,
        "include" => prof.include = vals,
        "exclude" => prof.exclude = vals,
        _ => {}
    }
}

fn load_profile_rec_tree(
    repo: &Repository,
    oid_kind: OidKind,
    root_tree: Oid,
    name: &str,
    visited: &mut BTreeSet<String>,
) -> Result<SparseProfile, KineticError> {
    if !visited.insert(name.to_string()) {
        return Err(KineticError::InvalidFormat(format!(
            "cyclic sparse profile inheritance involving `{name}`"
        )));
    }
    let rel = format!(".arks/profiles/{name}.toml");
    let Some((_, blob_oid)) = crate::mem_ws::lookup_tree_path(repo, oid_kind, root_tree, &rel)?
    else {
        return Err(KineticError::NotFound(format!("sparse profile `{rel}`")));
    };
    let text = String::from_utf8_lossy(&repo.get_object(&blob_oid)?.payload).into_owned();
    let own = SparseProfile::parse_toml(name, &text)?;

    let mut merged = SparseProfile {
        name: own.name.clone(),
        extends: own.extends.clone(),
        include: Vec::new(),
        exclude: Vec::new(),
    };
    for parent in &own.extends {
        let p = load_profile_rec_tree(repo, oid_kind, root_tree, parent, visited)?;
        merged.include.extend(p.include);
        merged.exclude.extend(p.exclude);
    }
    merged.include.extend(own.include);
    merged.exclude.extend(own.exclude);
    Ok(merged)
}

fn load_profile_rec_dir(
    work_tree: &Path,
    name: &str,
    visited: &mut BTreeSet<String>,
) -> Result<SparseProfile, KineticError> {
    if !visited.insert(name.to_string()) {
        return Err(KineticError::InvalidFormat(format!(
            "cyclic sparse profile inheritance involving `{name}`"
        )));
    }
    let path = work_tree
        .join(".arks")
        .join("profiles")
        .join(format!("{name}.toml"));
    if !path.is_file() {
        return Err(KineticError::NotFound(format!(
            "sparse profile `{}`",
            path.display()
        )));
    }
    let text = fs::read_to_string(&path)?;
    let own = SparseProfile::parse_toml(name, &text)?;
    let mut merged = SparseProfile {
        name: own.name.clone(),
        extends: own.extends.clone(),
        include: Vec::new(),
        exclude: Vec::new(),
    };
    for parent in &own.extends {
        let p = load_profile_rec_dir(work_tree, parent, visited)?;
        merged.include.extend(p.include);
        merged.exclude.extend(p.exclude);
    }
    merged.include.extend(own.include);
    merged.exclude.extend(own.exclude);
    Ok(merged)
}

/// Durable metadata record for a Kinetic workspace stored in
/// `.git/arks/v2/workspaces/<workspace_id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub workspace_id: String,
    pub tier: WorkspaceTier,
    pub base_commit_oid: String,
    pub current_commit_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_path: Option<String>,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_memory: Option<InMemoryWorkspace>,
}

/// Save a `WorkspaceRecord` atomically under `.git/arks/v2/workspaces/<id>.json`.
pub fn save_workspace_record(common_dir: &Path, rec: &WorkspaceRecord) -> Result<(), KineticError> {
    validate_workspace_id(&rec.workspace_id)?;
    let dir = workspaces_dir(common_dir);
    if !dir.is_dir() {
        ensure_kinetic_layout(common_dir)?;
    }
    let path = dir.join(format!("{}.json", rec.workspace_id));
    let bytes = serde_json::to_vec_pretty(rec)?;
    crate::atomic::write_atomic_nosync(&path, &bytes)
}

/// Load a `WorkspaceRecord` by ID.
pub fn load_workspace_record(
    common_dir: &Path,
    workspace_id: &str,
) -> Result<WorkspaceRecord, KineticError> {
    validate_workspace_id(workspace_id)?;
    let path = workspaces_dir(common_dir).join(format!("{workspace_id}.json"));
    if !path.is_file() {
        return Err(KineticError::NotFound(format!(
            "workspace `{workspace_id}`"
        )));
    }
    let bytes = fs::read(&path)?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// List all registered Kinetic workspaces sorted by `workspace_id`.
pub fn list_workspace_records(common_dir: &Path) -> Result<Vec<WorkspaceRecord>, KineticError> {
    let dir = workspaces_dir(common_dir);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if !s.ends_with(".json") || s.ends_with(".dirstate.json") || s.ends_with(".tmp") {
            continue;
        }
        let bytes = fs::read(entry.path())?;
        let rec: WorkspaceRecord = serde_json::from_slice(&bytes)?;
        out.push(rec);
    }
    out.sort_by(|a, b| a.workspace_id.cmp(&b.workspace_id));
    Ok(out)
}

/// Remove a workspace record, its dirstate cache, and optional materialized working directory.
pub fn remove_workspace_record(
    common_dir: &Path,
    workspace_id: &str,
    delete_files: bool,
) -> Result<(), KineticError> {
    validate_workspace_id(workspace_id)?;
    let rec_path = workspaces_dir(common_dir).join(format!("{workspace_id}.json"));
    if rec_path.is_file() {
        if delete_files {
            if let Ok(bytes) = fs::read(&rec_path) {
                if let Ok(rec) = serde_json::from_slice::<WorkspaceRecord>(&bytes) {
                    if let Some(root) = rec.root_path {
                        let p = PathBuf::from(root);
                        if p.is_dir() {
                            let _ = fs::remove_dir_all(&p);
                        }
                    }
                }
            }
        }
        let _ = fs::remove_file(&rec_path);
    }
    let dirstate_path = workspaces_dir(common_dir).join(format!("{workspace_id}.dirstate.json"));
    let _ = fs::remove_file(dirstate_path);
    Ok(())
}

/// Materialize a sparse cone of `commit_oid` into `target_dir` (optionally cloning from
/// `cow_source_dir` via caller-supplied `clone_fn` when unchanged files exist on disk!).
///
/// Lazily skips entire Git subtrees outside `profile` (`O(cone size)` instead of `O(monorepo)`!).
pub fn materialize_sparse_cone<F>(
    repo: &Repository,
    commit_oid: &Oid,
    target_dir: &Path,
    profile: Option<&SparseProfile>,
    cow_source_dir: Option<&Path>,
    mut clone_fn: F,
) -> Result<usize, KineticError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let oid_kind = match repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let raw = repo.get_object(commit_oid)?;
    let commit = Commit::decode(&raw.payload)?;
    fs::create_dir_all(target_dir)?;

    let mut written = 0usize;
    materialize_tree_rec(
        repo,
        oid_kind,
        commit.tree,
        "",
        target_dir,
        profile,
        cow_source_dir,
        &mut clone_fn,
        &mut written,
    )?;
    Ok(written)
}

#[allow(clippy::too_many_arguments)]
fn materialize_tree_rec<F>(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Oid,
    prefix: &str,
    target_dir: &Path,
    profile: Option<&SparseProfile>,
    cow_source_dir: Option<&Path>,
    clone_fn: &mut F,
    written: &mut usize,
) -> Result<(), KineticError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    if let Some(prof) = profile {
        if !prefix.is_empty() && !prof.may_contain_dir(prefix) {
            return Ok(());
        }
    }
    let raw = repo.get_object(&tree_oid)?;
    if raw.kind != ObjectKind::Tree {
        return Ok(());
    }
    let tree = Tree::decode(&raw.payload, oid_kind)?;
    for entry in tree.entries {
        let rel = if prefix.is_empty() {
            entry.name.clone()
        } else {
            format!("{prefix}/{}", entry.name)
        };
        if entry.mode.is_tree() {
            materialize_tree_rec(
                repo,
                oid_kind,
                entry.oid,
                &rel,
                target_dir,
                profile,
                cow_source_dir,
                clone_fn,
                written,
            )?;
            continue;
        }
        if let Some(prof) = profile {
            if !prof.matches_path(&rel) {
                continue;
            }
        }
        let dst = target_dir.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let cloned_via_cow = if let Some(src_root) = cow_source_dir {
            let src = src_root.join(&rel);
            if src.is_file() && entry.mode != TreeMode::Symlink {
                clone_fn(&src, &dst).is_ok()
            } else {
                false
            }
        } else {
            false
        };
        if !cloned_via_cow {
            let bytes = repo.get_object(&entry.oid)?.payload;
            fs::write(&dst, &bytes)?;
            #[cfg(unix)]
            if entry.mode == TreeMode::Executable {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o755));
            }
        }
        *written += 1;
    }
    Ok(())
}

/// Spawn a Tier 1A in-memory workspace and register it durably under `.git/arks/v2/workspaces/`.
pub fn spawn_in_memory_workspace(
    repo: &Repository,
    workspace_id: &str,
    base_commit_oid: Oid,
) -> Result<WorkspaceRecord, KineticError> {
    validate_workspace_id(workspace_id)?;
    let mem = InMemoryWorkspace::spawn(repo, workspace_id, base_commit_oid)?;
    let rec = WorkspaceRecord {
        workspace_id: workspace_id.to_string(),
        tier: WorkspaceTier::InMemory,
        base_commit_oid: base_commit_oid.to_hex(),
        current_commit_oid: base_commit_oid.to_hex(),
        profile: None,
        root_path: None,
        created_at_ms: now_ms(),
        in_memory: Some(mem),
    };
    save_workspace_record(repo.common_dir(), &rec)?;
    Ok(rec)
}

fn validate_workspace_id(id: &str) -> Result<(), KineticError> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid workspace id `{id}` (use 1..64 ASCII alphanumeric, `-`, or `_`)"
        )));
    }
    Ok(())
}
