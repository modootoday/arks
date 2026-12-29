//! `K-Scale` Tier 1A: Headless In-Memory Agent Workspaces (`0 bytes` working-tree disk,
//! `<5ms` spawn even on 50,000+ file repositories).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §6.1.
//!
//! Architecture:
//! - Never flattens or checks out unchanged subtrees of the base commit!
//! - Reads blobs lazily by traversing only the single path from root tree to leaf (`O(depth)`).
//! - Holds edits in a compact in-memory overlay (`BTreeMap<String, OverlayEdit>`).
//! - Commits back to `arks-store` via structural sharing: untouched Git subtrees keep
//!   their exact existing tree OIDs (`O(dirty_files * depth)`), writing zero working-tree
//!   files to disk.

use crate::atomic::now_ms;
use crate::envelope::{
    ChangeUid, KineticEnvelope, MutationCause, MutationEdge, ProvenanceHeader, Visibility,
};
use crate::error::KineticError;
use crate::journal::WorkspaceView;
use crate::store::{KineticCommitSpec, KineticStore};
use arks_hash::ObjectFormat;
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A pending mutation inside an `InMemoryWorkspace` overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlayEdit {
    Put { mode: String, bytes: Vec<u8> },
    Delete,
}

/// Summary of a single path difference between base tree and in-memory overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayDiffEntry {
    pub path: String,
    pub status: String,
    pub bytes: usize,
}

/// Zero-disk headless in-memory workspace over an immutable base commit OID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InMemoryWorkspace {
    pub workspace_id: String,
    pub base_commit_oid: String,
    pub base_tree_oid: String,
    pub change_uid: String,
    pub overlay: BTreeMap<String, OverlayEdit>,
    /// Every edit of the overlay was written into the directory of the workspace too. Not in a
    /// record of 2.2.5 and before, where an edit can be in the overlay alone.
    #[serde(default)]
    pub on_disk: bool,
}

impl InMemoryWorkspace {
    /// Spawn a new Tier 1A in-memory workspace rooted at `base_commit_oid` in `O(1)` time
    /// (`0` working-tree files written to disk; `0` subtree scans!).
    pub fn spawn(
        repo: &Repository,
        workspace_id: impl Into<String>,
        base_commit_oid: Oid,
    ) -> Result<Self, KineticError> {
        let raw = repo.get_object(&base_commit_oid)?;
        if raw.kind != ObjectKind::Commit {
            return Err(KineticError::InvalidFormat(format!(
                "expected commit for workspace base {}, got {:?}",
                base_commit_oid.to_hex(),
                raw.kind
            )));
        }
        let commit = Commit::decode(&raw.payload)?;
        Ok(Self {
            workspace_id: workspace_id.into(),
            base_commit_oid: base_commit_oid.to_hex(),
            base_tree_oid: commit.tree.to_hex(),
            change_uid: ChangeUid::generate().to_base32(),
            overlay: BTreeMap::new(),
            on_disk: false,
        })
    }

    /// Normalize a repository-relative path (rejecting absolute paths and traversal segments).
    pub fn normalize_path(path: &str) -> Result<String, KineticError> {
        if path.contains('\0') {
            return Err(KineticError::InvalidFormat(format!(
                "forbidden NUL byte in workspace path `{path}`"
            )));
        }
        if path.starts_with('/')
            || path.starts_with('\\')
            || (path.len() >= 2
                && path.as_bytes()[0].is_ascii_alphabetic()
                && path.as_bytes()[1] == b':')
        {
            return Err(KineticError::InvalidFormat(format!(
                "absolute workspace path rejected `{path}`"
            )));
        }
        let clean = path.replace('\\', "/");
        let mut parts = Vec::new();
        for seg in clean.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            let trimmed = seg.trim_end_matches(['.', ' ']);
            if seg == ".."
                || seg.contains('\0')
                || (parts.is_empty() && seg.contains(':'))
                || trimmed.eq_ignore_ascii_case(".git")
                || trimmed.eq_ignore_ascii_case("git~1")
            {
                return Err(KineticError::InvalidFormat(format!(
                    "forbidden workspace path `{path}`"
                )));
            }
            parts.push(seg);
        }
        if parts.is_empty() {
            return Err(KineticError::InvalidFormat("empty workspace path".into()));
        }
        Ok(parts.join("/"))
    }

    /// Read a file lazily: checks overlay first, then walks ONLY the single path chain
    /// in `base_tree_oid` (`O(depth)`, never scanning sibling subtrees).
    pub fn read_file(
        &self,
        repo: &Repository,
        path: &str,
    ) -> Result<Option<Vec<u8>>, KineticError> {
        let norm = Self::normalize_path(path)?;
        if let Some(edit) = self.overlay.get(&norm) {
            return Ok(match edit {
                OverlayEdit::Put { bytes, .. } => Some(bytes.clone()),
                OverlayEdit::Delete => None,
            });
        }
        let oid_kind = match repo.object_format() {
            ObjectFormat::Sha1 => OidKind::Sha1,
            ObjectFormat::Sha256 => OidKind::Sha256,
        };
        let tree_oid = Oid::from_hex(&self.base_tree_oid)?;
        let Some((mode, blob_oid)) = lookup_tree_path(repo, oid_kind, tree_oid, &norm)? else {
            return Ok(None);
        };
        if mode.is_tree() || mode == TreeMode::Gitlink {
            return Ok(None);
        }
        Ok(Some(repo.get_object(&blob_oid)?.payload))
    }

    /// Write or overwrite a file strictly in RAM (zero disk writes).
    pub fn write_file(
        &mut self,
        path: &str,
        bytes: Vec<u8>,
        mode: TreeMode,
    ) -> Result<(), KineticError> {
        let norm = Self::normalize_path(path)?;
        self.overlay.insert(
            norm,
            OverlayEdit::Put {
                mode: mode.as_str().to_string(),
                bytes,
            },
        );
        Ok(())
    }

    /// Mark a file deleted strictly in RAM.
    pub fn delete_file(&mut self, path: &str) -> Result<(), KineticError> {
        let norm = Self::normalize_path(path)?;
        self.overlay.insert(norm, OverlayEdit::Delete);
        Ok(())
    }

    /// Return all modified/deleted paths in the overlay.
    pub fn diff_entries(&self) -> Vec<OverlayDiffEntry> {
        self.overlay
            .iter()
            .map(|(path, edit)| match edit {
                OverlayEdit::Put { bytes, .. } => OverlayDiffEntry {
                    path: path.clone(),
                    status: "M".into(),
                    bytes: bytes.len(),
                },
                OverlayEdit::Delete => OverlayDiffEntry {
                    path: path.clone(),
                    status: "D".into(),
                    bytes: 0,
                },
            })
            .collect()
    }

    /// Materialize ONLY the mutated subtrees via structural sharing into `repo`'s Git ODB
    /// (`O(dirty_files * depth)`) without touching any unchanged subtree or working-tree disk,
    /// then create a Kinetic commit and record the workspace update in `K-Journal`.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_to_store(
        &mut self,
        repo: &mut Repository,
        kstore: &KineticStore,
        author: Signature,
        actor: &str,
        message: String,
        provenance: Option<ProvenanceHeader>,
    ) -> Result<(Oid, KineticEnvelope), KineticError> {
        let format = repo.object_format();
        let oid_kind = match format {
            ObjectFormat::Sha1 => OidKind::Sha1,
            ObjectFormat::Sha256 => OidKind::Sha256,
        };
        let base_tree = Oid::from_hex(&self.base_tree_oid)?;
        let base_commit = Oid::from_hex(&self.base_commit_oid)?;

        let new_tree_oid = apply_overlay_to_tree(repo, format, oid_kind, base_tree, &self.overlay)?;
        let uid =
            ChangeUid::parse_base32(&self.change_uid).unwrap_or_else(|_| ChangeUid::generate());

        let (new_oid, env) = kstore.create_kinetic_commit(
            repo,
            KineticCommitSpec {
                tree_oid: new_tree_oid,
                parents: vec![base_commit],
                author: author.clone(),
                committer: author,
                message,
                change_uid: uid,
                predecessors: vec![MutationEdge {
                    old_commit_oid: self.base_commit_oid.clone(),
                    cause: MutationCause::Create,
                    timestamp_ms: now_ms(),
                    actor: actor.to_string(),
                }],
                conflict_manifest: None,
                provenance,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )?;
        kstore.pin_gc_keep_ref(repo, &new_oid)?;

        // Lock-free K-Journal commit for this workspace!
        let (heads, mut view) = kstore.journal().current_view()?;
        let uid_str = env.change_uid.to_base32();
        view.workspaces.insert(
            self.workspace_id.clone(),
            WorkspaceView {
                workspace_id: self.workspace_id.clone(),
                commit_oid: new_oid.to_hex(),
                change_uid: Some(uid_str.clone()),
            },
        );
        view.record_change_commit(&uid_str, &new_oid.to_hex(), None);
        kstore.journal().commit_op(
            heads,
            &view,
            actor,
            &self.workspace_id,
            vec!["arks".into(), "ws".into(), "commit".into()],
            format!("in-memory workspace `{}` commit", self.workspace_id),
        )?;

        self.base_commit_oid = new_oid.to_hex();
        self.base_tree_oid = new_tree_oid.to_hex();
        self.change_uid = ChangeUid::generate().to_base32();
        self.overlay.clear();

        Ok((new_oid, env))
    }
}

/// Walk a single path `a/b/c.rs` inside `root_tree` in `O(depth)` without touching siblings.
pub fn lookup_tree_path(
    repo: &Repository,
    oid_kind: OidKind,
    root_tree: Oid,
    rel_path: &str,
) -> Result<Option<(TreeMode, Oid)>, KineticError> {
    let segs: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return Ok(None);
    }
    let mut cur_tree = root_tree;
    for (idx, seg) in segs.iter().enumerate() {
        let raw = repo.get_object(&cur_tree)?;
        if raw.kind != ObjectKind::Tree {
            return Ok(None);
        }
        let tree = Tree::decode(&raw.payload, oid_kind)?;
        let Some(entry) = tree.entries.into_iter().find(|e| e.name == *seg) else {
            return Ok(None);
        };
        if idx + 1 == segs.len() {
            return Ok(Some((entry.mode, entry.oid)));
        }
        if !entry.mode.is_tree() {
            return Ok(None);
        }
        cur_tree = entry.oid;
    }
    Ok(None)
}

#[derive(Default)]
struct OverlayDir {
    files: BTreeMap<String, OverlayEdit>,
    dirs: BTreeMap<String, OverlayDir>,
}

impl OverlayDir {
    fn insert(&mut self, parts: &[&str], edit: OverlayEdit) {
        if let Some((first, rest)) = parts.split_first() {
            if rest.is_empty() {
                self.files.insert((*first).to_string(), edit);
            } else {
                self.dirs
                    .entry((*first).to_string())
                    .or_default()
                    .insert(rest, edit);
            }
        }
    }
}

/// Apply `overlay` onto `base_tree` via structural sharing: untouched subtrees are
/// NEVER decoded and retain their exact existing Git Tree OID!
pub fn apply_overlay_to_tree(
    repo: &mut Repository,
    format: ObjectFormat,
    oid_kind: OidKind,
    base_tree: Oid,
    overlay: &BTreeMap<String, OverlayEdit>,
) -> Result<Oid, KineticError> {
    if overlay.is_empty() {
        return Ok(base_tree);
    }
    let mut root_overlay = OverlayDir::default();
    for (path, edit) in overlay {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if !parts.is_empty() {
            root_overlay.insert(&parts, edit.clone());
        }
    }
    patch_tree_rec(repo, format, oid_kind, Some(base_tree), &root_overlay)
}

fn patch_tree_rec(
    repo: &mut Repository,
    format: ObjectFormat,
    oid_kind: OidKind,
    base_tree: Option<Oid>,
    delta: &OverlayDir,
) -> Result<Oid, KineticError> {
    let mut entries_map: BTreeMap<String, (TreeMode, Oid)> = match base_tree {
        Some(toid) => {
            let raw = repo.get_object(&toid)?;
            if raw.kind == ObjectKind::Tree {
                Tree::decode(&raw.payload, oid_kind)?
                    .entries
                    .into_iter()
                    .map(|e| (e.name, (e.mode, e.oid)))
                    .collect()
            } else {
                BTreeMap::new()
            }
        }
        None => BTreeMap::new(),
    };

    for (name, edit) in &delta.files {
        match edit {
            OverlayEdit::Put { mode, bytes } => {
                let parsed_mode = TreeMode::parse(mode).unwrap_or(TreeMode::File);
                let blob_oid = repo
                    .store_mut()
                    .put(format, &RawObject::new(ObjectKind::Blob, bytes.as_slice()))?;
                entries_map.insert(name.clone(), (parsed_mode, blob_oid));
            }
            OverlayEdit::Delete => {
                entries_map.remove(name);
            }
        }
    }

    for (sub_name, sub_delta) in &delta.dirs {
        let existing_sub = entries_map
            .get(sub_name)
            .and_then(|(m, oid)| if m.is_tree() { Some(*oid) } else { None });
        let new_sub_oid = patch_tree_rec(repo, format, oid_kind, existing_sub, sub_delta)?;
        let sub_raw = repo.get_object(&new_sub_oid)?;
        let sub_tree = Tree::decode(&sub_raw.payload, oid_kind)?;
        if sub_tree.entries.is_empty() {
            if entries_map
                .get(sub_name)
                .is_some_and(|(mode, _)| mode.is_tree())
            {
                entries_map.remove(sub_name);
            }
        } else {
            entries_map.insert(sub_name.clone(), (TreeMode::Tree, new_sub_oid));
        }
    }

    let entries: Vec<TreeEntry> = entries_map
        .into_iter()
        .map(|(name, (mode, oid))| TreeEntry { mode, name, oid })
        .collect();
    let payload = Tree::new(entries)?.encode()?;
    let oid = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Tree, payload))?;
    Ok(oid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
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
    fn in_memory_workspace_skips_gitlink_without_reading_missing_submodule_object() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());

        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"ok\n"),
            )
            .unwrap();
        let sub_oid = Oid::from_hex("8888888888888888888888888888888888888888").unwrap();
        let tree_payload = Tree::new(vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "readme.md".into(),
                oid: blob,
            },
            TreeEntry {
                mode: TreeMode::Gitlink,
                name: "sub".into(),
                oid: sub_oid,
            },
        ])
        .unwrap()
        .encode()
        .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree_payload),
            )
            .unwrap();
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
                        tree: tree_oid,
                        parents: vec![],
                        author: sig.clone(),
                        committer: sig,
                        gpgsig: None,
                        message: "with gitlink\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();

        let ws = InMemoryWorkspace::spawn(&repo, "agent-1", commit_oid).unwrap();
        assert_eq!(
            ws.read_file(&repo, "readme.md").unwrap(),
            Some(b"ok\n".to_vec())
        );
        // Must return Ok(None) without calling repo.get_object on missing submodule OID.
        assert_eq!(ws.read_file(&repo, "sub").unwrap(), None);
    }

    #[test]
    fn normalize_path_rejects_dotgit_and_traversal_variants() {
        for bad in [
            ".git/HEAD",
            ".GIT/HEAD",
            "sub/.GiT/config",
            ".git./config",
            ".git /config",
            "git~1/hooks",
            "GIT~1/config",
            "../escape",
            "a/../b",
            "C:secret.txt",
        ] {
            let err = InMemoryWorkspace::normalize_path(bad).unwrap_err();
            assert!(
                matches!(err, KineticError::InvalidFormat(_)),
                "expected InvalidFormat for `{bad}`, got {err:?}"
            );
        }
        assert_eq!(
            InMemoryWorkspace::normalize_path("src/.github/workflows/ci.yml").unwrap(),
            "src/.github/workflows/ci.yml"
        );
    }
}
