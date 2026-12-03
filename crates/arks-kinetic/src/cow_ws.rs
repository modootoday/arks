//! `K-Scale` Tier 1B: Versioned Sparse Profiles (`.arks/profiles/*.toml`) &
//! Instant CoW/Cone Workspaces + Durable Workspace Registry.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §6.1, §6.3.

use crate::atomic::now_ms;
use crate::error::KineticError;
use crate::format::{ensure_kinetic_layout, workspaces_dir};
use crate::mem_ws::InMemoryWorkspace;
use crate::resolvers::glob_match;
use arks_hash::ObjectFormat;
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeMode};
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
            ObjectFormat::Sha1 => OidKind::Sha1,
            ObjectFormat::Sha256 => OidKind::Sha256,
        };
        let raw = repo.get_object(commit_oid)?;
        let commit = Commit::decode(&raw.payload)?;
        let mut visiting = BTreeSet::new();
        let mut visited = BTreeSet::new();
        load_profile_rec_tree(
            repo,
            oid_kind,
            commit.tree,
            profile_name,
            &mut visiting,
            &mut visited,
        )
    }

    /// Load and recursively resolve `extends = [...]` from `<work_tree>/.arks/profiles/<name>.toml`.
    pub fn load_resolved_from_dir(
        work_tree: &Path,
        profile_name: &str,
    ) -> Result<Self, KineticError> {
        let mut visiting = BTreeSet::new();
        let mut visited = BTreeSet::new();
        load_profile_rec_dir(work_tree, profile_name, &mut visiting, &mut visited)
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
    visiting: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) -> Result<SparseProfile, KineticError> {
    if !visiting.insert(name.to_string()) {
        return Err(KineticError::InvalidFormat(format!(
            "cyclic sparse profile inheritance involving `{name}`"
        )));
    }
    let rel = format!(".arks/profiles/{name}.toml");
    let Some((_, blob_oid)) = crate::mem_ws::lookup_tree_path(repo, oid_kind, root_tree, &rel)?
    else {
        visiting.remove(name);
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
        if visiting.contains(parent) {
            visiting.remove(name);
            return Err(KineticError::InvalidFormat(format!(
                "cyclic sparse profile inheritance involving `{parent}`"
            )));
        }
        if visited.contains(parent) {
            continue;
        }
        let p = load_profile_rec_tree(repo, oid_kind, root_tree, parent, visiting, visited)?;
        merged.include.extend(p.include);
        merged.exclude.extend(p.exclude);
    }
    merged.include.extend(own.include);
    merged.exclude.extend(own.exclude);
    visiting.remove(name);
    visited.insert(name.to_string());
    Ok(merged)
}

fn validate_profile_name(name: &str) -> Result<(), KineticError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains(':')
        || name.contains("..")
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid sparse profile name `{name}`"
        )));
    }
    Ok(())
}

fn load_profile_rec_dir(
    work_tree: &Path,
    name: &str,
    visiting: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) -> Result<SparseProfile, KineticError> {
    validate_profile_name(name)?;
    if !visiting.insert(name.to_string()) {
        return Err(KineticError::InvalidFormat(format!(
            "cyclic sparse profile inheritance involving `{name}`"
        )));
    }
    let path = work_tree
        .join(".arks")
        .join("profiles")
        .join(format!("{name}.toml"));
    if !path.is_file() {
        visiting.remove(name);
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
        if visiting.contains(parent) {
            visiting.remove(name);
            return Err(KineticError::InvalidFormat(format!(
                "cyclic sparse profile inheritance involving `{parent}`"
            )));
        }
        if visited.contains(parent) {
            continue;
        }
        let p = load_profile_rec_dir(work_tree, parent, visiting, visited)?;
        merged.include.extend(p.include);
        merged.exclude.extend(p.exclude);
    }
    merged.include.extend(own.include);
    merged.exclude.extend(own.exclude);
    visiting.remove(name);
    visited.insert(name.to_string());
    Ok(merged)
}

/// Durable metadata record for a Kinetic workspace stored in
/// `.git/arks/kinetic/workspaces/<workspace_id>.json`.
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

/// Save a `WorkspaceRecord` atomically under `.git/arks/kinetic/workspaces/<id>.json`.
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
        if !s.ends_with(".json")
            || s.ends_with(".dirstate.json")
            || s.ends_with(".dirstate.bin")
            || s.ends_with(".tmp")
        {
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
        if delete_files
            && let Ok(bytes) = fs::read(&rec_path)
            && let Ok(rec) = serde_json::from_slice::<WorkspaceRecord>(&bytes)
            && let Some(root) = rec.root_path
        {
            let p = PathBuf::from(root);
            if p.is_dir() {
                let _ = fs::remove_dir_all(&p);
            }
        }
        let _ = fs::remove_file(&rec_path);
    }
    let dir = workspaces_dir(common_dir);
    let _ =
        crate::atomic::remove_file_if_exists(&dir.join(format!("{workspace_id}.dirstate.json")));
    let _ = crate::atomic::remove_file_if_exists(&dir.join(format!("{workspace_id}.dirstate.bin")));
    Ok(())
}

/// Materialize a sparse cone of `commit_oid` into `target_dir` (optionally cloning from
/// `cow_source_dir` via caller-supplied `clone_fn` ONLY when the source file matches the
/// exact Git blob OID and mode!).
///
/// Lazily skips entire Git subtrees outside `profile` (`O(cone size)` instead of `O(monorepo)`!).
pub fn materialize_sparse_cone<F>(
    repo: &Repository,
    commit_oid: &Oid,
    target_dir: &Path,
    profile: Option<&SparseProfile>,
    cow_source_dir: Option<&Path>,
    clone_fn: F,
) -> Result<usize, KineticError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let respect_symlinks = crate::snapshot::resolve_core_symlinks(repo);
    materialize_sparse_cone_with_symlinks(
        repo,
        commit_oid,
        target_dir,
        profile,
        cow_source_dir,
        respect_symlinks,
        clone_fn,
    )
}

/// Like [`materialize_sparse_cone`], with an explicit `respect_symlinks` policy flag.
#[allow(clippy::too_many_arguments)]
pub fn materialize_sparse_cone_with_symlinks<F>(
    repo: &Repository,
    commit_oid: &Oid,
    target_dir: &Path,
    profile: Option<&SparseProfile>,
    cow_source_dir: Option<&Path>,
    respect_symlinks: bool,
    mut clone_fn: F,
) -> Result<usize, KineticError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let format = repo.object_format();
    let oid_kind = match format {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let raw = repo.get_object(commit_oid)?;
    let commit = Commit::decode(&raw.payload)?;
    fs::create_dir_all(target_dir)?;

    let mut written = 0usize;
    materialize_tree_rec(
        repo,
        format,
        oid_kind,
        commit.tree,
        "",
        target_dir,
        profile,
        cow_source_dir,
        respect_symlinks,
        &mut clone_fn,
        &mut written,
    )?;
    Ok(written)
}

fn remove_existing_entry(dst: &Path) -> std::io::Result<()> {
    let Ok(meta) = fs::symlink_metadata(dst) else {
        return Ok(());
    };
    if meta.file_type().is_dir() {
        fs::remove_dir_all(dst)
    } else {
        #[cfg(windows)]
        {
            if let Err(err) = fs::remove_file(dst) {
                if fs::remove_dir(dst).is_ok() {
                    Ok(())
                } else {
                    Err(err)
                }
            } else {
                Ok(())
            }
        }
        #[cfg(not(windows))]
        {
            fs::remove_file(dst)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn materialize_tree_rec<F>(
    repo: &Repository,
    format: ObjectFormat,
    oid_kind: OidKind,
    tree_oid: Oid,
    prefix: &str,
    target_dir: &Path,
    profile: Option<&SparseProfile>,
    cow_source_dir: Option<&Path>,
    respect_symlinks: bool,
    clone_fn: &mut F,
    written: &mut usize,
) -> Result<(), KineticError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    if let Some(prof) = profile
        && !prefix.is_empty()
        && !prof.may_contain_dir(prefix)
    {
        return Ok(());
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
                format,
                oid_kind,
                entry.oid,
                &rel,
                target_dir,
                profile,
                cow_source_dir,
                respect_symlinks,
                clone_fn,
                written,
            )?;
            continue;
        }
        if let Some(prof) = profile
            && !prof.matches_path(&rel)
        {
            continue;
        }
        let dst = target_dir.join(&rel);
        if entry.mode == TreeMode::Gitlink {
            // Submodule gitlink: create empty mount directory without calling repo.get_object!
            fs::create_dir_all(&dst)?;
            *written += 1;
            continue;
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        if entry.mode == TreeMode::Symlink {
            let bytes = repo.get_object(&entry.oid)?.payload;
            remove_existing_entry(&dst)?;
            if respect_symlinks {
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStrExt;
                    let target = std::ffi::OsStr::from_bytes(&bytes);
                    std::os::unix::fs::symlink(target, &dst)?;
                }
                #[cfg(windows)]
                {
                    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
                    let target_str = String::from_utf8_lossy(&bytes);
                    let win_target = target_str.replace('/', "\\");
                    let target_is_dir = win_target.ends_with('\\')
                        || dst.parent().is_some_and(|p| {
                            fs::metadata(p.join(&win_target)).is_ok_and(|m| m.is_dir())
                        })
                        || cow_source_dir.is_some_and(|src_root| {
                            fs::metadata(src_root.join(&rel)).is_ok_and(|m| m.is_dir())
                        });
                    let res = if target_is_dir {
                        std::os::windows::fs::symlink_dir(&win_target, &dst)
                    } else {
                        std::os::windows::fs::symlink_file(&win_target, &dst)
                    };
                    match res {
                        Ok(()) => {}
                        Err(e)
                            if e.kind() == std::io::ErrorKind::PermissionDenied
                                || e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) =>
                        {
                            fs::write(&dst, &bytes)?;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                #[cfg(not(any(unix, windows)))]
                {
                    fs::write(&dst, &bytes)?;
                }
            } else {
                fs::write(&dst, &bytes)?;
            }
            *written += 1;
            continue;
        }

        remove_existing_entry(&dst)?;
        let cloned_via_cow = if let Some(src_root) = cow_source_dir {
            let src = src_root.join(&rel);
            if source_matches_blob_and_mode(&src, &entry.oid, entry.mode, format) {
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

fn source_matches_blob_and_mode(
    src: &Path,
    expected_oid: &Oid,
    expected_mode: TreeMode,
    format: ObjectFormat,
) -> bool {
    let Ok(meta) = fs::symlink_metadata(src) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let is_exec = meta.permissions().mode() & 0o111 != 0;
        let want_exec = expected_mode == TreeMode::Executable;
        if is_exec != want_exec {
            return false;
        }
    }
    #[cfg(not(unix))]
    let _ = expected_mode;

    let Ok(bytes) = fs::read(src) else {
        return false;
    };
    RawObject::new(ObjectKind::Blob, bytes)
        .oid(format)
        .is_ok_and(|actual| actual == *expected_oid)
}

/// Spawn a Tier 1A in-memory workspace and register it durably under `.git/arks/kinetic/workspaces/`.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::absorb::write_flat_tree;
    use arks_object::Signature;
    use arks_store::ObjectStore;
    use std::collections::BTreeMap;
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

    #[test]
    fn diamond_sparse_profile_inheritance_succeeds_and_true_cycles_fail() {
        let dir = TempDir::new().unwrap();
        let prof_dir = dir.path().join(".arks/profiles");
        fs::create_dir_all(&prof_dir).unwrap();

        fs::write(prof_dir.join("a.toml"), b"include = [\"shared/**\"]\n").unwrap();
        fs::write(
            prof_dir.join("b.toml"),
            b"extends = [\"a\"]\ninclude = [\"svc-b/**\"]\n",
        )
        .unwrap();
        fs::write(
            prof_dir.join("c.toml"),
            b"extends = [\"a\"]\ninclude = [\"svc-c/**\"]\n",
        )
        .unwrap();
        fs::write(
            prof_dir.join("d.toml"),
            b"extends = [\"b\", \"c\"]\ninclude = [\"svc-d/**\"]\n",
        )
        .unwrap();

        let resolved = SparseProfile::load_resolved_from_dir(dir.path(), "d").unwrap();
        assert_eq!(
            resolved.include,
            vec!["shared/**", "svc-b/**", "svc-c/**", "svc-d/**"]
        );

        // True cycle must still error cleanly.
        fs::write(prof_dir.join("cyc1.toml"), b"extends = [\"cyc2\"]\n").unwrap();
        fs::write(prof_dir.join("cyc2.toml"), b"extends = [\"cyc1\"]\n").unwrap();
        assert!(matches!(
            SparseProfile::load_resolved_from_dir(dir.path(), "cyc1"),
            Err(KineticError::InvalidFormat(_))
        ));
    }

    #[test]
    fn materialize_sparse_cone_verifies_cow_oid_and_handles_gitlink_and_symlink() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());

        let clean_blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"clean\n"),
            )
            .unwrap();
        let dirty_blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"committed\n"),
            )
            .unwrap();
        let sym_blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"clean.txt"),
            )
            .unwrap();
        let missing_sub_oid = Oid::from_hex("9999999999999999999999999999999999999999").unwrap();

        let mut flat = BTreeMap::new();
        flat.insert("clean.txt".into(), (TreeMode::File, clean_blob));
        flat.insert("dirty.txt".into(), (TreeMode::File, dirty_blob));
        flat.insert("link.txt".into(), (TreeMode::Symlink, sym_blob));
        flat.insert("submod".into(), (TreeMode::Gitlink, missing_sub_oid));
        let tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &flat).unwrap();

        let sig = Signature {
            name: "Dev".into(),
            email: "dev@example.com".into(),
            timestamp: 100,
            timezone: "+0000".into(),
        };
        let commit_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree,
                        parents: vec![],
                        author: sig.clone(),
                        committer: sig,
                        gpgsig: None,
                        message: "cow test\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();

        // Source dir has clean.txt matching OID and dirty.txt modified locally.
        let src_dir = TempDir::new().unwrap();
        fs::write(src_dir.path().join("clean.txt"), b"clean\n").unwrap();
        fs::write(
            src_dir.path().join("dirty.txt"),
            b"LOCAL DIRTY UNCOMMITTED\n",
        )
        .unwrap();

        let dst_dir = TempDir::new().unwrap();
        let mut cloned_paths = Vec::new();
        let count = materialize_sparse_cone(
            &repo,
            &commit_oid,
            dst_dir.path(),
            None,
            Some(src_dir.path()),
            |src, dst| {
                cloned_paths.push(src.file_name().unwrap().to_string_lossy().into_owned());
                fs::copy(src, dst).map(|_| ())
            },
        )
        .unwrap();

        assert_eq!(count, 4);
        assert_eq!(cloned_paths, vec!["clean.txt"]);
        assert_eq!(
            fs::read(dst_dir.path().join("clean.txt")).unwrap(),
            b"clean\n"
        );
        assert_eq!(
            fs::read(dst_dir.path().join("dirty.txt")).unwrap(),
            b"committed\n"
        );
        assert!(dst_dir.path().join("submod").is_dir());

        #[cfg(unix)]
        {
            let link_meta = fs::symlink_metadata(dst_dir.path().join("link.txt")).unwrap();
            assert!(link_meta.file_type().is_symlink());
            assert_eq!(
                fs::read_link(dst_dir.path().join("link.txt")).unwrap(),
                PathBuf::from("clean.txt")
            );
        }
        #[cfg(windows)]
        {
            let link_meta = fs::symlink_metadata(dst_dir.path().join("link.txt")).unwrap();
            assert!(link_meta.file_type().is_symlink() || link_meta.file_type().is_file());
            if link_meta.file_type().is_symlink() {
                assert_eq!(
                    fs::read_link(dst_dir.path().join("link.txt")).unwrap(),
                    PathBuf::from("clean.txt")
                );
            } else {
                assert_eq!(
                    fs::read(dst_dir.path().join("link.txt")).unwrap(),
                    b"clean.txt"
                );
            }
        }
    }

    #[test]
    fn materialize_sparse_cone_respects_core_symlinks_false_and_replaces_existing() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        fs::write(
            repo.common_dir().join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\tsymlinks = false\n",
        )
        .unwrap();

        let target_blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"hello\n"),
            )
            .unwrap();
        let sym_blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"sub/target.txt"),
            )
            .unwrap();
        let mut flat = BTreeMap::new();
        flat.insert("sub/target.txt".into(), (TreeMode::File, target_blob));
        flat.insert("link.txt".into(), (TreeMode::Symlink, sym_blob));
        let tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &flat).unwrap();
        let sig = Signature {
            name: "Dev".into(),
            email: format!("dev{}example.invalid", '\x40'),
            timestamp: 100,
            timezone: "+0000".into(),
        };
        let commit_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree,
                        parents: vec![],
                        author: sig.clone(),
                        committer: sig,
                        gpgsig: None,
                        message: "symlink policy test\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();

        let dst_dir = TempDir::new().unwrap();
        fs::write(dst_dir.path().join("link.txt"), b"stale-content").unwrap();
        let count = materialize_sparse_cone(
            &repo,
            &commit_oid,
            dst_dir.path(),
            None,
            None,
            |src, dst| fs::copy(src, dst).map(|_| ()),
        )
        .unwrap();
        assert_eq!(count, 2);
        let link_path = dst_dir.path().join("link.txt");
        let meta = fs::symlink_metadata(&link_path).unwrap();
        assert!(meta.file_type().is_file());
        assert!(!meta.file_type().is_symlink());
        assert_eq!(fs::read(&link_path).unwrap(), b"sub/target.txt");

        // Explicit `respect_symlinks = false` overrides even when config omits `core.symlinks = false`.
        let dst2 = TempDir::new().unwrap();
        let count2 = materialize_sparse_cone_with_symlinks(
            &repo,
            &commit_oid,
            dst2.path(),
            None,
            None,
            false,
            |src, dst| fs::copy(src, dst).map(|_| ()),
        )
        .unwrap();
        assert_eq!(count2, 2);
        assert!(
            fs::symlink_metadata(dst2.path().join("link.txt"))
                .unwrap()
                .file_type()
                .is_file()
        );
    }

    #[test]
    fn materialize_sparse_cone_unlinks_preexisting_entries_for_regular_file() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let file_bytes = b"NEW_FILE_BYTES";
        let exec_bytes = b"#!/bin/sh\necho ok\n";
        let file_blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, file_bytes),
            )
            .unwrap();
        let exec_blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, exec_bytes),
            )
            .unwrap();
        let mut flat = BTreeMap::new();
        flat.insert("entry.txt".into(), (TreeMode::File, file_blob));
        flat.insert("sub/exec.sh".into(), (TreeMode::Executable, exec_blob));
        let tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &flat).unwrap();
        let sig = Signature {
            name: "Dev".into(),
            email: format!("dev{}example.invalid", '\x40'),
            timestamp: 100,
            timezone: "+0000".into(),
        };
        let commit_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree,
                        parents: vec![],
                        author: sig.clone(),
                        committer: sig,
                        gpgsig: None,
                        message: "unlink pre-existing\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();

        let victim_dir = TempDir::new().unwrap();
        let victim = victim_dir.path().join("external_victim.txt");
        let victim_orig = b"EXTERNAL_VICTIM_ORIGINAL";
        fs::write(&victim, victim_orig).unwrap();

        let src_dir = TempDir::new().unwrap();
        fs::write(src_dir.path().join("entry.txt"), file_bytes).unwrap();
        fs::create_dir_all(src_dir.path().join("sub")).unwrap();
        fs::write(src_dir.path().join("sub/exec.sh"), exec_bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                src_dir.path().join("sub/exec.sh"),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }

        let create_file_symlink = |dst: &Path, target: &Path| -> bool {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(target, dst).is_ok()
            }
            #[cfg(windows)]
            {
                const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
                match std::os::windows::fs::symlink_file(target, dst) {
                    Ok(()) => true,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::PermissionDenied
                            || e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) =>
                    {
                        false
                    }
                    Err(e) => panic!("unexpected symlink_file error: {e}"),
                }
            }
        };

        for cow_src in [None, Some(src_dir.path())] {
            let dst_dir = TempDir::new().unwrap();
            let stale_exec_dir = dst_dir.path().join("sub/exec.sh");
            fs::create_dir_all(&stale_exec_dir).unwrap();
            fs::write(stale_exec_dir.join("stale.txt"), b"stale").unwrap();
            let entry_dst = dst_dir.path().join("entry.txt");
            let had_symlink = create_file_symlink(&entry_dst, &victim);
            if !had_symlink {
                fs::write(&entry_dst, b"stale-regular").unwrap();
            }

            let count = materialize_sparse_cone(
                &repo,
                &commit_oid,
                dst_dir.path(),
                None,
                cow_src,
                |src, dst| fs::copy(src, dst).map(|_| ()),
            )
            .unwrap();
            assert_eq!(count, 2);
            assert_eq!(fs::read(&victim).unwrap(), victim_orig);
            let entry_meta = fs::symlink_metadata(&entry_dst).unwrap();
            assert!(entry_meta.file_type().is_file());
            assert!(!entry_meta.file_type().is_symlink());
            assert_eq!(fs::read(&entry_dst).unwrap(), file_bytes);
            let exec_meta = fs::symlink_metadata(&stale_exec_dir).unwrap();
            assert!(exec_meta.file_type().is_file());
            assert_eq!(fs::read(&stale_exec_dir).unwrap(), exec_bytes);
        }
    }
}
