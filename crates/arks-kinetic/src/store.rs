//! `K-Store`: Dual-Plane Repository Controller unifying the Canonical Git Plane
//! (`.git/objects`, `.git/refs`, `.git/index`) with the Kinetic Sidecar Plane
//! (`.git/arks/v2/`).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3–§5.

use crate::atomic::{now_ms, sha256_hex, write_content_addressed};
use crate::conflict::{
    AlgebraicMergeOutcome, ConflictExpr, ConflictManifest, SameChangePolicy, merge_trees_algebraic,
};
use crate::envelope::{
    ChangeUid, KineticEnvelope, MutationCause, MutationEdge, ProvenanceHeader, Visibility,
    extract_change_id_trailer, upsert_change_id_trailer,
};
use crate::error::KineticError;
use crate::format::{conflicts_dir, ensure_kinetic_layout, kmeta_dir};
use crate::journal::{Operation, OperationJournal, RefState};
use crate::resolvers::ResolverRegistry;
use arks_object::{Commit, ObjectKind, RawObject, Signature};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Prefix for hidden GC keep-refs protecting conflict-input trees/commits.
pub const KEEP_REF_PREFIX: &str = "refs/arks/v2/keep/";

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

/// Dual-plane controller rooted at `$GIT_COMMON_DIR/arks/v2/`.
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
        let journal = OperationJournal::open(&common_dir)?;
        Ok(Self {
            common_dir,
            journal,
        })
    }

    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    pub fn journal(&self) -> &OperationJournal {
        &self.journal
    }

    /// Persist a `KineticEnvelope` keyed by its Git commit OID hex.
    pub fn put_envelope(&self, envelope: &KineticEnvelope) -> Result<(), KineticError> {
        let bytes = serde_json::to_vec(envelope)?;
        write_content_addressed(
            &kmeta_dir(&self.common_dir),
            &envelope.commit_oid,
            "json",
            &bytes,
        )
    }

    /// Load an explicit `KineticEnvelope` if present in `kmeta/`.
    pub fn get_envelope(&self, commit_oid: &Oid) -> Result<Option<KineticEnvelope>, KineticError> {
        let path = kmeta_dir(&self.common_dir).join(format!("{}.json", commit_oid.to_hex()));
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// Load `KineticEnvelope` from `kmeta/`, or deterministically synthesize one
    /// for commits created externally by stock `git` (honoring `Arks-Change-Id` trailer).
    pub fn get_or_synth_envelope(
        &self,
        repo: &Repository,
        commit_oid: &Oid,
    ) -> Result<KineticEnvelope, KineticError> {
        if let Some(env) = self.get_envelope(commit_oid)? {
            return Ok(env);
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

    /// Persist a `ConflictManifest` by content-addressed SHA-256 ID.
    pub fn put_conflict_manifest(
        &self,
        manifest: &ConflictManifest,
    ) -> Result<String, KineticError> {
        let bytes = serde_json::to_vec(manifest)?;
        let id = sha256_hex(&bytes);
        write_content_addressed(&conflicts_dir(&self.common_dir), &id, "json", &bytes)?;
        Ok(id)
    }

    /// Load a `ConflictManifest` by SHA-256 ID.
    pub fn get_conflict_manifest(&self, id: &str) -> Result<ConflictManifest, KineticError> {
        let path = conflicts_dir(&self.common_dir).join(format!("{id}.json"));
        if !path.is_file() {
            return Err(KineticError::NotFound(format!("conflict manifest `{id}`")));
        }
        let bytes = fs::read(&path)?;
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

    /// Write a hidden GC keep-ref (`refs/arks/v2/keep/<oid>`) so `git gc` never
    /// prunes commits/trees referenced by Kinetic conflict manifests or op-logs.
    pub fn pin_gc_keep_ref(&self, repo: &mut Repository, oid: &Oid) -> Result<(), KineticError> {
        let refname = format!("{KEEP_REF_PREFIX}{}", oid.to_hex());
        repo.refs_mut().update(&refname, oid, None)?;
        Ok(())
    }

    /// Create a Canonical Git commit + matching `KineticEnvelope` (+ optional conflict manifest).
    pub fn create_kinetic_commit(
        &self,
        repo: &mut Repository,
        spec: KineticCommitSpec,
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
            gpgsig: None,
            message,
        };
        let payload = commit.encode()?;
        let format = repo.object_format();
        let commit_oid = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Commit, payload))?;

        let conflict_ref = match spec.conflict_manifest {
            Some(manifest) if !manifest.is_empty() => {
                // Pin both the commit and every conflict-input tree OID so `git gc --prune=now`
                // can never collect algebraic base/side inputs before resolution.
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
                    self.pin_gc_keep_ref(repo, &tree_oid)?;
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
    /// cancels duplicate terms (`D + ((C + (B - A)) - C) == D + (B - A)`), and preserves
    /// `ChangeUid` + lineage edge!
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
                parents: vec![*new_base_oid],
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

        let mut rewritten = vec![(*conflicted_oid, resolved_oid, resolved_env)];
        let mut prev_old = *conflicted_oid;
        let mut prev_new = resolved_oid;

        for &desc_oid in descendant_oids {
            let (new_desc_oid, new_desc_env, _) = self.rebase_commit_algebraic(
                repo,
                &desc_oid,
                &prev_old,
                &prev_new,
                actor,
                MutationCause::Restack,
                policy,
                resolvers,
                emit_trailer,
            )?;
            rewritten.push((desc_oid, new_desc_oid, new_desc_env));
            prev_old = desc_oid;
            prev_new = new_desc_oid;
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
        let mut all_names: std::collections::BTreeSet<String> = live_refs.keys().cloned().collect();
        for existing in view.refs.keys() {
            if !existing.starts_with(KEEP_REF_PREFIX) {
                all_names.insert(existing.clone());
            }
        }

        for name in all_names {
            let live = live_refs.get(&name).cloned().map(RefState::Resolved);
            let tracked = view.refs.get(&name).cloned();
            if live != tracked {
                changed_refs.push(name.clone());
                match live {
                    Some(state) => {
                        if let RefState::Resolved(ref oid_hex) = state {
                            if let Ok(oid) = Oid::from_hex(oid_hex) {
                                if let Ok(env) = self.get_or_synth_envelope(repo, &oid) {
                                    view.record_change_commit(
                                        &env.change_uid.to_base32(),
                                        oid_hex,
                                        None,
                                    );
                                }
                            }
                        }
                        view.refs.insert(name, state);
                    }
                    None => {
                        view.refs.remove(&name);
                    }
                }
            }
        }

        let head_changed = view.head_ref != live_head_ref || view.head_oid != live_head_oid;
        if head_changed {
            view.head_ref = live_head_ref;
            view.head_oid = live_head_oid;
            changed_refs.push("HEAD".to_string());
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
        if name.starts_with(KEEP_REF_PREFIX) {
            continue;
        }
        out.insert(name, oid.to_hex());
    }
    Ok(out)
}
