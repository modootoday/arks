//! `K-Store`: Dual-Plane Repository Controller unifying the Canonical Git Plane
//! (`.git/objects`, `.git/refs`, `.git/index`) with the Kinetic Sidecar Plane
//! (`.git/arks/kinetic/`).
//!
//! Spec: `.spec/sot/arks-repository-layout-and-history-preservation.sot.md` §1 & §3,
//! `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3–§5.

use crate::atomic::{
    clean_orphan_tmp_files, now_ms, read_file_if_exists_retrying, remove_file_if_exists,
    sha256_hex, write_content_addressed_sharded,
};
use crate::attest::VerificationAttestation;
use crate::conflict::{
    AlgebraicMergeOutcome, ConflictExpr, ConflictManifest, SameChangePolicy, merge_trees_algebraic,
};
use crate::cow_ws::WorkspaceRecord;
use crate::dag::KineticDag;
use crate::dirstate_v2::DirstateV2;
use crate::envelope::{
    ChangeUid, KineticEnvelope, MutationCause, MutationEdge, ProvenanceHeader, Visibility,
    extract_change_id_trailer, upsert_change_id_trailer,
};
use crate::error::KineticError;
use crate::format::{
    KINETIC_FORMAT_DISABLED_MARKER, KINETIC_FORMAT_MARKER, attestations_dir, conflicts_dir,
    dag_dir, ensure_kinetic_layout, format_path, is_kinetic_enabled, is_two_hex_dir_name,
    kinetic_root, list_object_files, meta_dir, resolve_object_path, workspaces_dir,
};
use crate::journal::{GcJournalReport, Operation, OperationJournal, RefState, WorkspaceView};
use crate::resolvers::ResolverRegistry;
use arks_object::{Commit, ObjectKind, RawObject, Signature};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

/// Prefix for hidden GC keep-refs protecting conflict-input trees/commits.
pub const KEEP_REF_PREFIX: &str = "refs/arks/keep/";

const GC_PIN_AUTHOR_NAME: &str = "arks-gc-pin";
const GC_PIN_AUTHOR_EMAIL: &str = "gc@example.invalid";
const GC_PIN_MESSAGE_PREFIX: &str = "arks-kinetic-gc-pin: tree ";

/// Input options when writing a Kinetic commit onto the Dual-Plane repository.
#[derive(Debug, Clone)]
pub struct KineticCommitSpec {
    pub tree_oid: Oid,
    pub parents: Vec<Oid>,
    pub author: Signature,
    pub committer: Signature,
    pub message: String,
    pub change_uid: ChangeUid,
    pub predecessors: Vec<MutationEdge>,
    pub conflict_manifest: Option<ConflictManifest>,
    pub provenance: Option<ProvenanceHeader>,
    pub visibility: Visibility,
    /// When `true`, emit portable `Arks-Change-Id: <uid>` standard Git trailer (OD-2).
    pub emit_change_id_trailer: bool,
}

/// Summary returned when external `git` mutations are reconciled into `K-Journal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalReconcileReport {
    pub imported: bool,
    pub changed_refs: Vec<String>,
    pub operation: Option<Operation>,
}

/// Single corruption or structural integrity finding reported by [`KineticStore::verify_integrity`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrityFinding {
    pub subsystem: String,
    pub path: String,
    pub message: String,
}

/// Full sidecar integrity audit report returned by [`KineticStore::verify_integrity`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreIntegrityReport {
    pub ok: bool,
    pub findings: Vec<IntegrityFinding>,
    pub orphan_tmp_files: Vec<String>,
    pub checked_meta: usize,
    pub checked_conflicts: usize,
    pub checked_attestations: usize,
    pub checked_workspaces: usize,
    pub checked_ops: usize,
    pub checked_views: usize,
    pub checked_heads: usize,
}

/// Dual-plane controller rooted at `$GIT_COMMON_DIR/arks/kinetic/`.
#[derive(Debug, Clone)]
pub struct KineticStore {
    common_dir: PathBuf,
    journal: OperationJournal,
}

impl KineticStore {
    /// Open or initialize the Kinetic Sidecar Plane for `common_dir`.
    pub fn open(common_dir: impl AsRef<Path>) -> Result<Self, KineticError> {
        let common_dir = common_dir.as_ref().to_path_buf();
        ensure_kinetic_layout(&common_dir)?;
        let journal = OperationJournal::from_verified_layout(common_dir.clone());
        Ok(Self {
            common_dir,
            journal,
        })
    }

    /// Open an existing Kinetic Sidecar Plane strictly read-only.
    ///
    /// Returns `Ok(None)` without writing or creating any directory on disk when
    /// Kinetic Mode is disabled or uninitialized.
    pub fn open_readonly(common_dir: impl AsRef<Path>) -> Result<Option<Self>, KineticError> {
        let common_dir = common_dir.as_ref().to_path_buf();
        if !is_kinetic_enabled(&common_dir) {
            return Ok(None);
        }
        let journal = OperationJournal::open_readonly(&common_dir)?;
        Ok(Some(Self {
            common_dir,
            journal,
        }))
    }

    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    pub fn journal(&self) -> &OperationJournal {
        &self.journal
    }

    /// Persist a `KineticEnvelope` keyed by its Git commit OID hex in 2-hex sharded `meta/`.
    pub fn put_envelope(&self, envelope: &KineticEnvelope) -> Result<(), KineticError> {
        let parsed = Oid::from_hex(&envelope.commit_oid).map_err(|err| {
            KineticError::InvalidFormat(format!(
                "invalid kinetic envelope commit_oid `{}`: {err}",
                envelope.commit_oid
            ))
        })?;
        if parsed.to_hex() != envelope.commit_oid {
            return Err(KineticError::InvalidFormat(format!(
                "kinetic envelope commit_oid `{}` must be canonical lowercase hex",
                envelope.commit_oid
            )));
        }
        let bytes = serde_json::to_vec(envelope)?;
        let mdir = meta_dir(&self.common_dir);
        let written = write_content_addressed_sharded(&mdir, &envelope.commit_oid, "json", &bytes)?;
        let legacy_flat = mdir.join(format!("{}.json", envelope.commit_oid));
        if legacy_flat != written && legacy_flat.is_file() {
            let _ = remove_file_if_exists(&legacy_flat);
        }
        Ok(())
    }

    /// Load an explicit `KineticEnvelope` if present in `meta/` (probing sharded path first,
    /// then legacy flat fallback), verifying its `commit_oid` fail-closed.
    pub fn get_envelope(&self, commit_oid: &Oid) -> Result<Option<KineticEnvelope>, KineticError> {
        let expected_hex = commit_oid.to_hex();
        let Some(path) = resolve_object_path(&meta_dir(&self.common_dir), &expected_hex, "json")
        else {
            return Ok(None);
        };
        let Some(bytes) = read_file_if_exists_retrying(&path)? else {
            return Ok(None);
        };
        let env: KineticEnvelope = serde_json::from_slice(&bytes)?;
        if env.commit_oid != expected_hex {
            return Err(KineticError::InvalidFormat(format!(
                "corrupt kinetic envelope {}: commit_oid mismatch (expected `{expected_hex}`, found `{}`)",
                path.display(),
                env.commit_oid
            )));
        }
        Ok(Some(env))
    }

    /// Return `true` only when `oid` has an explicit persisted `meta/` envelope
    /// marked `Visibility::Draft`.
    pub fn is_explicit_draft(&self, oid: &Oid) -> bool {
        self.get_envelope(oid)
            .ok()
            .flatten()
            .is_some_and(|e| e.visibility == Visibility::Draft)
    }

    /// Load `KineticEnvelope` from `meta/`, or reconstruct from portable
    /// `refs/notes/arks/meta` notes before falling back to an `Arks-Change-Id`
    /// commit trailer or a deterministic synthetic `ChangeUid`.
    pub fn get_or_synth_envelope(
        &self,
        repo: &Repository,
        commit_oid: &Oid,
    ) -> Result<KineticEnvelope, KineticError> {
        if let Some(env) = self.get_envelope(commit_oid)? {
            return Ok(env);
        }
        if let Some(note) = crate::notes_history::read_commit_history_note(repo, commit_oid) {
            let fallback_uid = || {
                repo.get_object(commit_oid)
                    .ok()
                    .filter(|raw| raw.kind == ObjectKind::Commit)
                    .and_then(|raw| Commit::decode(&raw.payload).ok())
                    .and_then(|commit| extract_change_id_trailer(&commit.message))
                    .unwrap_or_else(|| ChangeUid::synthetic_for_commit(commit_oid))
            };
            return Ok(crate::notes_history::envelope_from_history_note(
                commit_oid,
                &note,
                fallback_uid,
            ));
        }
        let raw = repo.get_object(commit_oid)?;
        let uid = if raw.kind == ObjectKind::Commit {
            let commit = Commit::decode(&raw.payload)?;
            extract_change_id_trailer(&commit.message)
                .unwrap_or_else(|| ChangeUid::synthetic_for_commit(commit_oid))
        } else {
            ChangeUid::synthetic_for_commit(commit_oid)
        };
        Ok(KineticEnvelope::new_draft(commit_oid, uid))
    }

    /// Alias for [`Self::get_or_synth_envelope`]: load from `meta/`, then
    /// `refs/notes/arks/meta`, then commit trailer, then synthetic hash.
    pub fn load_or_synthesize_envelope(
        &self,
        repo: &Repository,
        commit_oid: &Oid,
    ) -> Result<KineticEnvelope, KineticError> {
        self.get_or_synth_envelope(repo, commit_oid)
    }

    /// Persist a `ConflictManifest` by content-addressed SHA-256 ID in 2-hex sharded `conflicts/`.
    pub fn put_conflict_manifest(
        &self,
        manifest: &ConflictManifest,
    ) -> Result<String, KineticError> {
        let bytes = serde_json::to_vec(manifest)?;
        let id = sha256_hex(&bytes);
        write_content_addressed_sharded(&conflicts_dir(&self.common_dir), &id, "json", &bytes)?;
        Ok(id)
    }

    /// Load a `ConflictManifest` by SHA-256 ID (probing sharded path first, then legacy flat
    /// fallback), verifying its content digest fail-closed.
    pub fn get_conflict_manifest(&self, id: &str) -> Result<ConflictManifest, KineticError> {
        let safe_id = validate_safe_id(id, "conflict manifest")?;
        let Some(path) = resolve_object_path(&conflicts_dir(&self.common_dir), &safe_id, "json")
        else {
            return Err(KineticError::NotFound(format!(
                "conflict manifest `{safe_id}`"
            )));
        };
        let Some(bytes) = read_file_if_exists_retrying(&path)? else {
            return Err(KineticError::NotFound(format!(
                "conflict manifest `{safe_id}`"
            )));
        };
        let actual = sha256_hex(&bytes);
        if actual != safe_id {
            return Err(KineticError::InvalidFormat(format!(
                "corrupt conflict manifest {}: sha256 digest mismatch (expected `{safe_id}`, got `{actual}`)",
                path.display()
            )));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Return the algebraic root tree expression for `commit_oid` (either its lossless
    /// conflict expression from `conflicts/` or its clean Git tree OID).
    pub fn commit_tree_expr(
        &self,
        repo: &Repository,
        commit_oid: &Oid,
    ) -> Result<ConflictExpr<Option<Oid>>, KineticError> {
        if let Some(env) = self.get_envelope(commit_oid)? {
            if let Some(cid) = env.conflict_ref.as_deref() {
                let manifest = self.get_conflict_manifest(cid)?;
                let mut adds = Vec::with_capacity(manifest.root_tree_expr.adds.len());
                for opt in &manifest.root_tree_expr.adds {
                    adds.push(match opt {
                        Some(hex) => Some(Oid::from_hex(hex)?),
                        None => None,
                    });
                }
                let mut removes = Vec::with_capacity(manifest.root_tree_expr.removes.len());
                for opt in &manifest.root_tree_expr.removes {
                    removes.push(match opt {
                        Some(hex) => Some(Oid::from_hex(hex)?),
                        None => None,
                    });
                }
                return ConflictExpr::new(adds, removes);
            }
        }
        let raw = repo.get_object(commit_oid)?;
        let commit = Commit::decode(&raw.payload)?;
        Ok(ConflictExpr::resolved(Some(commit.tree)))
    }

    /// Write a hidden GC keep-ref (`refs/arks/keep/<oid>`) so `git gc` never
    /// prunes commits referenced by Kinetic conflict manifests or op-logs.
    pub fn pin_gc_keep_ref(&self, repo: &mut Repository, oid: &Oid) -> Result<(), KineticError> {
        let refname = format!("{KEEP_REF_PREFIX}{}", oid.to_hex());
        repo.refs_mut().update(&refname, oid, None)?;
        Ok(())
    }

    /// Wrap a raw `tree_oid` in a deterministic synthetic commit object and pin that commit
    /// at `refs/arks/keep/<pin_commit_oid>` so no Git ref ever points directly to a raw tree.
    pub fn pin_gc_tree(&self, repo: &mut Repository, tree_oid: &Oid) -> Result<Oid, KineticError> {
        let sig = Signature {
            name: GC_PIN_AUTHOR_NAME.to_string(),
            email: GC_PIN_AUTHOR_EMAIL.to_string(),
            timestamp: 0,
            timezone: "+0000".to_string(),
        };
        let commit = Commit {
            tree: *tree_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: format!("{GC_PIN_MESSAGE_PREFIX}{}\n", tree_oid.to_hex()),
        };
        let payload = commit.encode()?;
        let format = repo.object_format();
        let pin_commit_oid = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Commit, payload))?;
        self.pin_gc_keep_ref(repo, &pin_commit_oid)?;
        Ok(pin_commit_oid)
    }

    /// Delete all `refs/arks/keep/*` GC keep-refs and return the count deleted.
    pub fn unpin_all_keep_refs(&self, repo: &mut Repository) -> Result<usize, KineticError> {
        let keep_refs = repo.refs().list_refs(KEEP_REF_PREFIX)?;
        let mut deleted = 0usize;
        for (name, _) in keep_refs {
            repo.refs_mut().delete(&name, None)?;
            deleted += 1;
        }
        Ok(deleted)
    }

    /// Prune unreachable `meta/` envelopes, `conflicts/` manifests (not referenced by any surviving
    /// `meta/` envelope), and obsolete `refs/arks/keep/*` (keeping refs targeting live commits OR
    /// synthetic gc-pin commits whose tree is referenced by a surviving conflict manifest).
    ///
    /// Scans both 2-hex sharded buckets and legacy flat files.
    /// Returns `(pruned_meta, pruned_conflicts, pruned_keep_refs)`.
    pub fn prune_unreferenced_sidecars(
        &self,
        repo: &mut Repository,
        live_commit_oids: &BTreeSet<String>,
    ) -> Result<(usize, usize, usize), KineticError> {
        let mut pruned_meta = 0usize;
        let mut live_conflicts: BTreeSet<String> = BTreeSet::new();

        let mdir = meta_dir(&self.common_dir);
        if mdir.is_dir() {
            for (id, path) in list_object_files(&mdir, "json")? {
                if !live_commit_oids.contains(&id) {
                    remove_file_if_exists(&path)?;
                    let legacy_flat = mdir.join(format!("{id}.json"));
                    if legacy_flat != path && legacy_flat.is_file() {
                        remove_file_if_exists(&legacy_flat)?;
                    }
                    pruned_meta += 1;
                } else if let Ok(bytes) = fs::read(&path)
                    && let Ok(env) = serde_json::from_slice::<KineticEnvelope>(&bytes)
                    && let Some(cid) = env.conflict_ref
                {
                    live_conflicts.insert(cid);
                }
            }
        }

        let mut pruned_conflicts = 0usize;
        let mut live_conflict_trees: BTreeSet<String> = BTreeSet::new();
        let cdir = conflicts_dir(&self.common_dir);
        if cdir.is_dir() {
            for (id, path) in list_object_files(&cdir, "json")? {
                if !live_conflicts.contains(&id) {
                    remove_file_if_exists(&path)?;
                    let legacy_flat = cdir.join(format!("{id}.json"));
                    if legacy_flat != path && legacy_flat.is_file() {
                        remove_file_if_exists(&legacy_flat)?;
                    }
                    pruned_conflicts += 1;
                } else if let Ok(bytes) = fs::read(&path)
                    && let Ok(manifest) = serde_json::from_slice::<ConflictManifest>(&bytes)
                {
                    for hex in manifest
                        .root_tree_expr
                        .adds
                        .iter()
                        .chain(manifest.root_tree_expr.removes.iter())
                        .flatten()
                    {
                        live_conflict_trees.insert(hex.clone());
                    }
                }
            }
        }

        let mut pruned_keep_refs = 0usize;
        let keep_refs = repo.refs().list_refs(KEEP_REF_PREFIX)?;
        for (refname, target_oid) in keep_refs {
            let target_hex = target_oid.to_hex();
            if live_commit_oids.contains(&target_hex) {
                continue;
            }
            let keep_for_conflict_tree = if let Ok(raw) = repo.get_object(&target_oid) {
                match raw.kind {
                    ObjectKind::Commit => Commit::decode(&raw.payload).ok().is_some_and(|c| {
                        c.author.name == GC_PIN_AUTHOR_NAME
                            && c.message.starts_with(GC_PIN_MESSAGE_PREFIX)
                            && live_conflict_trees.contains(&c.tree.to_hex())
                    }),
                    ObjectKind::Tree => live_conflict_trees.contains(&target_hex),
                    _ => false,
                }
            } else {
                false
            };
            if !keep_for_conflict_tree {
                repo.refs_mut().delete(&refname, None)?;
                pruned_keep_refs += 1;
            }
        }

        Ok((pruned_meta, pruned_conflicts, pruned_keep_refs))
    }

    /// Run bounded journal compaction and prune all unreferenced Kinetic sidecars
    /// (`meta/*.json`, `conflicts/*.json`, and obsolete `refs/arks/keep/*`).
    pub fn gc_and_prune_all(
        &self,
        repo: &mut Repository,
        retain_count: usize,
    ) -> Result<(GcJournalReport, usize, usize, usize), KineticError> {
        let gc_report = self.journal.gc_journal(retain_count)?;
        let mut live = self.journal.collect_retained_commit_oids()?;

        if let Ok(head_oid) = repo.head_oid() {
            if let Some(peeled) = peel_to_commit_oid(repo, &head_oid) {
                live.insert(peeled.to_hex());
            } else {
                live.insert(head_oid.to_hex());
            }
        }
        for prefix in ["refs/heads/", "refs/tags/", "refs/remotes/"] {
            for (_, oid) in repo.refs().list_refs(prefix)? {
                if let Some(peeled) = peel_to_commit_oid(repo, &oid) {
                    live.insert(peeled.to_hex());
                }
            }
        }

        // Expand active commit parent ancestry so live branch history keeps its meta/conflicts
        // while abandoned predecessors/deleted branches are pruned.
        let mut queue: VecDeque<Oid> = live
            .iter()
            .filter_map(|hex| Oid::from_hex(hex).ok())
            .collect();
        while let Some(oid) = queue.pop_front() {
            if let Ok(raw) = repo.get_object(&oid) {
                if raw.kind == ObjectKind::Commit {
                    if let Ok(commit) = Commit::decode(&raw.payload) {
                        for parent in commit.parents {
                            let hex = parent.to_hex();
                            if live.insert(hex) {
                                queue.push_back(parent);
                            }
                        }
                    }
                }
            }
        }

        let (pruned_meta, pruned_conflicts, pruned_keep_refs) =
            self.prune_unreferenced_sidecars(repo, &live)?;
        Ok((gc_report, pruned_meta, pruned_conflicts, pruned_keep_refs))
    }

    /// Create a Canonical Git commit + matching `KineticEnvelope` (+ optional conflict manifest).
    pub fn create_kinetic_commit(
        &self,
        repo: &mut Repository,
        spec: KineticCommitSpec,
    ) -> Result<(Oid, KineticEnvelope), KineticError> {
        self.create_kinetic_commit_signed(repo, spec, None)
    }

    /// Create a Canonical Git commit (with optional `gpgsig` armor) + matching `KineticEnvelope`
    /// (+ optional conflict manifest pinned via deterministic synthetic GC-pin commits).
    pub fn create_kinetic_commit_signed(
        &self,
        repo: &mut Repository,
        spec: KineticCommitSpec,
        gpgsig: Option<String>,
    ) -> Result<(Oid, KineticEnvelope), KineticError> {
        let message = if spec.emit_change_id_trailer {
            upsert_change_id_trailer(&spec.message, spec.change_uid)
        } else {
            spec.message
        };

        let commit = Commit {
            tree: spec.tree_oid,
            parents: spec.parents,
            author: spec.author,
            committer: spec.committer,
            gpgsig,
            message,
        };
        let payload = commit.encode()?;
        let format = repo.object_format();
        let commit_oid = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Commit, payload))?;

        let conflict_ref = match spec.conflict_manifest {
            Some(manifest) if !manifest.is_empty() => {
                // Pin both the commit and every conflict-input tree (wrapped in a synthetic commit)
                // so `git gc --prune=now` can never collect algebraic base/side inputs before resolution.
                let cid = self.put_conflict_manifest(&manifest)?;
                self.pin_gc_keep_ref(repo, &commit_oid)?;
                for hex in manifest
                    .root_tree_expr
                    .adds
                    .iter()
                    .chain(manifest.root_tree_expr.removes.iter())
                    .flatten()
                {
                    let tree_oid = Oid::from_hex(hex)?;
                    self.pin_gc_tree(repo, &tree_oid)?;
                }
                Some(cid)
            }
            _ => None,
        };

        let envelope = KineticEnvelope {
            commit_oid: commit_oid.to_hex(),
            change_uid: spec.change_uid,
            predecessors: spec.predecessors,
            conflict_ref,
            provenance: spec.provenance,
            visibility: spec.visibility,
        };
        self.put_envelope(&envelope)?;
        Ok((commit_oid, envelope))
    }

    /// Non-modal algebraic rebase of `commit_oid` from `old_base_oid` onto `new_base_oid`.
    ///
    /// Computes `tree(new_base) + (tree(commit) - tree(old_base))` in the algebraic
    /// conflict lattice — ALWAYS succeeds even if any input or result has conflicts,
    /// cancels duplicate terms (`D + ((C + (B - A)) - C) == D + (B - A)`), preserves
    /// secondary parents on multi-parent merge commits, pins both old and new commits
    /// for GC safety, and preserves `ChangeUid` + lineage edge!
    #[allow(clippy::too_many_arguments)]
    pub fn rebase_commit_algebraic(
        &self,
        repo: &mut Repository,
        commit_oid: &Oid,
        old_base_oid: &Oid,
        new_base_oid: &Oid,
        actor: &str,
        cause: MutationCause,
        policy: SameChangePolicy,
        resolvers: &ResolverRegistry,
        emit_trailer: bool,
    ) -> Result<(Oid, KineticEnvelope, AlgebraicMergeOutcome), KineticError> {
        let orig_raw = repo.get_object(commit_oid)?;
        let orig_commit = Commit::decode(&orig_raw.payload)?;
        let orig_env = self.get_or_synth_envelope(repo, commit_oid)?;

        let old_base_expr = self.commit_tree_expr(repo, old_base_oid)?;
        let commit_expr = self.commit_tree_expr(repo, commit_oid)?;
        let new_base_expr = self.commit_tree_expr(repo, new_base_oid)?;

        let merged_expr = ConflictExpr::merge(&old_base_expr, &new_base_expr, &commit_expr);
        let format = repo.object_format();
        let outcome =
            merge_trees_algebraic(repo.store_mut(), format, &merged_expr, policy, resolvers)?;

        let new_parents = if orig_commit.parents.len() > 1 {
            let mut replaced = false;
            let mut parents: Vec<Oid> = orig_commit
                .parents
                .iter()
                .map(|&p| {
                    if !replaced && p == *old_base_oid {
                        replaced = true;
                        *new_base_oid
                    } else {
                        p
                    }
                })
                .collect();
            if !replaced {
                parents[0] = *new_base_oid;
            }
            let mut deduped = Vec::with_capacity(parents.len());
            for p in parents {
                if !deduped.contains(&p) {
                    deduped.push(p);
                }
            }
            deduped
        } else {
            vec![*new_base_oid]
        };

        let mut predecessors = orig_env.predecessors.clone();
        predecessors.push(MutationEdge {
            old_commit_oid: commit_oid.to_hex(),
            cause,
            timestamp_ms: now_ms(),
            actor: actor.to_string(),
        });

        let (new_oid, new_env) = self.create_kinetic_commit(
            repo,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: new_parents,
                author: orig_commit.author,
                committer: orig_commit.committer,
                message: orig_commit.message,
                change_uid: orig_env.change_uid,
                predecessors,
                conflict_manifest: outcome.conflict_manifest.clone(),
                provenance: orig_env.provenance,
                visibility: orig_env.visibility,
                emit_change_id_trailer: emit_trailer,
            },
        )?;
        self.pin_gc_keep_ref(repo, commit_oid)?;
        self.pin_gc_keep_ref(repo, &new_oid)?;
        Ok((new_oid, new_env, outcome))
    }

    /// Resolve a conflicted revision with a clean `resolved_tree_oid` and automatically
    /// propagate the resolution across a linear stack of `descendant_oids` via algebraic rebase.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_and_propagate(
        &self,
        repo: &mut Repository,
        conflicted_oid: &Oid,
        resolved_tree_oid: Oid,
        descendant_oids: &[Oid],
        actor: &str,
        policy: SameChangePolicy,
        resolvers: &ResolverRegistry,
        emit_trailer: bool,
    ) -> Result<Vec<(Oid, Oid, KineticEnvelope)>, KineticError> {
        let orig_raw = repo.get_object(conflicted_oid)?;
        let orig_commit = Commit::decode(&orig_raw.payload)?;
        let orig_env = self.get_or_synth_envelope(repo, conflicted_oid)?;

        let mut preds = orig_env.predecessors.clone();
        preds.push(MutationEdge {
            old_commit_oid: conflicted_oid.to_hex(),
            cause: MutationCause::Resolve,
            timestamp_ms: now_ms(),
            actor: actor.to_string(),
        });

        let (resolved_oid, resolved_env) = self.create_kinetic_commit(
            repo,
            KineticCommitSpec {
                tree_oid: resolved_tree_oid,
                parents: orig_commit.parents,
                author: orig_commit.author,
                committer: orig_commit.committer,
                message: orig_commit.message,
                change_uid: orig_env.change_uid,
                predecessors: preds,
                conflict_manifest: None,
                provenance: orig_env.provenance,
                visibility: orig_env.visibility,
                emit_change_id_trailer: emit_trailer,
            },
        )?;
        self.pin_gc_keep_ref(repo, conflicted_oid)?;
        self.pin_gc_keep_ref(repo, &resolved_oid)?;

        let mut rewritten = vec![(*conflicted_oid, resolved_oid, resolved_env)];
        let mut rewritten_map: std::collections::HashMap<Oid, Oid> =
            std::collections::HashMap::new();
        rewritten_map.insert(*conflicted_oid, resolved_oid);

        for &desc_oid in descendant_oids {
            let desc_commit = Commit::decode(&repo.get_object(&desc_oid)?.payload)?;
            let Some(&old_parent) = desc_commit
                .parents
                .iter()
                .find(|p| rewritten_map.contains_key(p))
            else {
                continue;
            };
            let Some(&new_parent) = rewritten_map.get(&old_parent) else {
                continue;
            };
            let (new_desc_oid, new_desc_env, _) = self.rebase_commit_algebraic(
                repo,
                &desc_oid,
                &old_parent,
                &new_parent,
                actor,
                MutationCause::Restack,
                policy,
                resolvers,
                emit_trailer,
            )?;
            rewritten_map.insert(desc_oid, new_desc_oid);
            rewritten.push((desc_oid, new_desc_oid, new_desc_env));
        }
        Ok(rewritten)
    }

    /// Fail-closed push safety fence: refuse pushing any commit carrying an unresolved
    /// algebraic conflict unless `allow_conflicts` is explicitly set.
    pub fn push_fence_check(
        &self,
        commit_oids: &[Oid],
        allow_conflicts: bool,
    ) -> Result<(), KineticError> {
        if allow_conflicts {
            return Ok(());
        }
        let mut conflicted = Vec::new();
        for oid in commit_oids {
            if let Some(env) = self.get_envelope(oid)? {
                if env.has_conflicts() {
                    let hex = oid.to_hex();
                    conflicted.push(hex[..12.min(hex.len())].to_string());
                }
            }
        }
        if !conflicted.is_empty() {
            return Err(KineticError::PushConflictFence {
                count: conflicted.len(),
                commits: conflicted.join(", "),
            });
        }
        Ok(())
    }

    /// Snapshot live Canonical Git Plane refs (`HEAD`, `refs/heads/*`, `refs/tags/*`,
    /// `refs/remotes/*`) and reconcile any external stock-`git` mutations into `K-Journal`.
    pub fn reconcile_external_git(
        &self,
        repo: &Repository,
        workspace_id: &str,
    ) -> Result<ExternalReconcileReport, KineticError> {
        let (heads, mut view) = self.journal.current_view()?;
        let live_refs = snapshot_git_refs(repo)?;
        let (live_head_ref, live_head_oid) = snapshot_git_head(repo);

        let mut changed_refs = Vec::new();
        let mut potentially_unreferenced: BTreeSet<String> = BTreeSet::new();
        let mut all_names: BTreeSet<String> = live_refs.keys().cloned().collect();
        for existing in view.refs.keys() {
            if !is_ignored_reconcile_ref(existing) {
                all_names.insert(existing.clone());
            }
        }

        for name in all_names {
            let live_hex = live_refs.get(&name).cloned();
            let tracked = view.refs.get(&name).cloned();
            match live_hex {
                Some(ref oid_hex) => {
                    // Unchanged resolved ref -> skip.
                    if matches!(tracked, Some(RefState::Resolved(ref old)) if old == oid_hex) {
                        continue;
                    }
                    // Preserve first-class RefState::Conflicted if live OID is already one of its targets.
                    if matches!(tracked, Some(RefState::Conflicted(ref targets)) if targets.iter().any(|t| t == oid_hex))
                    {
                        continue;
                    }

                    changed_refs.push(name.clone());

                    let old_commit_hex = match tracked {
                        Some(RefState::Resolved(ref old_hex)) => {
                            let peeled = peel_hex_to_commit_hex(repo, old_hex);
                            potentially_unreferenced.insert(old_hex.clone());
                            if let Some(ref p) = peeled {
                                potentially_unreferenced.insert(p.clone());
                            }
                            peeled.or_else(|| Some(old_hex.clone()))
                        }
                        Some(RefState::Conflicted(ref targets)) => {
                            for t in targets {
                                potentially_unreferenced.insert(t.clone());
                                if let Some(p) = peel_hex_to_commit_hex(repo, t) {
                                    potentially_unreferenced.insert(p);
                                }
                            }
                            None
                        }
                        None => None,
                    };

                    if let Ok(raw_oid) = Oid::from_hex(oid_hex) {
                        if let Some(commit_oid) = peel_to_commit_oid(repo, &raw_oid) {
                            let commit_hex = commit_oid.to_hex();
                            if let Ok(env) = self.get_or_synth_envelope(repo, &commit_oid) {
                                let replaced = old_commit_hex
                                    .as_deref()
                                    .filter(|old| *old != commit_hex.as_str());
                                view.record_change_commit(
                                    &env.change_uid.to_base32(),
                                    &commit_hex,
                                    replaced,
                                );
                            }
                        }
                    }
                    view.refs.insert(name, RefState::Resolved(oid_hex.clone()));
                }
                None => {
                    if let Some(old_state) = tracked {
                        changed_refs.push(name.clone());
                        for old_target in old_state.targets() {
                            potentially_unreferenced.insert(old_target.to_string());
                            if let Some(p) = peel_hex_to_commit_hex(repo, old_target) {
                                potentially_unreferenced.insert(p);
                            }
                        }
                        view.refs.remove(&name);
                    }
                }
            }
        }

        let head_changed = view.head_ref != live_head_ref || view.head_oid != live_head_oid;
        if head_changed {
            if let Some(old_ws) = view.workspaces.get(workspace_id) {
                potentially_unreferenced.insert(old_ws.commit_oid.clone());
            }
            if let Some(ref old_h) = view.head_oid {
                potentially_unreferenced.insert(old_h.clone());
            }
            view.head_ref = live_head_ref;
            view.head_oid = live_head_oid.clone();
            if let Some(ref h) = live_head_oid {
                let commit_hex = peel_hex_to_commit_hex(repo, h).unwrap_or_else(|| h.clone());
                let change_uid = Oid::from_hex(&commit_hex)
                    .ok()
                    .and_then(|oid| self.get_or_synth_envelope(repo, &oid).ok())
                    .map(|env| {
                        let uid_str = env.change_uid.to_base32();
                        view.record_change_commit(&uid_str, &commit_hex, None);
                        uid_str
                    });
                view.workspaces.insert(
                    workspace_id.to_string(),
                    WorkspaceView {
                        workspace_id: workspace_id.to_string(),
                        commit_oid: commit_hex.clone(),
                        change_uid,
                    },
                );
                view.visible_heads.insert(commit_hex);
            } else {
                // External Git switched to an unborn orphan branch; clear stale workspace pointer.
                view.workspaces.remove(workspace_id);
            }
            changed_refs.push("HEAD".to_string());
        }

        // Reconcile `visible_heads` for any moved/deleted targets: remove strictly
        // unreferenced old OIDs while keeping any OID still targeted by another ref/workspace.
        if !potentially_unreferenced.is_empty() {
            let mut still_referenced: BTreeSet<String> = BTreeSet::new();
            for state in view.refs.values() {
                for t in state.targets() {
                    still_referenced.insert(t.to_string());
                    if let Some(p) = peel_hex_to_commit_hex(repo, t) {
                        still_referenced.insert(p);
                    }
                }
            }
            for ws in view.workspaces.values() {
                still_referenced.insert(ws.commit_oid.clone());
            }
            if let Some(ref h) = view.head_oid {
                still_referenced.insert(h.clone());
            }

            for old in potentially_unreferenced {
                if still_referenced.contains(&old) {
                    if let Ok(oid) = Oid::from_hex(&old) {
                        if peel_to_commit_oid(repo, &oid) == Some(oid) {
                            view.visible_heads.insert(old);
                        }
                    } else {
                        view.visible_heads.insert(old);
                    }
                } else {
                    view.visible_heads.remove(&old);
                }
            }
        }

        if changed_refs.is_empty() && !heads.is_empty() {
            return Ok(ExternalReconcileReport {
                imported: false,
                changed_refs,
                operation: None,
            });
        }

        let desc = if heads.is_empty() {
            "initial kinetic import from git".to_string()
        } else {
            format!("external git import ({} ref change(s))", changed_refs.len())
        };
        let op = self.journal.commit_op(
            heads,
            &view,
            "external-git",
            workspace_id,
            vec!["git".into(), "external-import".into()],
            desc,
        )?;
        Ok(ExternalReconcileReport {
            imported: true,
            changed_refs,
            operation: Some(op),
        })
    }

    /// Audit all Kinetic Sidecar Plane directories (`format`, `meta/`, `conflicts/`,
    /// `attestations/`, `workspaces/`, `dag/`, and `journal/`) for corruption, broken
    /// cross-references, digest mismatches, and orphaned `.tmp` files.
    pub fn verify_integrity(&self) -> Result<StoreIntegrityReport, KineticError> {
        let mut report = StoreIntegrityReport::default();

        verify_format_and_root(&self.common_dir, &mut report)?;
        verify_meta_dir(&self.common_dir, &mut report)?;
        verify_conflicts_dir(&self.common_dir, &mut report)?;
        verify_attestations_dir(&self.common_dir, &mut report)?;
        verify_workspaces_dir(&self.common_dir, &mut report)?;
        verify_dag_dir(&self.common_dir, &mut report)?;

        let jrep = self.journal.verify_integrity()?;
        for (path, message) in jrep.findings {
            report.findings.push(IntegrityFinding {
                subsystem: "journal".to_string(),
                path,
                message,
            });
        }
        report.orphan_tmp_files.extend(jrep.orphan_tmp_files);
        report.checked_ops = jrep.checked_ops;
        report.checked_views = jrep.checked_views;
        report.checked_heads = jrep.checked_heads;

        report.orphan_tmp_files.sort();
        report.ok = report.findings.is_empty();
        Ok(report)
    }

    /// Remove orphaned `.tmp` files across all Kinetic sidecar directories without
    /// mutating any committed metadata, conflicts, attestations, workspaces, DAG index,
    /// or journal state.
    pub fn clean_orphan_temps(&self) -> Result<usize, KineticError> {
        let mut removed = 0usize;
        for dir in [
            kinetic_root(&self.common_dir),
            meta_dir(&self.common_dir),
            conflicts_dir(&self.common_dir),
            attestations_dir(&self.common_dir),
            workspaces_dir(&self.common_dir),
            dag_dir(&self.common_dir),
        ] {
            removed += clean_orphan_tmp_files(&dir)?;
        }
        removed += self.journal.clean_orphan_temps()?;
        Ok(removed)
    }
}

/// Follow a symbolic ref (up to 8 hops) and return its resolved refname target, or `None`
/// if `refname` is direct or missing. Works for both loose/packed and Reftable ref stores.
pub fn resolve_symbolic_ref_target(repo: &Repository, refname: &str) -> Option<String> {
    let mut cur = refname.to_string();
    let mut followed = false;
    for _ in 0..8 {
        match repo.refs().read(&cur) {
            Ok(RefTarget::Symbolic(next)) => {
                cur = next;
                followed = true;
            }
            _ => break,
        }
    }
    if followed { Some(cur) } else { None }
}

/// List remote HEAD refs (`refs/remotes/<remote>/HEAD`), placing `refs/remotes/origin/HEAD`
/// first when present followed by remaining remotes in deterministic sorted order.
pub fn list_remote_head_refs(repo: &Repository) -> Vec<String> {
    let mut remotes: BTreeSet<String> = BTreeSet::new();
    if repo.refs().read("refs/remotes/origin/HEAD").is_ok() {
        remotes.insert("refs/remotes/origin/HEAD".to_string());
    }
    if let Ok(listed) = repo.refs().list_refs("refs/remotes/") {
        for (name, _) in listed {
            if let Some(rest) = name.strip_prefix("refs/remotes/") {
                if let Some(remote) = rest.strip_suffix("/HEAD") {
                    if !remote.is_empty() && !remote.contains('/') {
                        remotes.insert(name);
                    }
                }
            }
        }
    }
    let remotes_dir = repo.common_dir().join("refs").join("remotes");
    if let Ok(entries) = fs::read_dir(&remotes_dir) {
        for entry in entries.flatten() {
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                let remote_name = entry.file_name().to_string_lossy().into_owned();
                if !remote_name.is_empty() && !remote_name.contains('/') {
                    let head_file = entry.path().join("HEAD");
                    if head_file.is_file() {
                        remotes.insert(format!("refs/remotes/{remote_name}/HEAD"));
                    }
                }
            }
        }
    }

    let mut ordered = Vec::with_capacity(remotes.len());
    if remotes.remove("refs/remotes/origin/HEAD") {
        ordered.push("refs/remotes/origin/HEAD".to_string());
    }
    ordered.extend(remotes);
    ordered
}

fn is_ignored_reconcile_ref(name: &str) -> bool {
    name.starts_with("refs/arks/") || name.starts_with("refs/notes/arks/") || name == "refs/stash"
}

fn peel_hex_to_commit_hex(repo: &Repository, oid_hex: &str) -> Option<String> {
    let oid = Oid::from_hex(oid_hex).ok()?;
    peel_to_commit_oid(repo, &oid).map(|c| c.to_hex())
}

fn peel_to_commit_oid(repo: &Repository, start: &Oid) -> Option<Oid> {
    let mut cur = *start;
    for _ in 0..16 {
        let raw = repo.get_object(&cur).ok()?;
        match raw.kind {
            ObjectKind::Commit => return Some(cur),
            ObjectKind::Tag => {
                let text = std::str::from_utf8(&raw.payload).ok()?;
                let mut target_hex = None;
                for line in text.lines() {
                    if line.is_empty() {
                        break;
                    }
                    if let Some(rest) = line.strip_prefix("object ") {
                        target_hex = Some(rest.trim());
                        break;
                    }
                }
                cur = Oid::from_hex(target_hex?).ok()?;
            }
            ObjectKind::Tree | ObjectKind::Blob => return None,
        }
    }
    None
}

fn snapshot_git_head(repo: &Repository) -> (Option<String>, Option<String>) {
    let head_ref = match repo.head_target() {
        Ok(RefTarget::Symbolic(sym)) => Some(sym),
        _ => None,
    };
    let head_oid = repo.head_oid().ok().map(|o| o.to_hex());
    (head_ref, head_oid)
}

fn snapshot_git_refs(repo: &Repository) -> Result<BTreeMap<String, String>, KineticError> {
    let mut out = BTreeMap::new();
    let listed = repo.refs().list_refs("refs/")?;
    for (name, oid) in listed {
        if is_ignored_reconcile_ref(&name) {
            continue;
        }
        out.insert(name, oid.to_hex());
    }
    Ok(out)
}

fn is_valid_format_marker(content: &str) -> bool {
    if content == KINETIC_FORMAT_MARKER || content == KINETIC_FORMAT_DISABLED_MARKER {
        return true;
    }
    let mut lines = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    if lines.next() != Some("arks-kinetic") {
        return false;
    }
    let mut schema_seen = false;
    let mut state_seen = false;
    for line in lines {
        if line == "schema=2" {
            if schema_seen {
                return false;
            }
            schema_seen = true;
        } else if line == "state=enabled" || line == "state=disabled" {
            if state_seen {
                return false;
            }
            state_seen = true;
        } else {
            return false;
        }
    }
    schema_seen && state_seen
}

pub(crate) fn validate_safe_id(id: &str, label: &str) -> Result<String, KineticError> {
    let norm = id.trim().to_ascii_lowercase();
    if norm.is_empty()
        || norm == "."
        || norm.contains('/')
        || norm.contains('\\')
        || norm.contains("..")
        || norm.contains('\0')
        || norm.contains(':')
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid {label} id `{id}`"
        )));
    }
    Ok(norm)
}

fn is_orphan_tmp_entry(entry: &fs::DirEntry, name: &str) -> bool {
    name.ends_with(".tmp") && entry.file_type().map(|ft| ft.is_file()).unwrap_or(false)
}

fn read_sorted_entries(dir: &Path) -> Result<Vec<fs::DirEntry>, KineticError> {
    let iter = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let mut entries = Vec::new();
    for entry in iter {
        match entry {
            Ok(e) => entries.push(e),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        }
    }
    entries.sort_by_key(|e| e.file_name());
    Ok(entries)
}

fn verify_format_and_root(
    common_dir: &Path,
    report: &mut StoreIntegrityReport,
) -> Result<(), KineticError> {
    let fmt = format_path(common_dir);
    if !fmt.is_file() {
        report.findings.push(IntegrityFinding {
            subsystem: "format".to_string(),
            path: fmt.display().to_string(),
            message: "missing kinetic format marker".to_string(),
        });
    } else {
        match fs::read_to_string(&fmt) {
            Ok(content) => {
                if !is_valid_format_marker(&content) {
                    report.findings.push(IntegrityFinding {
                        subsystem: "format".to_string(),
                        path: fmt.display().to_string(),
                        message: "invalid or corrupt kinetic format marker".to_string(),
                    });
                }
            }
            Err(err) => {
                report.findings.push(IntegrityFinding {
                    subsystem: "format".to_string(),
                    path: fmt.display().to_string(),
                    message: format!("failed to read kinetic format marker: {err}"),
                });
            }
        }
    }

    let root = kinetic_root(common_dir);
    if root.is_dir() {
        for entry in read_sorted_entries(&root)? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_orphan_tmp_entry(&entry, &name) {
                report
                    .orphan_tmp_files
                    .push(entry.path().display().to_string());
            }
        }
    }
    Ok(())
}

fn walk_sharded_json_dir(
    dir: &Path,
    subsystem: &str,
    report: &mut StoreIntegrityReport,
    mut on_entry: impl FnMut(&str, &Path, &mut StoreIntegrityReport),
) -> Result<(), KineticError> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in read_sorted_entries(dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if is_orphan_tmp_entry(&entry, &name) {
            report.orphan_tmp_files.push(path.display().to_string());
            continue;
        }
        if name.starts_with('.') {
            continue;
        }
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if ft.is_dir() {
            if is_two_hex_dir_name(&name) {
                for child in read_sorted_entries(&path)? {
                    let child_name = child.file_name().to_string_lossy().into_owned();
                    let child_path = child.path();
                    if is_orphan_tmp_entry(&child, &child_name) {
                        report
                            .orphan_tmp_files
                            .push(child_path.display().to_string());
                        continue;
                    }
                    if child_name.starts_with('.') {
                        continue;
                    }
                    let child_ft = match child.file_type() {
                        Ok(cft) => cft,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(err) => return Err(err.into()),
                    };
                    if !child_ft.is_file() {
                        report.findings.push(IntegrityFinding {
                            subsystem: subsystem.to_string(),
                            path: child_path.display().to_string(),
                            message: format!(
                                "unexpected non-file entry `{child_name}` in {subsystem}/{name}/"
                            ),
                        });
                        continue;
                    }
                    let Some(rest) = child_name.strip_suffix(".json") else {
                        report.findings.push(IntegrityFinding {
                            subsystem: subsystem.to_string(),
                            path: child_path.display().to_string(),
                            message: format!(
                                "unexpected non-json entry `{child_name}` in {subsystem}/{name}/"
                            ),
                        });
                        continue;
                    };
                    if rest.is_empty() {
                        report.findings.push(IntegrityFinding {
                            subsystem: subsystem.to_string(),
                            path: child_path.display().to_string(),
                            message: format!(
                                "unexpected empty-stem json entry `{child_name}` in {subsystem}/{name}/"
                            ),
                        });
                        continue;
                    }
                    let full_id = format!("{name}{rest}");
                    on_entry(&full_id, &child_path, report);
                }
            } else {
                report.findings.push(IntegrityFinding {
                    subsystem: subsystem.to_string(),
                    path: path.display().to_string(),
                    message: format!("unexpected non-2-hex directory `{name}` in {subsystem}/"),
                });
            }
            continue;
        }
        if !ft.is_file() {
            report.findings.push(IntegrityFinding {
                subsystem: subsystem.to_string(),
                path: path.display().to_string(),
                message: format!("unexpected non-file entry `{name}` in {subsystem}/"),
            });
            continue;
        }
        let Some(stem) = name.strip_suffix(".json") else {
            report.findings.push(IntegrityFinding {
                subsystem: subsystem.to_string(),
                path: path.display().to_string(),
                message: format!("unexpected non-json entry `{name}` in {subsystem}/"),
            });
            continue;
        };
        if stem.is_empty() {
            report.findings.push(IntegrityFinding {
                subsystem: subsystem.to_string(),
                path: path.display().to_string(),
                message: format!("unexpected empty-stem json entry `{name}` in {subsystem}/"),
            });
            continue;
        }
        on_entry(stem, &path, report);
    }
    Ok(())
}

fn verify_meta_dir(
    common_dir: &Path,
    report: &mut StoreIntegrityReport,
) -> Result<(), KineticError> {
    let mdir = meta_dir(common_dir);
    let cdir = conflicts_dir(common_dir);
    walk_sharded_json_dir(&mdir, "meta", report, |expected_id, path, report| {
        report.checked_meta += 1;
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(err) => {
                report.findings.push(IntegrityFinding {
                    subsystem: "meta".to_string(),
                    path: path.display().to_string(),
                    message: format!("failed to read kinetic envelope: {err}"),
                });
                return;
            }
        };
        let env = match serde_json::from_slice::<KineticEnvelope>(&bytes) {
            Ok(e) => e,
            Err(err) => {
                report.findings.push(IntegrityFinding {
                    subsystem: "meta".to_string(),
                    path: path.display().to_string(),
                    message: format!("corrupt kinetic envelope JSON: {err}"),
                });
                return;
            }
        };
        if env.commit_oid != expected_id {
            report.findings.push(IntegrityFinding {
                subsystem: "meta".to_string(),
                path: path.display().to_string(),
                message: format!(
                    "envelope commit_oid mismatch: filename `{expected_id}` != payload `{}`",
                    env.commit_oid
                ),
            });
        }
        if let Some(ref cid) = env.conflict_ref {
            match validate_safe_id(cid, "conflict_ref") {
                Ok(safe_cid) => {
                    if !resolve_object_path(&cdir, &safe_cid, "json").is_some_and(|p| p.is_file()) {
                        report.findings.push(IntegrityFinding {
                            subsystem: "meta".to_string(),
                            path: path.display().to_string(),
                            message: format!(
                                "dangling conflict_ref `{cid}` (missing manifest in {})",
                                cdir.display()
                            ),
                        });
                    }
                }
                Err(err) => {
                    report.findings.push(IntegrityFinding {
                        subsystem: "meta".to_string(),
                        path: path.display().to_string(),
                        message: format!("invalid conflict_ref `{cid}`: {err}"),
                    });
                }
            }
        }
    })
}

fn verify_conflicts_dir(
    common_dir: &Path,
    report: &mut StoreIntegrityReport,
) -> Result<(), KineticError> {
    let cdir = conflicts_dir(common_dir);
    walk_sharded_json_dir(&cdir, "conflicts", report, |expected_id, path, report| {
        report.checked_conflicts += 1;
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(err) => {
                report.findings.push(IntegrityFinding {
                    subsystem: "conflicts".to_string(),
                    path: path.display().to_string(),
                    message: format!("failed to read conflict manifest: {err}"),
                });
                return;
            }
        };
        let actual = sha256_hex(&bytes);
        if actual != expected_id {
            report.findings.push(IntegrityFinding {
                subsystem: "conflicts".to_string(),
                path: path.display().to_string(),
                message: format!(
                    "conflict manifest sha256 mismatch: expected `{expected_id}`, got `{actual}`"
                ),
            });
        }
        if let Err(err) = serde_json::from_slice::<ConflictManifest>(&bytes) {
            report.findings.push(IntegrityFinding {
                subsystem: "conflicts".to_string(),
                path: path.display().to_string(),
                message: format!("corrupt conflict manifest JSON: {err}"),
            });
        }
    })
}

fn verify_attestations_dir(
    common_dir: &Path,
    report: &mut StoreIntegrityReport,
) -> Result<(), KineticError> {
    let adir = attestations_dir(common_dir);
    walk_sharded_json_dir(
        &adir,
        "attestations",
        report,
        |expected_id, path, report| {
            report.checked_attestations += 1;
            let bytes = match fs::read(path) {
                Ok(b) => b,
                Err(err) => {
                    report.findings.push(IntegrityFinding {
                        subsystem: "attestations".to_string(),
                        path: path.display().to_string(),
                        message: format!("failed to read attestation: {err}"),
                    });
                    return;
                }
            };
            let att = match serde_json::from_slice::<VerificationAttestation>(&bytes) {
                Ok(a) => a,
                Err(err) => {
                    report.findings.push(IntegrityFinding {
                        subsystem: "attestations".to_string(),
                        path: path.display().to_string(),
                        message: format!("corrupt attestation JSON: {err}"),
                    });
                    return;
                }
            };
            if att.attest_oid != expected_id {
                report.findings.push(IntegrityFinding {
                    subsystem: "attestations".to_string(),
                    path: path.display().to_string(),
                    message: format!(
                        "attestation attest_oid mismatch: filename `{expected_id}` != payload `{}`",
                        att.attest_oid
                    ),
                });
            } else {
                match att.verify_integrity() {
                    Ok(true) => {}
                    Ok(false) => {
                        report.findings.push(IntegrityFinding {
                            subsystem: "attestations".to_string(),
                            path: path.display().to_string(),
                            message: format!(
                                "tampered attestation `{expected_id}`: content digest does not match attest_oid"
                            ),
                        });
                    }
                    Err(err) => {
                        report.findings.push(IntegrityFinding {
                            subsystem: "attestations".to_string(),
                            path: path.display().to_string(),
                            message: format!("failed to verify attestation `{expected_id}`: {err}"),
                        });
                    }
                }
            }
        },
    )
}

fn verify_workspaces_dir(
    common_dir: &Path,
    report: &mut StoreIntegrityReport,
) -> Result<(), KineticError> {
    let wdir = workspaces_dir(common_dir);
    if !wdir.is_dir() {
        return Ok(());
    }
    for entry in read_sorted_entries(&wdir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if is_orphan_tmp_entry(&entry, &name) {
            report.orphan_tmp_files.push(path.display().to_string());
            continue;
        }
        if name.starts_with('.') {
            continue;
        }
        if name.ends_with(".dirstate.bin") || name.ends_with(".dirstate.json") {
            report.checked_workspaces += 1;
            let is_binary = name.ends_with(".dirstate.bin");
            match fs::read(&path) {
                Ok(bytes) => {
                    let parsed = if is_binary {
                        DirstateV2::from_binary(&bytes)
                    } else {
                        DirstateV2::from_json_bytes(&bytes)
                    };
                    if let Err(err) = parsed {
                        report.findings.push(IntegrityFinding {
                            subsystem: "dirstate".to_string(),
                            path: path.display().to_string(),
                            message: format!("corrupt dirstate-v2: {err}"),
                        });
                    }
                }
                Err(err) => {
                    report.findings.push(IntegrityFinding {
                        subsystem: "dirstate".to_string(),
                        path: path.display().to_string(),
                        message: format!("failed to read dirstate-v2: {err}"),
                    });
                }
            }
        } else if let Some(stem) = name.strip_suffix(".json") {
            report.checked_workspaces += 1;
            match fs::read(&path) {
                Ok(bytes) => match serde_json::from_slice::<WorkspaceRecord>(&bytes) {
                    Ok(rec) => {
                        if rec.workspace_id != stem {
                            report.findings.push(IntegrityFinding {
                                subsystem: "workspaces".to_string(),
                                path: path.display().to_string(),
                                message: format!(
                                    "workspace_id mismatch: filename `{stem}` != payload `{}`",
                                    rec.workspace_id
                                ),
                            });
                        }
                    }
                    Err(err) => {
                        report.findings.push(IntegrityFinding {
                            subsystem: "workspaces".to_string(),
                            path: path.display().to_string(),
                            message: format!("corrupt workspace record JSON: {err}"),
                        });
                    }
                },
                Err(err) => {
                    report.findings.push(IntegrityFinding {
                        subsystem: "workspaces".to_string(),
                        path: path.display().to_string(),
                        message: format!("failed to read workspace record: {err}"),
                    });
                }
            }
        }
    }
    Ok(())
}

fn verify_dag_dir(
    common_dir: &Path,
    report: &mut StoreIntegrityReport,
) -> Result<(), KineticError> {
    let ddir = dag_dir(common_dir);
    if !ddir.is_dir() {
        return Ok(());
    }
    for entry in read_sorted_entries(&ddir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if is_orphan_tmp_entry(&entry, &name) {
            report.orphan_tmp_files.push(path.display().to_string());
            continue;
        }
        if name.starts_with('.') {
            continue;
        }
        if name == "index.bin" {
            match fs::read(&path) {
                Ok(bytes) => match KineticDag::from_binary(&bytes) {
                    Ok(dag) => {
                        if let Err(err) = dag.verify_integrity() {
                            report.findings.push(IntegrityFinding {
                                subsystem: "dag".to_string(),
                                path: path.display().to_string(),
                                message: format!("invalid K-DAG binary index invariants: {err}"),
                            });
                        }
                    }
                    Err(err) => {
                        report.findings.push(IntegrityFinding {
                            subsystem: "dag".to_string(),
                            path: path.display().to_string(),
                            message: format!("corrupt K-DAG binary index: {err}"),
                        });
                    }
                },
                Err(err) => {
                    report.findings.push(IntegrityFinding {
                        subsystem: "dag".to_string(),
                        path: path.display().to_string(),
                        message: format!("failed to read DAG binary index: {err}"),
                    });
                }
            }
            continue;
        }
        if !name.ends_with(".json") {
            continue;
        }
        match fs::read(&path) {
            Ok(bytes) => {
                if name == "index.json" {
                    match serde_json::from_slice::<KineticDag>(&bytes) {
                        Ok(mut dag) => {
                            dag.rebuild_lookup_tables();
                            if let Err(err) = dag.verify_integrity() {
                                report.findings.push(IntegrityFinding {
                                    subsystem: "dag".to_string(),
                                    path: path.display().to_string(),
                                    message: format!("invalid K-DAG JSON index invariants: {err}"),
                                });
                            }
                        }
                        Err(err) => {
                            report.findings.push(IntegrityFinding {
                                subsystem: "dag".to_string(),
                                path: path.display().to_string(),
                                message: format!("corrupt K-DAG index JSON: {err}"),
                            });
                        }
                    }
                } else if let Err(err) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                    report.findings.push(IntegrityFinding {
                        subsystem: "dag".to_string(),
                        path: path.display().to_string(),
                        message: format!("corrupt DAG JSON: {err}"),
                    });
                }
            }
            Err(err) => {
                report.findings.push(IntegrityFinding {
                    subsystem: "dag".to_string(),
                    path: path.display().to_string(),
                    message: format!("failed to read DAG index: {err}"),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::disable_kinetic_marker;
    use arks_hash::ObjectFormat;
    use arks_object::{Tree, TreeEntry, TreeMode};
    use tempfile::TempDir;

    fn init_temp_repo(dir: &Path) -> Repository {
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

    fn sig(ts: i64) -> Signature {
        Signature {
            name: "Tester".into(),
            email: "tester@example.com".into(),
            timestamp: ts,
            timezone: "+0000".into(),
        }
    }

    fn put_single_file_tree(repo: &mut Repository, name: &str, content: &[u8]) -> Oid {
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, content),
            )
            .unwrap();
        let tree_payload = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: name.into(),
            oid: blob,
        }])
        .unwrap()
        .encode()
        .unwrap();
        repo.store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree_payload),
            )
            .unwrap()
    }

    fn put_raw_commit(
        repo: &mut Repository,
        tree: Oid,
        parents: Vec<Oid>,
        msg: &str,
        ts: i64,
    ) -> Oid {
        let payload = Commit {
            tree,
            parents,
            author: sig(ts),
            committer: sig(ts),
            gpgsig: None,
            message: msg.into(),
        }
        .encode()
        .unwrap();
        repo.store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Commit, payload),
            )
            .unwrap()
    }

    #[test]
    fn open_readonly_respects_disabled_and_absent_without_disk_writes() {
        let dir = TempDir::new().unwrap();
        let repo = init_temp_repo(dir.path());
        assert!(
            KineticStore::open_readonly(repo.common_dir())
                .unwrap()
                .is_none()
        );
        assert!(!kinetic_root(repo.common_dir()).exists());

        let _ks = KineticStore::open(repo.common_dir()).unwrap();
        assert!(
            KineticStore::open_readonly(repo.common_dir())
                .unwrap()
                .is_some()
        );

        disable_kinetic_marker(repo.common_dir()).unwrap();
        assert!(
            KineticStore::open_readonly(repo.common_dir())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn pin_gc_tree_wraps_tree_in_synthetic_commit_and_unpin_all_clears_keep_refs() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let tree_oid = put_single_file_tree(&mut repo, "a.txt", b"hello\n");
        let pin_commit_oid = kstore.pin_gc_tree(&mut repo, &tree_oid).unwrap();
        assert_ne!(pin_commit_oid, tree_oid);

        let raw = repo.get_object(&pin_commit_oid).unwrap();
        assert_eq!(raw.kind, ObjectKind::Commit);
        let commit = Commit::decode(&raw.payload).unwrap();
        assert_eq!(commit.tree, tree_oid);
        assert!(commit.parents.is_empty());
        assert_eq!(commit.author.name, "arks-gc-pin");
        assert_eq!(commit.author.email, "gc@example.invalid");
        assert_eq!(commit.author.timestamp, 0);
        assert_eq!(
            commit.message,
            format!("arks-kinetic-gc-pin: tree {}\n", tree_oid.to_hex())
        );

        let keeps = repo.refs().list_refs(KEEP_REF_PREFIX).unwrap();
        assert_eq!(keeps.len(), 1);
        assert_eq!(keeps[0].1, pin_commit_oid);

        let removed = kstore.unpin_all_keep_refs(&mut repo).unwrap();
        assert_eq!(removed, 1);
        assert!(repo.refs().list_refs(KEEP_REF_PREFIX).unwrap().is_empty());
    }

    #[test]
    fn create_kinetic_commit_signed_preserves_gpgsig() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let tree = put_single_file_tree(&mut repo, "signed.txt", b"ok\n");
        let armor =
            "-----BEGIN SSH SIGNATURE-----\nAAAA\n-----END SSH SIGNATURE-----\n".to_string();

        let (oid, env) = kstore
            .create_kinetic_commit_signed(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: tree,
                    parents: vec![],
                    author: sig(100),
                    committer: sig(100),
                    message: "signed commit\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
                Some(armor.clone()),
            )
            .unwrap();

        let decoded = Commit::decode(&repo.get_object(&oid).unwrap().payload).unwrap();
        assert_eq!(decoded.gpgsig, Some(armor));
        assert!(kstore.is_explicit_draft(&oid));
        assert_eq!(env.commit_oid, oid.to_hex());
    }

    #[test]
    fn reconcile_external_git_skips_arks_and_stash_peels_tags_preserves_conflict_and_updates_ws() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let t1 = put_single_file_tree(&mut repo, "f.txt", b"v1\n");
        let c1 = put_raw_commit(&mut repo, t1, vec![], "c1\n", 10);
        let t2 = put_single_file_tree(&mut repo, "f.txt", b"v2\n");
        let c2 = put_raw_commit(&mut repo, t2, vec![c1], "c2\n", 20);
        let t3 = put_single_file_tree(&mut repo, "f.txt", b"v3\n");
        let c3 = put_raw_commit(&mut repo, t3, vec![c2], "c3\n", 30);

        // Annotated tag pointing to c1 + annotated tag pointing to a raw blob.
        let tag_commit_payload = format!(
            "object {}\ntype commit\ntag v1.0\ntagger T <t@e> 10 +0000\n\nrelease\n",
            c1.to_hex()
        );
        let tag_commit_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tag, tag_commit_payload.as_bytes()),
            )
            .unwrap();
        let blob_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"raw"),
            )
            .unwrap();
        let tag_blob_payload = format!(
            "object {}\ntype blob\ntag raw-blob\ntagger T <t@e> 10 +0000\n\nblob tag\n",
            blob_oid.to_hex()
        );
        let tag_blob_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tag, tag_blob_payload.as_bytes()),
            )
            .unwrap();

        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/tags/v1.0", &tag_commit_oid, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/tags/raw-blob", &tag_blob_oid, None)
            .unwrap();
        repo.refs_mut().update("refs/stash", &c1, None).unwrap();
        repo.refs_mut()
            .update("refs/arks/fabric/agent-1", &c1, None)
            .unwrap();
        kstore.pin_gc_keep_ref(&mut repo, &c1).unwrap();

        kstore.reconcile_external_git(&repo, "default").unwrap();
        let (_, view1) = kstore.journal().current_view().unwrap();
        assert!(!view1.refs.contains_key("refs/stash"));
        assert!(!view1.refs.contains_key("refs/arks/fabric/agent-1"));
        assert!(!view1.visible_heads.contains(&tag_commit_oid.to_hex()));
        assert!(!view1.visible_heads.contains(&tag_blob_oid.to_hex()));
        assert!(!view1.visible_heads.contains(&blob_oid.to_hex()));
        assert!(view1.visible_heads.contains(&c1.to_hex()));
        assert_eq!(
            view1
                .workspaces
                .get("default")
                .map(|w| w.commit_oid.as_str()),
            Some(c1.to_hex().as_str())
        );

        // Inject a RefState::Conflicted for refs/heads/topic containing [c1, c2], live is c1.
        repo.refs_mut()
            .update("refs/heads/topic", &c1, None)
            .unwrap();
        let (heads, mut conf_view) = kstore.journal().current_view().unwrap();
        conf_view.refs.insert(
            "refs/heads/topic".into(),
            RefState::Conflicted(vec![c1.to_hex(), c2.to_hex()]),
        );
        kstore
            .journal()
            .commit_op(
                heads,
                &conf_view,
                "tester",
                "default",
                vec![],
                "inject conflict",
            )
            .unwrap();

        // Advance main from c1 -> c2 (HEAD follows main), while topic stays conflicted.
        repo.refs_mut()
            .update("refs/heads/main", &c2, None)
            .unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();
        let (_, view2) = kstore.journal().current_view().unwrap();
        assert!(
            matches!(
                view2.refs.get("refs/heads/topic"),
                Some(RefState::Conflicted(_))
            ),
            "reconcile must preserve RefState::Conflicted when live OID is in targets"
        );
        assert_eq!(
            view2
                .workspaces
                .get("default")
                .map(|w| w.commit_oid.as_str()),
            Some(c2.to_hex().as_str())
        );

        // Detach HEAD directly to c3 (no branch ref points to c3) and delete refs/heads/main?
        // Update HEAD directly to c3 and delete refs/heads/topic & refs/tags/v1.0.
        repo.refs_mut().update("HEAD", &c3, None).unwrap();
        repo.refs_mut().delete("refs/heads/topic", None).unwrap();
        repo.refs_mut().delete("refs/tags/v1.0", None).unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();
        let (_, view3) = kstore.journal().current_view().unwrap();
        assert_eq!(
            view3
                .workspaces
                .get("default")
                .map(|w| w.commit_oid.as_str()),
            Some(c3.to_hex().as_str())
        );
        assert!(view3.visible_heads.contains(&c3.to_hex()));
        // c1 is no longer referenced by any ref or workspace -> pruned from visible_heads.
        assert!(!view3.visible_heads.contains(&c1.to_hex()));
        // c2 is still referenced by refs/heads/main -> retained in visible_heads.
        assert!(view3.visible_heads.contains(&c2.to_hex()));
    }

    #[test]
    fn rebase_commit_algebraic_preserves_merge_secondary_parents_and_pins_refs() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let t0 = put_single_file_tree(&mut repo, "a.txt", b"base\n");
        let c0 = put_raw_commit(&mut repo, t0, vec![], "base\n", 10);
        let t_new = put_single_file_tree(&mut repo, "a.txt", b"base\nnew\n");
        let c_new = put_raw_commit(&mut repo, t_new, vec![c0], "new base\n", 11);
        let t_side = put_single_file_tree(&mut repo, "b.txt", b"side\n");
        let c_side = put_raw_commit(&mut repo, t_side, vec![c0], "side\n", 12);

        let c_merge = put_raw_commit(&mut repo, t_side, vec![c0, c_side], "merge\n", 13);
        let (rebased, _, _) = kstore
            .rebase_commit_algebraic(
                &mut repo,
                &c_merge,
                &c0,
                &c_new,
                "tester",
                MutationCause::Rebase,
                SameChangePolicy::Accept,
                &ResolverRegistry::default(),
                true,
            )
            .unwrap();

        let decoded = Commit::decode(&repo.get_object(&rebased).unwrap().payload).unwrap();
        assert_eq!(decoded.parents, vec![c_new, c_side]);

        let keep_oids: BTreeSet<String> = repo
            .refs()
            .list_refs(KEEP_REF_PREFIX)
            .unwrap()
            .into_iter()
            .map(|(_, o)| o.to_hex())
            .collect();
        assert!(keep_oids.contains(&c_merge.to_hex()));
        assert!(keep_oids.contains(&rebased.to_hex()));
    }

    #[test]
    fn gc_and_prune_all_cleans_obsolete_kmeta_conflicts_and_keep_refs() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let t_base = put_single_file_tree(&mut repo, "f.txt", b"a\n");
        let t_ours = put_single_file_tree(&mut repo, "f.txt", b"b\n");
        let t_theirs = put_single_file_tree(&mut repo, "f.txt", b"c\n");
        let outcome = merge_trees_algebraic(
            repo.store_mut(),
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
        )
        .unwrap();

        // Create an obsolete conflicted commit that is NOT pointed to by any ref.
        let (c_dead, env_dead) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: outcome.git_tree_oid,
                    parents: vec![],
                    author: sig(100),
                    committer: sig(100),
                    message: "dead conflict\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: outcome.conflict_manifest.clone(),
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        let dead_cid = env_dead.conflict_ref.clone().unwrap();

        // Create a live commit on refs/heads/main and push 4 journal ops so journal retains 2.
        let (c_live, _) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: t_base,
                    parents: vec![],
                    author: sig(200),
                    committer: sig(200),
                    message: "live\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Public,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &c_live, None)
            .unwrap();
        let mut prev = Vec::new();
        for i in 0..4usize {
            let mut v = crate::journal::RepoView::default();
            if i == 0 {
                v.visible_heads.insert(c_dead.to_hex());
            } else {
                v.refs.insert(
                    "refs/heads/main".into(),
                    RefState::resolved(c_live.to_hex()),
                );
            }
            let op = kstore
                .journal()
                .commit_op(prev, &v, "tester", "default", vec![], format!("op {i}"))
                .unwrap();
            prev = vec![op.op_id];
        }

        let (gc_rep, pruned_kmeta, pruned_conflicts, pruned_keeps) =
            kstore.gc_and_prune_all(&mut repo, 2).unwrap();
        assert_eq!(gc_rep.retained_ops, 2);
        assert_eq!(pruned_kmeta, 1);
        assert_eq!(pruned_conflicts, 1);
        assert!(pruned_keeps >= 4); // c_dead + 3 synthetic tree pin commits
        assert!(kstore.get_envelope(&c_dead).unwrap().is_none());
        assert!(kstore.get_conflict_manifest(&dead_cid).is_err());
        assert!(kstore.get_envelope(&c_live).unwrap().is_some());
    }

    #[test]
    fn reconcile_external_git_skips_arks_notes_refs_without_appending_op() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let t1 = put_single_file_tree(&mut repo, "a.txt", b"hello\n");
        let c1 = put_raw_commit(&mut repo, t1, vec![], "initial\n", 100);
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();

        let initial = kstore.reconcile_external_git(&repo, "default").unwrap();
        assert!(initial.imported);
        let (heads_before, view_before) = kstore.journal().current_view().unwrap();
        let ops_before = kstore.journal().op_log(100).unwrap().len();
        assert_eq!(ops_before, 1);

        // Mirror a portable history note to `refs/notes/arks/meta` and also touch a sibling ref
        // under `refs/notes/arks/`. Neither may trigger a spurious ExternalGitImport op.
        let note = crate::notes_history::PortableCommitHistoryNote {
            schema: crate::notes_history::HISTORY_NOTES_SCHEMA,
            change_uid: ChangeUid::generate().to_base32(),
            predecessors: vec![],
            cause: Some("create".into()),
            actor: Some("tester".into()),
            provenance: None,
            attestations: vec![],
        };
        let note_tip =
            crate::notes_history::write_commit_history_note(&mut repo, &c1, &note, sig(101))
                .unwrap();
        repo.refs_mut()
            .update("refs/notes/arks/incoming", &note_tip, None)
            .unwrap();

        let after_create = kstore.reconcile_external_git(&repo, "default").unwrap();
        assert!(
            !after_create.imported,
            "writing refs/notes/arks/meta must not append a K-Journal operation"
        );
        assert!(after_create.changed_refs.is_empty());
        assert!(after_create.operation.is_none());

        // Mutating `refs/notes/arks/meta` again must also leave K-Journal completely untouched.
        let updated_note = crate::notes_history::PortableCommitHistoryNote {
            cause: Some("amend".into()),
            ..note
        };
        crate::notes_history::write_commit_history_note(&mut repo, &c1, &updated_note, sig(102))
            .unwrap();
        let after_update = kstore.reconcile_external_git(&repo, "default").unwrap();
        assert!(!after_update.imported);
        assert!(after_update.changed_refs.is_empty());
        assert!(after_update.operation.is_none());

        let (heads_after, view_after) = kstore.journal().current_view().unwrap();
        let ops_after = kstore.journal().op_log(100).unwrap().len();
        assert_eq!(heads_after, heads_before);
        assert_eq!(ops_after, ops_before);
        assert_eq!(view_after, view_before);
        assert!(
            !view_after
                .refs
                .contains_key(crate::notes_history::HISTORY_NOTES_REF)
        );
        assert!(!view_after.refs.contains_key("refs/notes/arks/incoming"));
    }

    #[test]
    fn get_envelope_rejects_commit_oid_mismatch() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let t1 = put_single_file_tree(&mut repo, "a.txt", b"v1\n");
        let c1 = put_raw_commit(&mut repo, t1, vec![], "c1\n", 10);
        let t2 = put_single_file_tree(&mut repo, "a.txt", b"v2\n");
        let c2 = put_raw_commit(&mut repo, t2, vec![c1], "c2\n", 20);
        let t3 = put_single_file_tree(&mut repo, "a.txt", b"v3\n");
        let c3 = put_raw_commit(&mut repo, t3, vec![c2], "c3\n", 30);

        // Legacy flat mismatch fails closed.
        let wrong_env = KineticEnvelope::new_draft(&c1, ChangeUid::generate());
        let bad_flat = meta_dir(repo.common_dir()).join(format!("{}.json", c2.to_hex()));
        fs::write(&bad_flat, serde_json::to_vec(&wrong_env).unwrap()).unwrap();
        assert!(matches!(
            kstore.get_envelope(&c2),
            Err(KineticError::InvalidFormat(_))
        ));

        // 2-hex sharded mismatch also fails closed.
        let bad_sharded =
            crate::format::sharded_object_path(&meta_dir(repo.common_dir()), &c3.to_hex(), "json")
                .unwrap();
        fs::create_dir_all(bad_sharded.parent().unwrap()).unwrap();
        fs::write(&bad_sharded, serde_json::to_vec(&wrong_env).unwrap()).unwrap();
        assert!(matches!(
            kstore.get_envelope(&c3),
            Err(KineticError::InvalidFormat(_))
        ));
    }

    #[test]
    fn get_conflict_manifest_rejects_bitflip_corruption() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let t_base = put_single_file_tree(&mut repo, "f.txt", b"base\n");
        let t_ours = put_single_file_tree(&mut repo, "f.txt", b"ours\n");
        let t_theirs = put_single_file_tree(&mut repo, "f.txt", b"theirs\n");
        let outcome = merge_trees_algebraic(
            repo.store_mut(),
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
        )
        .unwrap();
        let manifest = outcome.conflict_manifest.unwrap();
        let cid = kstore.put_conflict_manifest(&manifest).unwrap();
        assert_eq!(kstore.get_conflict_manifest(&cid).unwrap(), manifest);

        // Append trailing whitespace to the sharded file so JSON stays valid but SHA-256 changes.
        let path = resolve_object_path(&conflicts_dir(repo.common_dir()), &cid, "json").unwrap();
        assert_eq!(
            path,
            crate::format::sharded_object_path(&conflicts_dir(repo.common_dir()), &cid, "json")
                .unwrap()
        );
        let mut bytes = fs::read(&path).unwrap();
        bytes.push(b' ');
        fs::write(&path, &bytes).unwrap();

        assert!(matches!(
            kstore.get_conflict_manifest(&cid),
            Err(KineticError::InvalidFormat(_))
        ));
    }

    #[test]
    fn verify_integrity_detects_sidecar_corruption_and_cleans_orphan_temps() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let t_base = put_single_file_tree(&mut repo, "f.txt", b"base\n");
        let t_ours = put_single_file_tree(&mut repo, "f.txt", b"ours\n");
        let t_theirs = put_single_file_tree(&mut repo, "f.txt", b"theirs\n");
        let outcome = merge_trees_algebraic(
            repo.store_mut(),
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
        )
        .unwrap();
        let (c1, env1) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: outcome.git_tree_oid,
                    parents: vec![],
                    author: sig(100),
                    committer: sig(100),
                    message: "conflicted\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: outcome.conflict_manifest.clone(),
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        let cid = env1.conflict_ref.clone().unwrap();

        let att = crate::attest::record_attestation(
            repo.common_dir(),
            crate::attest::AttestationSpec {
                change_uid: env1.change_uid.to_base32(),
                commit_oid: c1.to_hex(),
                tree_oid: outcome.git_tree_oid.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: sha256_hex(b"ok"),
                policy_id: "default".into(),
                actor: "tester".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();
        let ws_rec = WorkspaceRecord {
            workspace_id: "ws-alpha".into(),
            tier: crate::cow_ws::WorkspaceTier::Physical,
            base_commit_oid: c1.to_hex(),
            current_commit_oid: c1.to_hex(),
            profile: None,
            root_path: None,
            created_at_ms: 1,
            in_memory: None,
        };
        crate::cow_ws::save_workspace_record(repo.common_dir(), &ws_rec).unwrap();
        DirstateV2::default()
            .save(repo.common_dir(), "ws-alpha")
            .unwrap();
        KineticDag::default().save(repo.common_dir()).unwrap();

        let clean = kstore.verify_integrity().unwrap();
        assert!(clean.ok, "unexpected findings: {:?}", clean.findings);
        assert!(clean.orphan_tmp_files.is_empty());
        assert_eq!(clean.checked_meta, 1);
        assert_eq!(clean.checked_conflicts, 1);
        assert_eq!(clean.checked_attestations, 1);
        assert_eq!(clean.checked_workspaces, 2);

        // Disabled marker is also a valid format state.
        disable_kinetic_marker(repo.common_dir()).unwrap();
        assert!(kstore.verify_integrity().unwrap().ok);
        ensure_kinetic_layout(repo.common_dir()).unwrap();

        // Inject orphan `.tmp` files across root store directories AND inside 2-hex buckets.
        for d in [
            kinetic_root(repo.common_dir()),
            meta_dir(repo.common_dir()),
            conflicts_dir(repo.common_dir()),
            attestations_dir(repo.common_dir()),
            workspaces_dir(repo.common_dir()),
            dag_dir(repo.common_dir()),
        ] {
            fs::write(d.join(".orphan.1.0.tmp"), b"torn").unwrap();
        }
        fs::write(meta_dir(repo.common_dir()).join("regular.tmp"), b"orphan").unwrap();
        let meta_path =
            resolve_object_path(&meta_dir(repo.common_dir()), &c1.to_hex(), "json").unwrap();
        let cpath = resolve_object_path(&conflicts_dir(repo.common_dir()), &cid, "json").unwrap();
        let apath = resolve_object_path(
            &attestations_dir(repo.common_dir()),
            &att.attest_oid,
            "json",
        )
        .unwrap();
        fs::write(meta_path.parent().unwrap().join(".sharded.1.tmp"), b"torn").unwrap();
        fs::write(cpath.parent().unwrap().join(".sharded.2.tmp"), b"torn").unwrap();
        fs::write(apath.parent().unwrap().join(".sharded.3.tmp"), b"torn").unwrap();

        let with_tmps = kstore.verify_integrity().unwrap();
        assert!(with_tmps.ok);
        assert_eq!(with_tmps.orphan_tmp_files.len(), 10);
        assert_eq!(kstore.clean_orphan_temps().unwrap(), 10);
        assert!(
            kstore
                .verify_integrity()
                .unwrap()
                .orphan_tmp_files
                .is_empty()
        );

        // Corrupt each subsystem and confirm all findings are reported fail-closed.
        fs::write(format_path(repo.common_dir()), b"corrupt-format\n").unwrap();
        let mut dangling_env = env1.clone();
        dangling_env.conflict_ref = Some("0".repeat(64));
        fs::write(&meta_path, serde_json::to_vec(&dangling_env).unwrap()).unwrap();

        let mut cbytes = fs::read(&cpath).unwrap();
        cbytes.push(b' ');
        fs::write(&cpath, &cbytes).unwrap();

        let mut tampered_att = att.clone();
        tampered_att.exit_code = 1;
        fs::write(&apath, serde_json::to_vec(&tampered_att).unwrap()).unwrap();

        let ds_bin = workspaces_dir(repo.common_dir()).join("ws-alpha.dirstate.bin");
        let ds_target = if ds_bin.is_file() {
            ds_bin
        } else {
            workspaces_dir(repo.common_dir()).join("ws-alpha.dirstate.json")
        };
        fs::write(&ds_target, b"{truncated").unwrap();

        let mut bad_ws = ws_rec;
        bad_ws.workspace_id = "ws-wrong".into();
        fs::write(
            workspaces_dir(repo.common_dir()).join("ws-alpha.json"),
            serde_json::to_vec(&bad_ws).unwrap(),
        )
        .unwrap();
        fs::write(dag_dir(repo.common_dir()).join("index.bin"), b"ARKSDAG2bad").unwrap();

        let corrupt = kstore.verify_integrity().unwrap();
        assert!(!corrupt.ok);
        let subsystems: BTreeSet<&str> = corrupt
            .findings
            .iter()
            .map(|f| f.subsystem.as_str())
            .collect();
        for expected in [
            "format",
            "meta",
            "conflicts",
            "attestations",
            "dirstate",
            "workspaces",
            "dag",
        ] {
            assert!(
                subsystems.contains(expected),
                "missing expected finding for subsystem `{expected}`; got {subsystems:?}"
            );
        }
    }

    #[test]
    fn verify_integrity_accepts_legacy_flat_and_rejects_non_hex_dirs_in_sidecars() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let t1 = put_single_file_tree(&mut repo, "a.txt", b"v1\n");
        let c1 = put_raw_commit(&mut repo, t1, vec![], "legacy flat\n", 10);
        let legacy_env = KineticEnvelope::new_draft(&c1, ChangeUid::generate());
        fs::write(
            meta_dir(repo.common_dir()).join(format!("{}.json", c1.to_hex())),
            serde_json::to_vec(&legacy_env).unwrap(),
        )
        .unwrap();
        // Legacy `dag/index.json` also validates cleanly.
        let dag = KineticDag::build_from_repo(&repo, &[c1]).unwrap();
        fs::write(
            dag_dir(repo.common_dir()).join("index.json"),
            serde_json::to_vec(&dag).unwrap(),
        )
        .unwrap();

        let clean = kstore.verify_integrity().unwrap();
        assert!(clean.ok, "unexpected findings: {:?}", clean.findings);
        assert_eq!(clean.checked_meta, 1);

        // Non-2-hex directories and nested subdirs inside 2-hex buckets MUST be flagged.
        fs::create_dir_all(meta_dir(repo.common_dir()).join("zz")).unwrap();
        fs::create_dir_all(conflicts_dir(repo.common_dir()).join("nothex")).unwrap();
        fs::create_dir_all(
            attestations_dir(repo.common_dir())
                .join("ab")
                .join("nested"),
        )
        .unwrap();

        let bad = kstore.verify_integrity().unwrap();
        assert!(!bad.ok);
        assert!(
            bad.findings
                .iter()
                .any(|f| f.subsystem == "meta" && f.message.contains("non-2-hex directory `zz`"))
        );
        assert!(bad.findings.iter().any(|f| {
            f.subsystem == "conflicts" && f.message.contains("non-2-hex directory `nothex`")
        }));
        assert!(bad.findings.iter().any(|f| {
            f.subsystem == "attestations"
                && f.message.contains("unexpected non-file entry `nested`")
        }));
    }

    #[test]
    fn conflict_manifest_and_verify_integrity_reject_path_traversal_ids() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_temp_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let t_base = put_single_file_tree(&mut repo, "f.txt", b"base\n");
        let t_ours = put_single_file_tree(&mut repo, "f.txt", b"ours\n");
        let t_theirs = put_single_file_tree(&mut repo, "f.txt", b"theirs\n");
        let outcome = merge_trees_algebraic(
            repo.store_mut(),
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
        )
        .unwrap();
        let (c1, env1) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: outcome.git_tree_oid,
                    parents: vec![],
                    author: sig(100),
                    committer: sig(100),
                    message: "conflicted\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: outcome.conflict_manifest.clone(),
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        let cid = env1.conflict_ref.clone().unwrap();

        // Trimmed and uppercase hex IDs normalize safely.
        assert!(
            kstore
                .get_conflict_manifest(&format!("  {}  ", cid.to_ascii_uppercase()))
                .is_ok()
        );

        // Missing valid IDs return NotFound / Ok(None) cleanly.
        assert!(matches!(
            kstore.get_conflict_manifest(&"a".repeat(64)),
            Err(KineticError::NotFound(_))
        ));
        let absent_oid = Oid::from_hex(&"b".repeat(40)).unwrap();
        assert_eq!(kstore.get_envelope(&absent_oid).unwrap(), None);

        // Traversal, empty, separator, and NUL IDs fail closed with InvalidFormat.
        let traversal = format!("../meta/{}", c1.to_hex());
        for bad in [
            "",
            "   ",
            ".",
            "..",
            "a/b",
            "a\\b",
            "abc\0def",
            "c:drive",
            traversal.as_str(),
        ] {
            assert!(
                matches!(
                    kstore.get_conflict_manifest(bad),
                    Err(KineticError::InvalidFormat(_))
                ),
                "expected InvalidFormat for bad conflict manifest id `{bad:?}`"
            );
        }

        // Poison sharded envelope conflict_ref with a traversal pointing at an existing file in meta/.
        let mut poisoned_env = env1;
        poisoned_env.conflict_ref = Some(traversal);
        let env_path =
            resolve_object_path(&meta_dir(repo.common_dir()), &c1.to_hex(), "json").unwrap();
        fs::write(&env_path, serde_json::to_vec(&poisoned_env).unwrap()).unwrap();

        let report = kstore.verify_integrity().unwrap();
        assert!(!report.ok);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.subsystem == "meta" && f.message.contains("invalid conflict_ref")),
            "expected invalid conflict_ref finding, got: {:?}",
            report.findings
        );
    }
}
