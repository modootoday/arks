//! `K-Scale` Tier 1B: Versioned Sparse Profiles (`.arks/profiles/*.toml`) &
//! Instant CoW/Cone Workspaces + Durable Workspace Registry.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §6.1, §6.3.

use crate::atomic::{now_ms, remove_file_if_exists, sha256_hex, write_atomic_nosync};
use crate::error::KineticError;
use crate::format::{ensure_kinetic_layout, workspaces_dir};
use crate::journal::WorkspaceView;
use crate::mem_ws::InMemoryWorkspace;
use crate::resolvers::glob_match;
use crate::store::KineticStore;
use arks_hash::ObjectFormat;
use arks_index::{Index, IndexEntry};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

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

impl WorkspaceRecord {
    /// The directory that holds the files of the workspace. `None`: they are in the overlay
    /// alone, also where a mount point is named.
    pub fn directory(&self) -> Option<&Path> {
        match self.tier {
            WorkspaceTier::Cow | WorkspaceTier::Physical => {
                self.root_path.as_deref().map(Path::new)
            }
            WorkspaceTier::InMemory | WorkspaceTier::Vfs => None,
        }
    }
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
                if let Ok(Some(sc)) = load_workspace_share_cache(common_dir, workspace_id) {
                    unlink_overlay_links(&p, &sc.shared_cache_paths);
                }
                if let Ok(ov) = load_workspace_overlay_paths(common_dir, workspace_id) {
                    unlink_overlay_links(&p, &ov);
                }
                let _ = fs::remove_dir_all(&p);
            }
        }
        let _ = fs::remove_file(&rec_path);
    }
    let dir = workspaces_dir(common_dir);
    let _ =
        crate::atomic::remove_file_if_exists(&dir.join(format!("{workspace_id}.dirstate.json")));
    let _ = crate::atomic::remove_file_if_exists(&dir.join(format!("{workspace_id}.dirstate.bin")));
    let _ = remove_file_if_exists(
        &dir.join(".share-cache")
            .join(format!("{workspace_id}.json")),
    );
    let _ = remove_file_if_exists(
        &dir.join(".overlay-ignored")
            .join(format!("{workspace_id}.json")),
    );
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

    let (cow_index, cow_index_mtime_sec) = if cow_source_dir.is_some() {
        let idx_path = repo.index_path();
        let mtime = fs::metadata(&idx_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0);
        let idx = Index::read_path(&idx_path, oid_kind).ok();
        (idx, mtime)
    } else {
        (None, 0)
    };
    let cow_index_map: HashMap<&str, &IndexEntry> = cow_index
        .as_ref()
        .map(|idx| {
            idx.entries
                .iter()
                .filter(|e| e.stage() == 0)
                .map(|e| (e.path.as_str(), e))
                .collect()
        })
        .unwrap_or_default();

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
        &cow_index_map,
        cow_index_mtime_sec,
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
    cow_index: &HashMap<&str, &IndexEntry>,
    cow_index_mtime_sec: u32,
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
                cow_index,
                cow_index_mtime_sec,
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
            let idx_entry = cow_index.get(rel.as_str()).copied();
            if source_matches_blob_and_mode(
                &src,
                &entry.oid,
                entry.mode,
                format,
                idx_entry,
                cow_index_mtime_sec,
            ) {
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
    idx_entry: Option<&IndexEntry>,
    index_mtime_sec: u32,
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

    if let Some(ex) = idx_entry
        && index_mtime_sec != 0
        && ex.mtime_sec != 0
        && ex.oid == *expected_oid
    {
        let mtime_sec = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0);
        let sz = meta.len().min(u32::MAX as u64) as u32;
        let matches_stat = mtime_sec != 0
            && mtime_sec < index_mtime_sec
            && ex.mtime_sec == mtime_sec
            && ex.size == sz;
        #[cfg(unix)]
        let matches_stat = matches_stat && {
            use std::os::unix::fs::MetadataExt;
            ex.dev == meta.dev() as u32 && ex.ino == meta.ino() as u32
        };
        if matches_stat {
            return true;
        }
    }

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

/// Default ecosystem build/package cache directories eligible for opt-in `--share-cache`.
pub const DEFAULT_SHARE_CACHE_DIRS: &[&str] = &["target", ".cargo", "node_modules"];

/// Return the default ecosystem build-cache directories (`target`, `.cargo`, `node_modules`).
pub fn default_share_cache_dirs() -> Vec<String> {
    DEFAULT_SHARE_CACHE_DIRS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Configuration for opt-in `--share-cache` CoW workspace build-cache sharing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareCacheConfig {
    pub enabled: bool,
    #[serde(default)]
    pub rel_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_key: Option<String>,
}

impl ShareCacheConfig {
    /// Construct an enabled `--share-cache` config using default ecosystem cache directories.
    pub fn default_enabled() -> Self {
        Self {
            enabled: true,
            rel_paths: Vec::new(),
            repo_key: None,
        }
    }

    /// Construct an enabled `--share-cache` config with explicitly validated relative paths.
    pub fn with_paths(rel_paths: Vec<String>) -> Result<Self, KineticError> {
        let mut validated = Vec::with_capacity(rel_paths.len());
        let mut seen = BTreeSet::new();
        for raw in rel_paths {
            let norm = validate_share_cache_rel_path(&raw)?;
            if seen.insert(norm.clone()) {
                validated.push(norm);
            }
        }
        Ok(Self {
            enabled: true,
            rel_paths: validated,
            repo_key: None,
        })
    }

    /// Resolve the effective cache relative paths, filtering default dirs that conflict
    /// with an active sparse `profile` cone.
    pub fn effective_paths(
        &self,
        profile: Option<&SparseProfile>,
    ) -> Result<Vec<String>, KineticError> {
        if !self.enabled {
            return Ok(Vec::new());
        }
        if self.rel_paths.is_empty() {
            let mut out = Vec::new();
            for dir in default_share_cache_dirs() {
                if let Some(prof) = profile
                    && !prof.include.is_empty()
                    && prof.matches_path(&dir)
                {
                    continue;
                }
                out.push(dir);
            }
            return Ok(out);
        }
        let mut out = Vec::with_capacity(self.rel_paths.len());
        let mut seen = BTreeSet::new();
        for raw in &self.rel_paths {
            let norm = validate_share_cache_rel_path(raw)?;
            if seen.insert(norm.clone()) {
                out.push(norm);
            }
        }
        Ok(out)
    }
}

/// Sidecar metadata recording shared-cache bindings for a Kinetic workspace without
/// altering [`WorkspaceRecord`]'s public struct fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceShareCacheMetadata {
    pub workspace_id: String,
    #[serde(default)]
    pub shared_cache_paths: Vec<String>,
    pub cache_root: String,
    pub updated_at_ms: u64,
}

fn share_cache_meta_path(common_dir: &Path, workspace_id: &str) -> PathBuf {
    workspaces_dir(common_dir)
        .join(".share-cache")
        .join(format!("{workspace_id}.json"))
}

/// Persist shared-cache binding metadata for `workspace_id` under
/// `.git/arks/kinetic/workspaces/.share-cache/<workspace_id>.json`.
pub fn save_workspace_share_cache(
    common_dir: &Path,
    workspace_id: &str,
    shared_cache_paths: &[String],
    cache_root: &Path,
) -> Result<(), KineticError> {
    validate_workspace_id(workspace_id)?;
    let wdir = workspaces_dir(common_dir);
    if !wdir.is_dir() {
        ensure_kinetic_layout(common_dir)?;
    }
    let meta = WorkspaceShareCacheMetadata {
        workspace_id: workspace_id.to_string(),
        shared_cache_paths: shared_cache_paths.to_vec(),
        cache_root: normalize_git_path(cache_root),
        updated_at_ms: now_ms(),
    };
    let bytes = serde_json::to_vec_pretty(&meta)?;
    write_atomic_nosync(&share_cache_meta_path(common_dir, workspace_id), &bytes)
}

/// Load persisted shared-cache binding metadata for `workspace_id`, if present.
pub fn load_workspace_share_cache(
    common_dir: &Path,
    workspace_id: &str,
) -> Result<Option<WorkspaceShareCacheMetadata>, KineticError> {
    validate_workspace_id(workspace_id)?;
    let path = share_cache_meta_path(common_dir, workspace_id);
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

/// Sidecar metadata recording ignored dependency overlay relative paths for a workspace or sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceOverlayMetadata {
    pub workspace_id: String,
    #[serde(default)]
    pub overlay_paths: Vec<String>,
    pub updated_at_ms: u64,
}

fn overlay_meta_path(common_dir: &Path, workspace_id: &str) -> PathBuf {
    workspaces_dir(common_dir)
        .join(".overlay-ignored")
        .join(format!("{workspace_id}.json"))
}

/// Persist validated `--overlay-ignored` relative paths for `workspace_id` under
/// `.git/arks/kinetic/workspaces/.overlay-ignored/<workspace_id>.json`.
pub fn save_workspace_overlay_paths(
    common_dir: &Path,
    workspace_id: &str,
    overlay_paths: &[String],
) -> Result<(), KineticError> {
    validate_workspace_id(workspace_id)?;
    let wdir = workspaces_dir(common_dir);
    if !wdir.is_dir() {
        ensure_kinetic_layout(common_dir)?;
    }
    let mut validated = Vec::with_capacity(overlay_paths.len());
    let mut seen = BTreeSet::new();
    for raw in overlay_paths {
        let norm = validate_share_cache_rel_path(raw)?;
        if seen.insert(norm.clone()) {
            validated.push(norm);
        }
    }
    let meta = WorkspaceOverlayMetadata {
        workspace_id: workspace_id.to_string(),
        overlay_paths: validated,
        updated_at_ms: now_ms(),
    };
    let bytes = serde_json::to_vec_pretty(&meta)?;
    write_atomic_nosync(&overlay_meta_path(common_dir, workspace_id), &bytes)
}

/// Load persisted `--overlay-ignored` relative paths for `workspace_id`.
pub fn load_workspace_overlay_paths(
    common_dir: &Path,
    workspace_id: &str,
) -> Result<Vec<String>, KineticError> {
    validate_workspace_id(workspace_id)?;
    let path = overlay_meta_path(common_dir, workspace_id);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let bytes = fs::read(&path)?;
    let meta: WorkspaceOverlayMetadata = serde_json::from_slice(&bytes)?;
    Ok(meta.overlay_paths)
}

/// Collect all arks-managed cache/overlay symlink relative paths bound in `work_tree`.
pub fn collect_managed_link_paths_for_worktree(
    common_dir: &Path,
    work_tree: &Path,
    workspace_id_hint: Option<&str>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut candidate_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(id) = workspace_id_hint
        && validate_workspace_id(id).is_ok()
    {
        candidate_ids.insert(id.to_string());
    }
    // Check `<work_tree>/.git` pointer -> `.../worktrees/arks-<id>`
    let dot_git = work_tree.join(".git");
    if dot_git.is_file()
        && let Ok(text) = fs::read_to_string(&dot_git)
        && let Some(raw) = text.trim().strip_prefix("gitdir:")
    {
        let p = Path::new(raw.trim());
        if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
            let ws_id = fname.strip_prefix("arks-").unwrap_or(fname);
            if validate_workspace_id(ws_id).is_ok() {
                candidate_ids.insert(ws_id.to_string());
            }
        }
    }
    // Also match saved WorkspaceRecord whose root_path matches `work_tree`.
    let canon_wt = fs::canonicalize(work_tree).ok();
    if let Ok(records) = list_workspace_records(common_dir) {
        for rec in records {
            if let Some(ref rp) = rec.root_path {
                let p = Path::new(rp);
                let matches = p == work_tree
                    || canon_wt
                        .as_ref()
                        .zip(fs::canonicalize(p).ok())
                        .is_some_and(|(a, b)| *a == b);
                if matches {
                    candidate_ids.insert(rec.workspace_id);
                }
            }
        }
    }
    for id in candidate_ids {
        if let Ok(Some(sc)) = load_workspace_share_cache(common_dir, &id) {
            out.extend(sc.shared_cache_paths);
        }
        if let Ok(ov) = load_workspace_overlay_paths(common_dir, &id) {
            out.extend(ov);
        }
    }
    out
}

/// Idempotently add root-anchored exclude entries (`/<rel>`) for arks-managed
/// cache/overlay symlinks to `<common_dir>/info/exclude` so stock `git status`
/// and `git add -A` inside CoW workspaces/sandboxes ignore bound symlinks.
pub fn register_managed_info_excludes(
    common_dir: &Path,
    rel_paths: &[String],
) -> Result<(), KineticError> {
    if rel_paths.is_empty() {
        return Ok(());
    }
    let info_dir = common_dir.join("info");
    fs::create_dir_all(&info_dir)?;
    let exclude_path = info_dir.join("exclude");
    let orig = if exclude_path.is_file() {
        fs::read_to_string(&exclude_path)?
    } else {
        String::new()
    };
    let existing: BTreeSet<&str> = orig.lines().map(str::trim).collect();
    let mut additions = Vec::new();
    for raw in rel_paths {
        let norm = validate_share_cache_rel_path(raw)?;
        let anchored = format!("/{norm}");
        if !existing.contains(anchored.as_str()) && !existing.contains(norm.as_str()) {
            additions.push(anchored);
        }
    }
    if additions.is_empty() {
        return Ok(());
    }
    let mut updated = orig;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    if !updated.contains("# arks-managed-cache-excludes") {
        updated.push_str("# arks-managed-cache-excludes\n");
    }
    for line in additions {
        updated.push_str(&line);
        updated.push('\n');
    }
    write_atomic_nosync(&exclude_path, updated.as_bytes())
}

/// Safely unlink any directory symlinks at `rel_paths` inside `ws_root` without modifying the
/// symlink target directories.
pub fn unlink_overlay_links(ws_root: &Path, rel_paths: &[String]) {
    for raw in rel_paths {
        let Ok(norm) = validate_share_cache_rel_path(raw) else {
            continue;
        };
        let target = norm
            .split('/')
            .fold(ws_root.to_path_buf(), |p, seg| p.join(seg));
        if let Ok(meta) = fs::symlink_metadata(&target)
            && meta.file_type().is_symlink()
        {
            #[cfg(windows)]
            {
                let _ = fs::remove_dir(&target).or_else(|_| fs::remove_file(&target));
            }
            #[cfg(not(windows))]
            {
                let _ = fs::remove_file(&target);
            }
        }
    }
}

fn normalize_git_path(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(&raw);
    stripped.replace('\\', "/")
}

#[cfg(windows)]
fn strip_verbatim_path(p: PathBuf) -> PathBuf {
    let raw = p.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p
    }
}

/// Register a physical linked worktree in Kinetic (`WorkspaceRecord` with
/// `WorkspaceTier::Physical` and `K-Journal` `RepoView.workspaces` `WorkspaceView`),
/// unifying `arks worktree add` with `arks ws spawn --colocate`.
pub fn register_worktree_workspace(
    repo: &Repository,
    kstore: &KineticStore,
    ws_id: &str,
    wt_path: &Path,
    head_oid: &Oid,
    actor: &str,
) -> Result<WorkspaceRecord, KineticError> {
    validate_workspace_id(ws_id)?;
    let resolved_path = fs::canonicalize(wt_path).unwrap_or_else(|_| wt_path.to_path_buf());
    let norm_path = normalize_git_path(&resolved_path);
    let head_hex = head_oid.to_hex();

    let rec = WorkspaceRecord {
        workspace_id: ws_id.to_string(),
        tier: WorkspaceTier::Physical,
        base_commit_oid: head_hex.clone(),
        current_commit_oid: head_hex.clone(),
        profile: None,
        root_path: Some(norm_path),
        created_at_ms: now_ms(),
        in_memory: None,
    };
    save_workspace_record(repo.common_dir(), &rec)?;

    let (heads, mut view) = kstore.journal().current_view()?;
    let env = kstore.get_or_synth_envelope(repo, head_oid)?;
    view.workspaces.insert(
        ws_id.to_string(),
        WorkspaceView {
            workspace_id: ws_id.to_string(),
            commit_oid: head_hex.clone(),
            change_uid: Some(env.change_uid.to_base32()),
        },
    );
    view.visible_heads.insert(head_hex);

    kstore.journal().commit_op(
        heads,
        &view,
        actor,
        ws_id,
        vec![
            "arks".into(),
            "worktree".into(),
            "add".into(),
            ws_id.to_string(),
        ],
        format!("register physical worktree workspace `{ws_id}`"),
    )?;

    Ok(rec)
}

/// Unregister a physical linked worktree from Kinetic (`WorkspaceRecord`, dirstate,
/// share-cache sidecar, and `K-Journal` `RepoView.workspaces`), unifying
/// `arks worktree remove|prune` with `arks ws remove`.
pub fn unregister_worktree_workspace(
    repo: &Repository,
    kstore: &KineticStore,
    ws_id: &str,
    actor: &str,
) -> Result<(), KineticError> {
    validate_workspace_id(ws_id)?;
    remove_workspace_record(repo.common_dir(), ws_id, false)?;

    let (heads, mut view) = kstore.journal().current_view()?;
    if let Some(old_ws) = view.workspaces.remove(ws_id) {
        let mut still_referenced = view.head_oid.as_deref() == Some(old_ws.commit_oid.as_str());
        if !still_referenced {
            still_referenced = view
                .refs
                .values()
                .any(|s| s.targets().contains(&old_ws.commit_oid.as_str()));
        }
        if !still_referenced {
            still_referenced = view
                .workspaces
                .values()
                .any(|w| w.commit_oid == old_ws.commit_oid);
        }
        if !still_referenced {
            view.visible_heads.remove(&old_ws.commit_oid);
        }

        kstore.journal().commit_op(
            heads,
            &view,
            actor,
            ws_id,
            vec![
                "arks".into(),
                "worktree".into(),
                "remove".into(),
                ws_id.to_string(),
            ],
            format!("unregister physical worktree workspace `{ws_id}`"),
        )?;
    }

    Ok(())
}

/// Validate a relative cache path for `--share-cache`.
///
/// Rejects empty strings, leading/trailing slashes, backslashes, drive prefixes (`:`),
/// `.`, `..`, NUL/control characters, `.git`, and `.arks`.
pub fn validate_share_cache_rel_path(raw: &str) -> Result<String, KineticError> {
    if raw.is_empty()
        || raw.trim().is_empty()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.chars().any(|c| c.is_control())
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid `--share-cache` relative path `{raw}`"
        )));
    }
    let mut segments = Vec::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    KineticError::InvalidFormat(format!(
                        "non-UTF8 segment in `--share-cache` path `{raw}`"
                    ))
                })?;
                if s.is_empty()
                    || s == "."
                    || s == ".."
                    || s.eq_ignore_ascii_case(".git")
                    || s.eq_ignore_ascii_case(".arks")
                {
                    return Err(KineticError::InvalidFormat(format!(
                        "forbidden segment `{s}` in `--share-cache` path `{raw}`"
                    )));
                }
                segments.push(s);
            }
            Component::Prefix(_)
            | Component::RootDir
            | Component::CurDir
            | Component::ParentDir => {
                return Err(KineticError::InvalidFormat(format!(
                    "path traversal or absolute prefix rejected in `--share-cache` path `{raw}`"
                )));
            }
        }
    }
    if segments.is_empty() {
        return Err(KineticError::InvalidFormat(format!(
            "empty `--share-cache` relative path `{raw}`"
        )));
    }
    Ok(segments.join("/"))
}

/// Directory under `<common_dir>/arks/` that holds the `ws spawn --share-cache` stores.
pub const SHARE_CACHE_DIR_NAME: &str = "cache";

/// `<common_dir>/arks/cache/`: parent of every repository-keyed share-cache store.
pub fn share_cache_store_parent(repo_common_dir: &Path) -> PathBuf {
    repo_common_dir.join("arks").join(SHARE_CACHE_DIR_NAME)
}

/// Derive the repository-scoped shared cache root under `<common_dir>/arks/cache/<repo-key>/`.
pub fn shared_cache_root_for_repo(repo_common_dir: &Path) -> Result<PathBuf, KineticError> {
    let canon_common = fs::canonicalize(repo_common_dir)?;
    let norm = normalize_git_path(&canon_common);
    let key = &sha256_hex(norm.as_bytes())[..16];
    Ok(share_cache_store_parent(repo_common_dir).join(key))
}

fn ensure_no_symlink_in_ancestors(root: &Path, rel_segments: &[&str]) -> Result<(), KineticError> {
    let mut cur = root.to_path_buf();
    for seg in rel_segments {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(KineticError::InvalidOp(format!(
                        "refusing share-cache binding across pre-existing symlink `{}`",
                        cur.display()
                    )));
                }
                if !meta.file_type().is_dir() {
                    return Err(KineticError::InvalidOp(format!(
                        "expected directory at intermediate path `{}`, found non-directory",
                        cur.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur)?;
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

/// Bind `cache_rel_paths` inside `ws_root` to repository-scoped shared cache directories
/// under `<repo_common_dir>/arks/cache/<repo-key>/`.
///
/// Enforces strict relative path validation, canonical containment inside both `ws_root`
/// and the shared cache root, and fails closed on pre-existing symlink escapes or
/// non-empty workspace directories.
pub fn bind_shared_cache(
    repo_common_dir: &Path,
    work_tree: Option<&Path>,
    ws_root: &Path,
    cache_rel_paths: &[String],
) -> Result<Vec<String>, KineticError> {
    if cache_rel_paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut validated = Vec::with_capacity(cache_rel_paths.len());
    let mut seen = BTreeSet::new();
    for raw in cache_rel_paths {
        let norm = validate_share_cache_rel_path(raw)?;
        if seen.insert(norm.clone()) {
            validated.push(norm);
        }
    }

    let ws_meta = fs::symlink_metadata(ws_root)?;
    if ws_meta.file_type().is_symlink() || !ws_meta.file_type().is_dir() {
        return Err(KineticError::InvalidOp(format!(
            "workspace root `{}` must be a real non-symlink directory",
            ws_root.display()
        )));
    }
    let canon_ws_root = fs::canonicalize(ws_root)?;

    if let Some(wt) = work_tree
        && wt.exists()
        && let Ok(canon_wt) = fs::canonicalize(wt)
        && canon_wt == canon_ws_root
    {
        return Err(KineticError::InvalidOp(format!(
            "refusing `--share-cache` directly inside primary worktree `{}`",
            ws_root.display()
        )));
    }

    let arks_dir = repo_common_dir.join("arks");
    let cache_parent = share_cache_store_parent(repo_common_dir);
    for ancestor in [&arks_dir, &cache_parent] {
        if let Ok(meta) = fs::symlink_metadata(ancestor)
            && meta.file_type().is_symlink()
        {
            return Err(KineticError::InvalidOp(format!(
                "refusing share-cache binding through symlinked `{}`",
                ancestor.display()
            )));
        }
    }

    let cache_root = shared_cache_root_for_repo(repo_common_dir)?;
    if let Ok(meta) = fs::symlink_metadata(&cache_root)
        && meta.file_type().is_symlink()
    {
        return Err(KineticError::InvalidOp(format!(
            "refusing share-cache binding through symlinked cache root `{}`",
            cache_root.display()
        )));
    }
    fs::create_dir_all(&cache_root)?;
    let canon_cache_root = fs::canonicalize(&cache_root)?;

    let mut bound = Vec::with_capacity(validated.len());
    for rel in validated {
        let segs: Vec<&str> = rel.split('/').collect();
        let (parent_segs, leaf) = segs.split_at(segs.len() - 1);
        let leaf = leaf[0];

        ensure_no_symlink_in_ancestors(ws_root, parent_segs)?;
        ensure_no_symlink_in_ancestors(&cache_root, parent_segs)?;

        let ws_parent = parent_segs
            .iter()
            .fold(ws_root.to_path_buf(), |p, s| p.join(s));
        let canon_ws_parent = fs::canonicalize(&ws_parent)?;
        if !canon_ws_parent.starts_with(&canon_ws_root) {
            return Err(KineticError::InvalidOp(format!(
                "workspace cache parent `{}` escaped workspace root `{}`",
                canon_ws_parent.display(),
                canon_ws_root.display()
            )));
        }

        let ws_target = ws_parent.join(leaf);
        if let Ok(meta) = fs::symlink_metadata(&ws_target) {
            if meta.file_type().is_symlink() {
                return Err(KineticError::InvalidOp(format!(
                    "pre-existing symlink escape rejected at `{}`",
                    ws_target.display()
                )));
            }
            if meta.file_type().is_dir() {
                let is_empty = fs::read_dir(&ws_target)?.next().is_none();
                if !is_empty {
                    return Err(KineticError::InvalidOp(format!(
                        "cannot bind shared cache over non-empty workspace directory `{}`",
                        ws_target.display()
                    )));
                }
                fs::remove_dir(&ws_target)?;
            } else {
                return Err(KineticError::InvalidOp(format!(
                    "cannot bind shared cache over existing non-directory `{}`",
                    ws_target.display()
                )));
            }
        }

        let backing = parent_segs
            .iter()
            .fold(cache_root.clone(), |p, s| p.join(s))
            .join(leaf);
        let backing_existed = if let Ok(meta) = fs::symlink_metadata(&backing) {
            if meta.file_type().is_symlink() {
                return Err(KineticError::InvalidOp(format!(
                    "pre-existing symlink rejected in shared cache backing `{}`",
                    backing.display()
                )));
            }
            if !meta.file_type().is_dir() {
                return Err(KineticError::InvalidOp(format!(
                    "shared cache backing `{}` is not a directory",
                    backing.display()
                )));
            }
            true
        } else {
            fs::create_dir_all(&backing)?;
            false
        };

        let canon_backing = fs::canonicalize(&backing)?;
        if !canon_backing.starts_with(&canon_cache_root) || canon_backing == canon_cache_root {
            return Err(KineticError::InvalidOp(format!(
                "shared cache backing `{}` escaped cache root `{}`",
                canon_backing.display(),
                canon_cache_root.display()
            )));
        }

        // The primary worktree's copy of this cache directory, when it exists as a
        // real directory distinct from the shared backing.
        let canon_wt = work_tree.and_then(|wt| fs::canonicalize(wt).ok());
        let canon_src = work_tree
            .map(|wt| rel.split('/').fold(wt.to_path_buf(), |p, s| p.join(s)))
            .and_then(|wt_src| fs::canonicalize(wt_src).ok())
            .filter(|src| src.is_dir() && *src != canon_backing);

        // Seed an empty shared cache entry on first bind from the primary worktree's
        // existing ignored directory (if present and non-empty).
        let cache_empty = fs::read_dir(&canon_backing)?.next().is_none();
        if (!backing_existed || cache_empty)
            && let Some(ref src) = canon_src
            && fs::read_dir(src)?.next().is_some()
        {
            let mut internal_links = Vec::new();
            let _ = seed_cache_dir_from_worktree(src, &canon_backing, 0, &mut internal_links);
            seed_internal_symlinks(src, &canon_backing, &internal_links);
        }

        // Workspace-package links (`node_modules/<pkg> -> ../packages/<pkg>`) point at
        // checkout content, so they can never live in the shared cache: each workspace
        // needs its own link to its own checkout.
        let package_links = match (&canon_wt, &canon_src) {
            (Some(wt), Some(src)) => collect_workspace_package_links(wt, src),
            _ => Vec::new(),
        };

        if package_links.is_empty() {
            let link_target = relative_path_from(&canon_ws_parent, &canon_backing)
                .unwrap_or_else(|| canon_backing.clone());
            create_dir_symlink_checked(
                &link_target,
                &canon_backing,
                &ws_target,
                &canon_cache_root,
            )?;
        } else {
            bind_split_cache_dir(
                &ws_target,
                &canon_ws_root,
                &canon_backing,
                &canon_cache_root,
                &package_links,
            )?;
        }

        bound.push(rel);
    }

    Ok(bound)
}

const MAX_CACHE_SEED_DEPTH: usize = 64;

fn seed_cache_dir_from_worktree(
    src_dir: &Path,
    dst_dir: &Path,
    depth: usize,
    internal_links: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), KineticError> {
    if depth >= MAX_CACHE_SEED_DEPTH {
        return Ok(());
    }
    for entry in fs::read_dir(src_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let src_path = entry.path();
        let dst_path = dst_dir.join(&name);
        let meta = fs::symlink_metadata(&src_path)?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            // Recreated after every real file exists; see `seed_internal_symlinks`.
            internal_links.push((src_path, dst_path));
            continue;
        }
        if ft.is_dir() {
            if !dst_path.exists() {
                fs::create_dir_all(&dst_path)?;
            }
            seed_cache_dir_from_worktree(&src_path, &dst_path, depth + 1, internal_links)?;
        } else if ft.is_file() && !dst_path.exists() && fs::hard_link(&src_path, &dst_path).is_err()
        {
            let _ = fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn create_symlink_raw(target: &Path, link: &Path, target_is_dir: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let _ = target_is_dir;
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        if target_is_dir {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link, target_is_dir);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "symlinks are unsupported on this platform",
        ))
    }
}

/// Recreate, inside the shared cache, the relative symlinks of the seeded directory
/// that resolve inside that same directory (package-manager stores such as
/// `node_modules/<pkg> -> .pnpm/<pkg>@<ver>/node_modules/<pkg>` and `.bin` shims).
///
/// The link text is copied verbatim, so it resolves to the mirrored entry inside the
/// cache. Absolute links, links leaving the seeded directory, and any recreated link
/// that fails to resolve strictly inside `dst_root` are dropped. Best effort: a link
/// that cannot be created is skipped.
fn seed_internal_symlinks(src_root: &Path, dst_root: &Path, links: &[(PathBuf, PathBuf)]) {
    let mut created = Vec::new();
    for (src, dst) in links {
        if fs::symlink_metadata(dst).is_ok() {
            continue;
        }
        let Ok(raw) = fs::read_link(src) else {
            continue;
        };
        if raw.is_absolute() || raw.has_root() {
            continue;
        }
        let Ok(canon) = fs::canonicalize(src) else {
            continue;
        };
        if !canon.starts_with(src_root) {
            continue;
        }
        if create_symlink_raw(&raw, dst, canon.is_dir()).is_ok() {
            created.push(dst.clone());
        }
    }
    // Verify after all links exist so link-to-link chains resolve.
    for dst in created {
        let contained = fs::canonicalize(&dst).is_ok_and(|c| c.starts_with(dst_root));
        if !contained {
            let _ = remove_existing_entry(&dst);
        }
    }
}

/// A package-manager workspace link found in the primary worktree's cache directory.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspacePackageLink {
    /// Entry name inside the cache directory: `<pkg>` or `@<scope>/<pkg>`.
    name: String,
    /// Repo-relative path segments of the package directory the link resolves to.
    worktree_rel: Vec<String>,
}

/// Find symlinks at `<src>/<pkg>` and `<src>/@<scope>/<pkg>` that resolve to a
/// directory inside the primary worktree but outside `canon_src` itself.
fn collect_workspace_package_links(canon_wt: &Path, canon_src: &Path) -> Vec<WorkspacePackageLink> {
    fn scan(
        canon_wt: &Path,
        canon_src: &Path,
        dir: &Path,
        scope: Option<&str>,
        out: &mut Vec<WorkspacePackageLink>,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                let Ok(canon) = fs::canonicalize(&path) else {
                    continue;
                };
                if !canon.is_dir() || canon.starts_with(canon_src) {
                    continue;
                }
                let Ok(rel) = canon.strip_prefix(canon_wt) else {
                    continue;
                };
                let segs: Option<Vec<String>> = rel
                    .components()
                    .map(|c| match c {
                        std::path::Component::Normal(s) => s.to_str().map(str::to_string),
                        _ => None,
                    })
                    .collect();
                let Some(segs) = segs else {
                    continue;
                };
                if segs.is_empty() || segs[0].eq_ignore_ascii_case(".git") {
                    continue;
                }
                out.push(WorkspacePackageLink {
                    name: match scope {
                        Some(s) => format!("{s}/{name}"),
                        None => name,
                    },
                    worktree_rel: segs,
                });
            } else if scope.is_none() && meta.file_type().is_dir() && name.starts_with('@') {
                scan(canon_wt, canon_src, &path, Some(&name), out);
            }
        }
    }
    let mut out = Vec::new();
    scan(canon_wt, canon_src, canon_src, None, &mut out);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Link one shared-cache entry into a workspace-local cache directory.
fn link_cache_entry(src: &Path, dst: &Path, canon_cache_root: &Path) -> Result<(), KineticError> {
    // Broken or escaping entries are skipped rather than linked.
    let Ok(canon) = fs::canonicalize(src) else {
        return Ok(());
    };
    if !canon.starts_with(canon_cache_root) {
        return Ok(());
    }
    if canon.is_dir() {
        let parent = dst.parent().unwrap_or(dst);
        let rel = relative_path_from(parent, &canon).unwrap_or_else(|| canon.clone());
        create_dir_symlink_checked(&rel, &canon, dst, canon_cache_root)
    } else {
        if fs::hard_link(&canon, dst).is_err() {
            let _ = fs::copy(&canon, dst)?;
        }
        Ok(())
    }
}

/// Bind a cache directory that holds workspace-package links as a real directory
/// inside the workspace: every shared-cache entry is linked into it individually,
/// and each workspace-package link is recreated against the workspace's own checkout.
fn bind_split_cache_dir(
    ws_target: &Path,
    canon_ws_root: &Path,
    canon_backing: &Path,
    canon_cache_root: &Path,
    package_links: &[WorkspacePackageLink],
) -> Result<(), KineticError> {
    fs::create_dir(ws_target)?;
    let canon_target = fs::canonicalize(ws_target)?;
    if !canon_target.starts_with(canon_ws_root) {
        return Err(KineticError::InvalidOp(format!(
            "workspace cache directory `{}` escaped workspace root `{}`",
            canon_target.display(),
            canon_ws_root.display()
        )));
    }
    let scopes: BTreeSet<&str> = package_links
        .iter()
        .filter_map(|l| l.name.split_once('/').map(|(scope, _)| scope))
        .collect();

    for entry in fs::read_dir(canon_backing)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let src = entry.path();
        let is_real_dir = fs::symlink_metadata(&src).is_ok_and(|m| m.file_type().is_dir());
        if is_real_dir && scopes.contains(name.as_str()) {
            let scope_dir = canon_target.join(&name);
            fs::create_dir(&scope_dir)?;
            for child in fs::read_dir(&src)? {
                let child = child?;
                link_cache_entry(
                    &child.path(),
                    &scope_dir.join(child.file_name()),
                    canon_cache_root,
                )?;
            }
        } else {
            link_cache_entry(&src, &canon_target.join(&name), canon_cache_root)?;
        }
    }

    for link in package_links {
        let link_path = link
            .name
            .split('/')
            .fold(canon_target.clone(), |p, s| p.join(s));
        if fs::symlink_metadata(&link_path).is_ok() {
            continue;
        }
        // The package may be absent from this workspace's checkout (untracked in the
        // primary worktree, or outside a sparse profile): leave it unresolved.
        let pkg_dir = link
            .worktree_rel
            .iter()
            .fold(canon_ws_root.to_path_buf(), |p, s| p.join(s));
        let Ok(canon_pkg) = fs::canonicalize(&pkg_dir) else {
            continue;
        };
        if !canon_pkg.is_dir() || !canon_pkg.starts_with(canon_ws_root) {
            continue;
        }
        let Some(parent) = link_path.parent() else {
            continue;
        };
        fs::create_dir_all(parent)?;
        let rel = relative_path_from(parent, &canon_pkg).unwrap_or_else(|| canon_pkg.clone());
        create_dir_symlink_checked(&rel, &canon_pkg, &link_path, canon_ws_root)?;
    }
    Ok(())
}

fn relative_path_from(base_dir: &Path, target: &Path) -> Option<PathBuf> {
    use std::path::Component;
    #[cfg(windows)]
    let (base, tgt) = (
        strip_verbatim_path(base_dir.to_path_buf()),
        strip_verbatim_path(target.to_path_buf()),
    );
    #[cfg(not(windows))]
    let (base, tgt) = (base_dir.to_path_buf(), target.to_path_buf());

    let b_comps: Vec<Component<'_>> = base.components().collect();
    let t_comps: Vec<Component<'_>> = tgt.components().collect();
    // Require matching Prefix/RootDir (avoid mixing Windows drive letters).
    if b_comps.first() != t_comps.first() {
        return None;
    }
    let mut common = 0usize;
    while common < b_comps.len() && common < t_comps.len() && b_comps[common] == t_comps[common] {
        common += 1;
    }
    let mut rel = PathBuf::new();
    for c in &b_comps[common..] {
        if matches!(c, Component::Normal(_)) {
            rel.push("..");
        }
    }
    for c in &t_comps[common..] {
        rel.push(c.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        rel.push(".");
    }
    Some(rel)
}

fn create_dir_symlink_checked(
    link_target: &Path,
    canon_target: &Path,
    link_path: &Path,
    allowed_root: &Path,
) -> Result<(), KineticError> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(link_target, link_path)?;
    }
    #[cfg(windows)]
    {
        let clean_target = strip_verbatim_path(link_target.to_path_buf());
        std::os::windows::fs::symlink_dir(&clean_target, link_path)?;
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = link_target;
        return Err(KineticError::InvalidOp(
            "directory overlay links are unsupported on this platform".into(),
        ));
    }

    // Post-link canonical containment verification.
    let post_meta = fs::symlink_metadata(link_path)?;
    if !post_meta.file_type().is_symlink() {
        return Err(KineticError::InvalidOp(format!(
            "post-link verification failed: `{}` is not a directory link",
            link_path.display()
        )));
    }
    let post_canon = fs::canonicalize(link_path)?;
    if post_canon != canon_target || !post_canon.starts_with(allowed_root) {
        let _ = remove_existing_entry(link_path);
        return Err(KineticError::InvalidOp(format!(
            "post-link canonical containment failed for `{}`",
            link_path.display()
        )));
    }
    Ok(())
}

/// Bind ignored dependency/build directories (for example `node_modules` or `dist`) from
/// `source_work_tree` into `ws_root` via containment-verified directory symlinks.
///
/// Paths missing in `source_work_tree` are skipped without error; existing non-empty or
/// non-directory targets in `ws_root` fail closed so tracked files are never overwritten.
pub fn bind_worktree_ignored_overlay(
    source_work_tree: &Path,
    ws_root: &Path,
    overlay_rel_paths: &[String],
) -> Result<Vec<String>, KineticError> {
    if overlay_rel_paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut validated = Vec::with_capacity(overlay_rel_paths.len());
    let mut seen = BTreeSet::new();
    for raw in overlay_rel_paths {
        let norm = validate_share_cache_rel_path(raw)?;
        if seen.insert(norm.clone()) {
            validated.push(norm);
        }
    }

    let ws_meta = fs::symlink_metadata(ws_root)?;
    if ws_meta.file_type().is_symlink() || !ws_meta.file_type().is_dir() {
        return Err(KineticError::InvalidOp(format!(
            "workspace root `{}` must be a real non-symlink directory",
            ws_root.display()
        )));
    }
    let src_meta = fs::symlink_metadata(source_work_tree)?;
    if src_meta.file_type().is_symlink() || !src_meta.file_type().is_dir() {
        return Err(KineticError::InvalidOp(format!(
            "source worktree `{}` must be a real non-symlink directory",
            source_work_tree.display()
        )));
    }
    let canon_ws_root = fs::canonicalize(ws_root)?;
    let canon_src_root = fs::canonicalize(source_work_tree)?;
    if canon_ws_root == canon_src_root {
        return Err(KineticError::InvalidOp(format!(
            "refusing ignored overlay directly inside primary worktree `{}`",
            ws_root.display()
        )));
    }

    let mut bound = Vec::with_capacity(validated.len());
    for rel in validated {
        let segs: Vec<&str> = rel.split('/').collect();
        let mut src_cur = source_work_tree.to_path_buf();
        let mut missing_in_source = false;
        let mut saw_symlink = false;
        for (idx, seg) in segs.iter().enumerate() {
            src_cur.push(seg);
            match fs::symlink_metadata(&src_cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        saw_symlink = true;
                        // Allow a symlinked directory source (e.g. `node_modules -> ../store/node_modules`)
                        // as long as the resolved target is an existing directory distinct from worktree root.
                        let Ok(resolved) = fs::canonicalize(&src_cur) else {
                            missing_in_source = true;
                            break;
                        };
                        if !resolved.is_dir() {
                            return Err(KineticError::InvalidOp(format!(
                                "ignored overlay source `{}` must resolve to a directory",
                                src_cur.display()
                            )));
                        }
                        if idx + 1 == segs.len() {
                            break;
                        }
                    } else if !meta.file_type().is_dir() {
                        return Err(KineticError::InvalidOp(format!(
                            "ignored overlay source `{}` must be a real directory inside `{}`",
                            src_cur.display(),
                            source_work_tree.display()
                        )));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    missing_in_source = true;
                    break;
                }
                Err(err) => return Err(err.into()),
            }
        }
        if missing_in_source {
            continue;
        }
        let canon_src_target = fs::canonicalize(&src_cur)?;
        if canon_src_target == canon_src_root
            || (!saw_symlink && !canon_src_target.starts_with(&canon_src_root))
        {
            return Err(KineticError::InvalidOp(format!(
                "ignored overlay source `{}` escaped worktree root `{}`",
                canon_src_target.display(),
                canon_src_root.display()
            )));
        }

        let (parent_segs, leaf) = segs.split_at(segs.len() - 1);
        let leaf = leaf[0];
        ensure_no_symlink_in_ancestors(ws_root, parent_segs)?;
        let ws_parent = parent_segs
            .iter()
            .fold(ws_root.to_path_buf(), |p, s| p.join(s));
        let canon_ws_parent = fs::canonicalize(&ws_parent)?;
        if !canon_ws_parent.starts_with(&canon_ws_root) {
            return Err(KineticError::InvalidOp(format!(
                "workspace overlay parent `{}` escaped workspace root `{}`",
                canon_ws_parent.display(),
                canon_ws_root.display()
            )));
        }

        let ws_target = ws_parent.join(leaf);
        if let Ok(meta) = fs::symlink_metadata(&ws_target) {
            if meta.file_type().is_symlink() {
                // Already linked (for example an earlier `--share-cache` or fork-time overlay).
                continue;
            }
            if meta.file_type().is_dir() {
                if fs::read_dir(&ws_target)?.next().is_some() {
                    return Err(KineticError::InvalidOp(format!(
                        "cannot overlay ignored directory over non-empty workspace path `{}`",
                        ws_target.display()
                    )));
                }
                fs::remove_dir(&ws_target)?;
            } else {
                return Err(KineticError::InvalidOp(format!(
                    "cannot overlay ignored directory over existing non-directory `{}`",
                    ws_target.display()
                )));
            }
        }

        let link_target = relative_path_from(&canon_ws_parent, &canon_src_target)
            .unwrap_or_else(|| canon_src_target.clone());
        let allowed_root = if saw_symlink {
            &canon_src_target
        } else {
            &canon_src_root
        };
        create_dir_symlink_checked(&link_target, &canon_src_target, &ws_target, allowed_root)?;
        bound.push(rel);
    }

    Ok(bound)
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

    #[test]
    fn register_and_unregister_worktree_workspace_syncs_record_and_journal() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"wt\n"),
            )
            .unwrap();
        let mut flat = BTreeMap::new();
        flat.insert("wt.txt".into(), (TreeMode::File, blob));
        let tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &flat).unwrap();
        let sig = Signature {
            name: "Dev".into(),
            email: "dev@example.invalid".into(),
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
                        message: "wt commit\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();

        let wt_dir = TempDir::new().unwrap();
        let rec = register_worktree_workspace(
            &repo,
            &kstore,
            "wt-alpha",
            wt_dir.path(),
            &commit_oid,
            "dev",
        )
        .unwrap();
        assert_eq!(rec.tier, WorkspaceTier::Physical);
        assert_eq!(rec.current_commit_oid, commit_oid.to_hex());

        let loaded = load_workspace_record(repo.common_dir(), "wt-alpha").unwrap();
        assert_eq!(loaded.tier, WorkspaceTier::Physical);
        let (_, view) = kstore.journal().current_view().unwrap();
        assert_eq!(
            view.workspaces
                .get("wt-alpha")
                .map(|w| w.commit_oid.as_str()),
            Some(commit_oid.to_hex().as_str())
        );

        save_workspace_share_cache(
            repo.common_dir(),
            "wt-alpha",
            &["target".into()],
            &repo.common_dir().join("arks/cache/test"),
        )
        .unwrap();
        assert!(
            load_workspace_share_cache(repo.common_dir(), "wt-alpha")
                .unwrap()
                .is_some()
        );
        // `verify_integrity` must ignore `.share-cache` inside `workspaces/`.
        assert!(kstore.verify_integrity().unwrap().ok);

        unregister_worktree_workspace(&repo, &kstore, "wt-alpha", "dev").unwrap();
        assert!(load_workspace_record(repo.common_dir(), "wt-alpha").is_err());
        assert!(
            load_workspace_share_cache(repo.common_dir(), "wt-alpha")
                .unwrap()
                .is_none()
        );
        let (_, view_after) = kstore.journal().current_view().unwrap();
        assert!(!view_after.workspaces.contains_key("wt-alpha"));
    }

    #[test]
    fn share_cache_rejects_traversal_and_symlink_escapes_and_binds_clean_dirs() {
        let repo_dir = TempDir::new().unwrap();
        let repo = init_repo(repo_dir.path());
        let ws_dir = TempDir::new().unwrap();

        // 1. Reject traversal, absolute, drive prefix, `.git`, and control chars.
        for bad in [
            "",
            "../outside",
            "a/../b",
            "/abs/target",
            r"a\b",
            "C:/target",
            ".git",
            "sub/.git",
            ".arks",
            "bad\0null",
        ] {
            assert!(
                validate_share_cache_rel_path(bad).is_err(),
                "expected share-cache path validation failure for `{bad:?}`"
            );
            assert!(
                bind_shared_cache(
                    repo.common_dir(),
                    Some(repo_dir.path()),
                    ws_dir.path(),
                    &[bad.to_string()],
                )
                .is_err(),
                "expected bind_shared_cache rejection for `{bad:?}`"
            );
        }

        // 2. Reject pre-existing symlink escape inside `ws_root`.
        let outside_dir = TempDir::new().unwrap();
        let escape_path = ws_dir.path().join("escape_target");
        #[cfg(unix)]
        let made_escape = std::os::unix::fs::symlink(outside_dir.path(), &escape_path).is_ok();
        #[cfg(windows)]
        let made_escape =
            std::os::windows::fs::symlink_dir(outside_dir.path(), &escape_path).is_ok();
        if made_escape {
            let err = bind_shared_cache(
                repo.common_dir(),
                Some(repo_dir.path()),
                ws_dir.path(),
                &["escape_target".into()],
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("symlink"),
                "unexpected error for symlink escape: {err}"
            );
        }

        // 3. Reject binding over a non-empty workspace directory.
        let nonempty = ws_dir.path().join("tracked_dir");
        fs::create_dir_all(&nonempty).unwrap();
        fs::write(nonempty.join("file.txt"), b"keep").unwrap();
        assert!(
            bind_shared_cache(
                repo.common_dir(),
                Some(repo_dir.path()),
                ws_dir.path(),
                &["tracked_dir".into()],
            )
            .is_err()
        );

        // 4. Clean binding succeeds (or cleanly reports Windows privilege 1314 when unprivileged).
        let res = bind_shared_cache(
            repo.common_dir(),
            Some(repo_dir.path()),
            ws_dir.path(),
            &default_share_cache_dirs(),
        );
        match res {
            Ok(bound) => {
                assert_eq!(bound, vec!["target", ".cargo", "node_modules"]);
                let cache_root = shared_cache_root_for_repo(repo.common_dir()).unwrap();
                let canon_cache_root = fs::canonicalize(&cache_root).unwrap();
                for rel in &bound {
                    let link = ws_dir.path().join(rel);
                    assert!(
                        fs::symlink_metadata(&link)
                            .unwrap()
                            .file_type()
                            .is_symlink()
                    );
                    let target = fs::canonicalize(&link).unwrap();
                    assert!(target.starts_with(&canon_cache_root));
                }
            }
            Err(KineticError::Io(msg)) if cfg!(windows) && msg.contains("1314") => {
                // Windows without Developer Mode / symlink privilege: fail-closed cleanly.
            }
            Err(other) => panic!("unexpected bind_shared_cache error: {other}"),
        }

        // 5. Sparse profile conflict filtering for defaults.
        let prof = SparseProfile {
            name: "rust".into(),
            extends: vec![],
            include: vec!["target/**".into(), "src/**".into()],
            exclude: vec![],
        };
        let effective = ShareCacheConfig::default_enabled()
            .effective_paths(Some(&prof))
            .unwrap();
        assert_eq!(effective, vec![".cargo", "node_modules"]);
    }
}
