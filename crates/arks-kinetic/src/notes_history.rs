//! Pure-Rust clean-room `git-notes(1)` portable history store under `refs/notes/arks/meta`.
//!
//! Stores per-commit Kinetic identity (`change_uid`), evolution lineage (`predecessors`),
//! structured provenance, and verification attestation summaries as standard Git notes
//! blobs without mutating commit OIDs, trees, messages, or GPG/SSH signatures.
//!
//! 100% interoperable with stock `git notes --ref=arks/meta show`, `git log --notes=arks/meta`,
//! `git fsck --full --strict`, and `notes.rewriteRef = refs/notes/arks/*`.
//!
//! Spec: `.spec/sot/arks-repository-layout-and-history-preservation.sot.md` §3.

use crate::atomic::{
    read_file_if_exists_retrying, remove_file_if_exists, write_content_addressed_sharded,
};
use crate::attest::{VerificationAttestation, list_attestations};
use crate::envelope::{
    ChangeUid, KineticEnvelope, MutationCause, MutationEdge, ProvenanceHeader, Visibility,
    extract_change_id_trailer,
};
use crate::error::KineticError;
use crate::format::{list_object_files, meta_dir};
use crate::store::KineticStore;
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_refs::RefsError;
use arks_repo::Repository;
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::time::Duration;

/// Canonical Git notes reference for portable per-commit Kinetic metadata.
pub const HISTORY_NOTES_REF: &str = "refs/notes/arks/meta";

/// Current JSON payload schema revision for `refs/notes/arks/meta` blobs.
pub const HISTORY_NOTES_SCHEMA: u32 = 1;

const FANOUT_FLAT_LIMIT: usize = 256;
const MAX_CAS_RETRIES: usize = 8;

/// Compact portable verification attestation summary embedded in a history note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortableAttestationSummary {
    pub policy_id: String,
    pub exit_code: i32,
    pub stdout_digest: String,
    #[serde(default)]
    pub timestamp_ms: u64,
}

/// Canonical per-commit JSON payload stored under `refs/notes/arks/meta`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortableCommitHistoryNote {
    pub schema: u32,
    pub change_uid: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub predecessors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceHeader>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attestations: Vec<PortableAttestationSummary>,
}

/// Summary returned by [`export_kinetic_history_to_notes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryExportReport {
    pub exported: usize,
    pub total_notes: usize,
    pub notes_ref: String,
}

/// Summary returned by [`import_kinetic_history_from_notes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryImportReport {
    pub imported: usize,
    pub skipped_existing: usize,
    pub total_notes: usize,
    pub notes_ref: String,
}

/// Summary returned by [`merge_history_notes_refs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryMergeReport {
    pub merged_entries: usize,
    pub combined_collisions: usize,
    pub notes_ref: String,
}

/// Read the portable history note attached to `commit_oid` under `refs/notes/arks/meta`.
///
/// Traverses arbitrary Git notes fan-out tree depths (flat or nested `ab/cd...` subtrees)
/// and ignores non-hex helper entries cleanly.
pub fn read_commit_history_note(
    repo: &Repository,
    commit_oid: &Oid,
) -> Option<PortableCommitHistoryNote> {
    let tip_oid = repo.refs().resolve(HISTORY_NOTES_REF).ok()?;
    let raw_commit = repo.get_object(&tip_oid).ok()?;
    if raw_commit.kind != ObjectKind::Commit {
        return None;
    }
    let commit = Commit::decode(&raw_commit.payload).ok()?;
    let target_hex = commit_oid.to_hex();
    let blob_oid = find_note_blob_in_tree(repo, &commit.tree, &target_hex)?;
    read_note_blob(repo, &blob_oid)
}

/// Attach or replace a `PortableCommitHistoryNote` for `commit_oid` under
/// `refs/notes/arks/meta`, updating the ref atomically via CAS with brief retry.
///
/// Returns the resulting `refs/notes/arks/meta` commit OID.
pub fn write_commit_history_note(
    repo: &mut Repository,
    commit_oid: &Oid,
    note: &PortableCommitHistoryNote,
    sig: Signature,
) -> Result<Oid, KineticError> {
    let commit_hex = commit_oid.to_hex();
    let normalized = normalize_note(note);
    let blob_oid = write_note_blob(repo, &normalized)?;
    let short_hex = &commit_hex[..12.min(commit_hex.len())];
    let message = format!("arks: record portable history note for {short_hex}\n");

    for attempt in 0..MAX_CAS_RETRIES {
        let old_tip = resolve_optional_ref(repo, HISTORY_NOTES_REF)?;
        let mut notes_map = read_notes_map_for_tip(repo, old_tip)?;

        if let Some(tip) = old_tip {
            if notes_map.get(&commit_hex) == Some(&blob_oid) {
                return Ok(tip);
            }
        }

        notes_map.insert(commit_hex.clone(), blob_oid);
        let tree_oid = write_notes_tree(repo, &notes_map)?;
        let new_tip = put_notes_commit(
            repo,
            tree_oid,
            old_tip.into_iter().collect(),
            &sig,
            &message,
        )?;

        match repo
            .refs_mut()
            .update(HISTORY_NOTES_REF, &new_tip, old_tip.as_ref())
        {
            Ok(()) => return Ok(new_tip),
            Err(RefsError::UpdateRejected { .. } | RefsError::LockFailed(_))
                if attempt + 1 < MAX_CAS_RETRIES =>
            {
                std::thread::sleep(Duration::from_millis(2 * (attempt as u64 + 1)));
            }
            Err(err) => return Err(KineticError::Refs(err)),
        }
    }

    Err(KineticError::InvalidOp(format!(
        "CAS contention updating {HISTORY_NOTES_REF} after {MAX_CAS_RETRIES} attempts"
    )))
}

/// Mirror a single `KineticEnvelope` (plus matching local attestations) into
/// `refs/notes/arks/meta`, deterministically merging with any existing note for
/// that commit so previously recorded lineage or attestations are never lost.
pub fn mirror_envelope_to_notes(
    repo: &mut Repository,
    kstore: &KineticStore,
    env: &KineticEnvelope,
    sig: Signature,
) -> Result<(), KineticError> {
    let commit_oid = Oid::from_hex(&env.commit_oid)?;
    let commit_hex = commit_oid.to_hex();
    let all_attestations = list_attestations(kstore.common_dir())?;
    let matching = collect_matching_attestations(env, &all_attestations);
    let fresh_note = note_from_envelope(env, matching);
    let short_hex = &commit_hex[..12.min(commit_hex.len())];
    let message = format!("arks: mirror kinetic history note for {short_hex}\n");

    for attempt in 0..MAX_CAS_RETRIES {
        let old_tip = resolve_optional_ref(repo, HISTORY_NOTES_REF)?;
        let mut notes_map = read_notes_map_for_tip(repo, old_tip)?;

        let final_note = match notes_map
            .get(&commit_hex)
            .and_then(|existing_blob| read_note_blob(repo, existing_blob))
        {
            Some(existing) => merge_notes(&existing, &fresh_note),
            None => fresh_note.clone(),
        };
        let new_blob_oid = write_note_blob(repo, &final_note)?;

        if old_tip.is_some() && notes_map.get(&commit_hex) == Some(&new_blob_oid) {
            return Ok(());
        }

        notes_map.insert(commit_hex.clone(), new_blob_oid);
        let tree_oid = write_notes_tree(repo, &notes_map)?;
        let new_tip = put_notes_commit(
            repo,
            tree_oid,
            old_tip.into_iter().collect(),
            &sig,
            &message,
        )?;

        match repo
            .refs_mut()
            .update(HISTORY_NOTES_REF, &new_tip, old_tip.as_ref())
        {
            Ok(()) => return Ok(()),
            Err(RefsError::UpdateRejected { .. } | RefsError::LockFailed(_))
                if attempt + 1 < MAX_CAS_RETRIES =>
            {
                std::thread::sleep(Duration::from_millis(2 * (attempt as u64 + 1)));
            }
            Err(err) => return Err(KineticError::Refs(err)),
        }
    }

    Err(KineticError::InvalidOp(format!(
        "CAS contention mirroring envelope to {HISTORY_NOTES_REF} after {MAX_CAS_RETRIES} attempts"
    )))
}

/// Export all local `arks/kinetic/meta/*.json` envelopes and matching local
/// attestations into `refs/notes/arks/meta` in a single idempotent atomic CAS update.
pub fn export_kinetic_history_to_notes(
    repo: &mut Repository,
    kstore: &KineticStore,
    sig: Signature,
) -> Result<HistoryExportReport, KineticError> {
    let envelopes = load_all_local_envelopes(kstore)?;
    let all_attestations = list_attestations(kstore.common_dir())?;

    let mut by_commit: BTreeMap<String, Vec<&VerificationAttestation>> = BTreeMap::new();
    let mut by_change_fallback: BTreeMap<String, Vec<&VerificationAttestation>> = BTreeMap::new();
    for att in &all_attestations {
        let commit_key = att.commit_oid.trim();
        if commit_key.is_empty() {
            by_change_fallback
                .entry(att.change_uid.to_ascii_lowercase())
                .or_default()
                .push(att);
        } else {
            by_commit
                .entry(commit_key.to_ascii_lowercase())
                .or_default()
                .push(att);
        }
    }

    let mut candidates: Vec<(String, PortableCommitHistoryNote)> =
        Vec::with_capacity(envelopes.len());
    for env in &envelopes {
        let oid = Oid::from_hex(&env.commit_oid)?;
        let commit_hex = oid.to_hex();
        let change_key = env.change_uid.to_base32();

        let mut matched: Vec<&VerificationAttestation> = Vec::new();
        if let Some(list) = by_commit.get(&commit_hex) {
            matched.extend(list.iter().copied());
        }
        if let Some(list) = by_change_fallback.get(&change_key) {
            matched.extend(list.iter().copied());
        }
        let summaries = dedup_attestation_summaries(matched);
        let note = note_from_envelope(env, summaries);
        candidates.push((commit_hex, note));
    }

    for attempt in 0..MAX_CAS_RETRIES {
        let old_tip = resolve_optional_ref(repo, HISTORY_NOTES_REF)?;
        let mut notes_map = read_notes_map_for_tip(repo, old_tip)?;
        let mut exported = 0usize;

        for (commit_hex, fresh_note) in &candidates {
            let final_note = match notes_map
                .get(commit_hex)
                .and_then(|existing_blob| read_note_blob(repo, existing_blob))
            {
                Some(existing) => merge_notes(&existing, fresh_note),
                None => fresh_note.clone(),
            };
            let new_blob_oid = write_note_blob(repo, &final_note)?;
            if notes_map.get(commit_hex) != Some(&new_blob_oid) {
                notes_map.insert(commit_hex.clone(), new_blob_oid);
                exported += 1;
            }
        }

        if exported == 0 {
            return Ok(HistoryExportReport {
                exported: 0,
                total_notes: notes_map.len(),
                notes_ref: HISTORY_NOTES_REF.to_string(),
            });
        }

        let tree_oid = write_notes_tree(repo, &notes_map)?;
        let new_tip = put_notes_commit(
            repo,
            tree_oid,
            old_tip.into_iter().collect(),
            &sig,
            "arks: export portable kinetic history notes\n",
        )?;

        match repo
            .refs_mut()
            .update(HISTORY_NOTES_REF, &new_tip, old_tip.as_ref())
        {
            Ok(()) => {
                return Ok(HistoryExportReport {
                    exported,
                    total_notes: notes_map.len(),
                    notes_ref: HISTORY_NOTES_REF.to_string(),
                });
            }
            Err(RefsError::UpdateRejected { .. } | RefsError::LockFailed(_))
                if attempt + 1 < MAX_CAS_RETRIES =>
            {
                std::thread::sleep(Duration::from_millis(2 * (attempt as u64 + 1)));
            }
            Err(err) => return Err(KineticError::Refs(err)),
        }
    }

    Err(KineticError::InvalidOp(format!(
        "CAS contention exporting history to {HISTORY_NOTES_REF} after {MAX_CAS_RETRIES} attempts"
    )))
}

/// Import portable notes from `refs/notes/arks/meta` into local
/// `arks/kinetic/meta/<oid>.json` envelopes for commits present in `repo`.
///
/// Skips commits whose local envelope already carries all note metadata, and
/// merges missing predecessors/provenance cleanly without losing local
/// `conflict_ref` or `visibility`.
pub fn import_kinetic_history_from_notes(
    repo: &Repository,
    kstore: &KineticStore,
) -> Result<HistoryImportReport, KineticError> {
    let old_tip = resolve_optional_ref(repo, HISTORY_NOTES_REF)?;
    let notes_map = read_notes_map_for_tip(repo, old_tip)?;
    let total_notes = notes_map.len();

    let mut imported = 0usize;
    let mut skipped_existing = 0usize;

    for (commit_hex, blob_oid) in notes_map {
        let Ok(commit_oid) = Oid::from_hex(&commit_hex) else {
            continue;
        };
        let Ok(raw) = repo.get_object(&commit_oid) else {
            continue;
        };
        if raw.kind != ObjectKind::Commit {
            continue;
        }
        let Some(note) = read_note_blob(repo, &blob_oid) else {
            continue;
        };

        let reconstructed = envelope_from_history_note(&commit_oid, &note, || {
            Commit::decode(&raw.payload)
                .ok()
                .and_then(|c| extract_change_id_trailer(&c.message))
                .unwrap_or_else(|| ChangeUid::synthetic_for_commit(&commit_oid))
        });

        match kstore.get_envelope(&commit_oid)? {
            None => {
                persist_envelope_atomic(kstore, &reconstructed)?;
                imported += 1;
            }
            Some(mut local_env) => {
                let mut changed = false;

                let synthetic_uid = ChangeUid::synthetic_for_commit(&commit_oid);
                if local_env.change_uid == synthetic_uid {
                    if let Ok(note_uid) = ChangeUid::parse_flexible(&note.change_uid) {
                        if note_uid != synthetic_uid {
                            local_env.change_uid = note_uid;
                            changed = true;
                        }
                    }
                }

                let mut seen_preds: BTreeSet<String> = local_env
                    .predecessors
                    .iter()
                    .map(|e| e.old_commit_oid.clone())
                    .collect();
                for edge in reconstructed.predecessors {
                    if !edge.old_commit_oid.is_empty()
                        && seen_preds.insert(edge.old_commit_oid.clone())
                    {
                        local_env.predecessors.push(edge);
                        changed = true;
                    }
                }

                match (&mut local_env.provenance, reconstructed.provenance) {
                    (None, Some(incoming_prov)) => {
                        local_env.provenance = Some(incoming_prov);
                        changed = true;
                    }
                    (Some(local_prov), Some(incoming_prov)) => {
                        if merge_provenance_in_place(local_prov, &incoming_prov) {
                            changed = true;
                        }
                    }
                    _ => {}
                }

                if changed {
                    persist_envelope_atomic(kstore, &local_env)?;
                    imported += 1;
                } else {
                    skipped_existing += 1;
                }
            }
        }
    }

    Ok(HistoryImportReport {
        imported,
        skipped_existing,
        total_notes,
        notes_ref: HISTORY_NOTES_REF.to_string(),
    })
}

/// Return `true` if `ancestor` is equal to or reachable via commit parent links
/// from `descendant` using breadth-first search over the commit DAG.
pub fn is_commit_ancestor(repo: &Repository, ancestor: &Oid, descendant: &Oid) -> bool {
    if ancestor == descendant {
        return true;
    }
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    queue.push_back(*descendant);
    visited.insert(*descendant);

    while let Some(cur) = queue.pop_front() {
        let Ok(raw) = repo.get_object(&cur) else {
            continue;
        };
        if raw.kind != ObjectKind::Commit {
            continue;
        }
        let Ok(commit) = Commit::decode(&raw.payload) else {
            continue;
        };
        for parent in commit.parents {
            if parent == *ancestor {
                return true;
            }
            if visited.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    false
}

/// Deterministically merge `incoming_ref` into `target_ref` (both Git notes refs).
///
/// If `incoming_ref` is already an ancestor of `target_ref`, returns without
/// creating a new commit. If `target_ref` is an ancestor of `incoming_ref`,
/// atomically fast-forwards `target_ref` to `incoming_ref`. Only when the two
/// tips genuinely diverge does this create a 2-parent merge commit: non-overlapping
/// commit notes are unioned cleanly and same-commit collisions merge
/// `PortableCommitHistoryNote` deterministically (preserving earliest non-empty
/// `change_uid`, unioning & deduping `predecessors` and `attestations`, and
/// preserving non-`None` `provenance`/`cause`/`actor`).
pub fn merge_history_notes_refs(
    repo: &mut Repository,
    target_ref: &str,
    incoming_ref: &str,
    sig: Signature,
) -> Result<HistoryMergeReport, KineticError> {
    let Some(incoming_tip) = resolve_optional_ref(repo, incoming_ref)? else {
        let existing_tip = resolve_optional_ref(repo, target_ref)?;
        let existing_count = read_notes_map_for_tip(repo, existing_tip)?.len();
        return Ok(HistoryMergeReport {
            merged_entries: existing_count,
            combined_collisions: 0,
            notes_ref: target_ref.to_string(),
        });
    };
    let incoming_map = read_notes_map_for_tip(repo, Some(incoming_tip))?;

    for attempt in 0..MAX_CAS_RETRIES {
        let target_tip = resolve_optional_ref(repo, target_ref)?;
        let target_map = read_notes_map_for_tip(repo, target_tip)?;

        if target_tip == Some(incoming_tip) {
            return Ok(HistoryMergeReport {
                merged_entries: target_map.len(),
                combined_collisions: 0,
                notes_ref: target_ref.to_string(),
            });
        }

        if let Some(t) = target_tip {
            if is_commit_ancestor(repo, &incoming_tip, &t) {
                return Ok(HistoryMergeReport {
                    merged_entries: target_map.len(),
                    combined_collisions: 0,
                    notes_ref: target_ref.to_string(),
                });
            }
            if is_commit_ancestor(repo, &t, &incoming_tip) {
                match repo.refs_mut().update(target_ref, &incoming_tip, Some(&t)) {
                    Ok(()) => {
                        return Ok(HistoryMergeReport {
                            merged_entries: incoming_map.len(),
                            combined_collisions: 0,
                            notes_ref: target_ref.to_string(),
                        });
                    }
                    Err(RefsError::UpdateRejected { .. } | RefsError::LockFailed(_))
                        if attempt + 1 < MAX_CAS_RETRIES =>
                    {
                        std::thread::sleep(Duration::from_millis(2 * (attempt as u64 + 1)));
                        continue;
                    }
                    Err(err) => return Err(KineticError::Refs(err)),
                }
            }
        } else {
            match repo.refs_mut().update(target_ref, &incoming_tip, None) {
                Ok(()) => {
                    return Ok(HistoryMergeReport {
                        merged_entries: incoming_map.len(),
                        combined_collisions: 0,
                        notes_ref: target_ref.to_string(),
                    });
                }
                Err(RefsError::UpdateRejected { .. } | RefsError::LockFailed(_))
                    if attempt + 1 < MAX_CAS_RETRIES =>
                {
                    std::thread::sleep(Duration::from_millis(2 * (attempt as u64 + 1)));
                    continue;
                }
                Err(err) => return Err(KineticError::Refs(err)),
            }
        }

        let mut merged_map = target_map;
        let mut combined_collisions = 0usize;

        for (commit_hex, inc_blob_oid) in &incoming_map {
            match merged_map.get(commit_hex).copied() {
                None => {
                    merged_map.insert(commit_hex.clone(), *inc_blob_oid);
                }
                Some(tgt_blob_oid) if tgt_blob_oid == *inc_blob_oid => {}
                Some(tgt_blob_oid) => {
                    combined_collisions += 1;
                    let combined_blob = match (
                        read_note_blob(repo, &tgt_blob_oid),
                        read_note_blob(repo, inc_blob_oid),
                    ) {
                        (Some(base), Some(inc)) => {
                            let combined = merge_notes(&base, &inc);
                            write_note_blob(repo, &combined)?
                        }
                        (Some(_), None) => tgt_blob_oid,
                        (None, Some(_)) => *inc_blob_oid,
                        (None, None) => tgt_blob_oid,
                    };
                    merged_map.insert(commit_hex.clone(), combined_blob);
                }
            }
        }

        let tree_oid = write_notes_tree(repo, &merged_map)?;
        let mut parents = Vec::with_capacity(2);
        if let Some(t) = target_tip {
            parents.push(t);
        }
        if !parents.contains(&incoming_tip) {
            parents.push(incoming_tip);
        }
        let merge_commit_oid = put_notes_commit(
            repo,
            tree_oid,
            parents,
            &sig,
            "arks: merge portable kinetic history notes\n",
        )?;

        match repo
            .refs_mut()
            .update(target_ref, &merge_commit_oid, target_tip.as_ref())
        {
            Ok(()) => {
                return Ok(HistoryMergeReport {
                    merged_entries: merged_map.len(),
                    combined_collisions,
                    notes_ref: target_ref.to_string(),
                });
            }
            Err(RefsError::UpdateRejected { .. } | RefsError::LockFailed(_))
                if attempt + 1 < MAX_CAS_RETRIES =>
            {
                std::thread::sleep(Duration::from_millis(2 * (attempt as u64 + 1)));
            }
            Err(err) => return Err(KineticError::Refs(err)),
        }
    }

    Err(KineticError::InvalidOp(format!(
        "CAS contention merging {incoming_ref} into {target_ref} after {MAX_CAS_RETRIES} attempts"
    )))
}

/// Count valid per-commit notes currently stored under `refs/notes/arks/meta`.
pub fn count_history_notes(repo: &Repository) -> usize {
    let Ok(Some(tip)) = resolve_optional_ref(repo, HISTORY_NOTES_REF) else {
        return 0;
    };
    read_notes_map_for_tip(repo, Some(tip))
        .map(|m| m.len())
        .unwrap_or(0)
}

/// Reconstruct a `KineticEnvelope` from a `PortableCommitHistoryNote`.
pub(crate) fn envelope_from_history_note(
    commit_oid: &Oid,
    note: &PortableCommitHistoryNote,
    fallback_uid: impl FnOnce() -> ChangeUid,
) -> KineticEnvelope {
    let change_uid = ChangeUid::parse_flexible(&note.change_uid).unwrap_or_else(|_| fallback_uid());
    let cause = note
        .cause
        .as_deref()
        .and_then(MutationCause::parse_str)
        .unwrap_or(MutationCause::ExternalImport);
    let actor = note
        .actor
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            note.provenance
                .as_ref()
                .map(|p| p.actor_id.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "notes-import".to_string());

    let mut seen_preds = BTreeSet::new();
    let mut predecessors = Vec::with_capacity(note.predecessors.len());
    for old_oid in &note.predecessors {
        let trimmed = old_oid.trim();
        if !trimmed.is_empty() && seen_preds.insert(trimmed.to_string()) {
            predecessors.push(MutationEdge {
                old_commit_oid: trimmed.to_string(),
                cause,
                timestamp_ms: 0,
                actor: actor.clone(),
            });
        }
    }

    KineticEnvelope {
        commit_oid: commit_oid.to_hex(),
        change_uid,
        predecessors,
        conflict_ref: None,
        provenance: note.provenance.clone(),
        visibility: Visibility::Draft,
    }
}

fn persist_envelope_atomic(
    kstore: &KineticStore,
    envelope: &KineticEnvelope,
) -> Result<(), KineticError> {
    let bytes = serde_json::to_vec(envelope)?;
    let mdir = meta_dir(kstore.common_dir());
    let written_path =
        write_content_addressed_sharded(&mdir, &envelope.commit_oid, "json", &bytes)?;
    let legacy_flat = mdir.join(format!("{}.json", envelope.commit_oid));
    if legacy_flat != written_path && legacy_flat.is_file() {
        let _ = remove_file_if_exists(&legacy_flat);
    }
    Ok(())
}

fn load_all_local_envelopes(kstore: &KineticStore) -> Result<Vec<KineticEnvelope>, KineticError> {
    let dir = meta_dir(kstore.common_dir());
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut envelopes = Vec::new();
    for (_id, path) in list_object_files(&dir, "json")? {
        let Some(bytes) = read_file_if_exists_retrying(&path)? else {
            continue;
        };
        let env: KineticEnvelope = serde_json::from_slice(&bytes)?;
        envelopes.push(env);
    }
    envelopes.sort_by(|a, b| a.commit_oid.cmp(&b.commit_oid));
    Ok(envelopes)
}

fn collect_matching_attestations(
    env: &KineticEnvelope,
    all_attestations: &[VerificationAttestation],
) -> Vec<PortableAttestationSummary> {
    let change_key = env.change_uid.to_base32();
    let matched: Vec<&VerificationAttestation> = all_attestations
        .iter()
        .filter(|att| {
            let att_commit = att.commit_oid.trim();
            if att_commit.is_empty() {
                att.change_uid.eq_ignore_ascii_case(&change_key)
            } else {
                att_commit.eq_ignore_ascii_case(&env.commit_oid)
            }
        })
        .collect();
    dedup_attestation_summaries(matched)
}

fn dedup_attestation_summaries(
    attestations: Vec<&VerificationAttestation>,
) -> Vec<PortableAttestationSummary> {
    let mut seen: BTreeSet<(String, String, i32)> = BTreeSet::new();
    let mut out = Vec::new();
    for att in attestations {
        let key = (
            att.policy_id.clone(),
            att.stdout_digest.clone(),
            att.exit_code,
        );
        if seen.insert(key) {
            out.push(PortableAttestationSummary {
                policy_id: att.policy_id.clone(),
                exit_code: att.exit_code,
                stdout_digest: att.stdout_digest.clone(),
                timestamp_ms: att.timestamp_ms,
            });
        }
    }
    out
}

fn note_from_envelope(
    env: &KineticEnvelope,
    attestations: Vec<PortableAttestationSummary>,
) -> PortableCommitHistoryNote {
    let mut seen_preds = BTreeSet::new();
    let mut predecessors = Vec::with_capacity(env.predecessors.len());
    for edge in &env.predecessors {
        let trimmed = edge.old_commit_oid.trim();
        if !trimmed.is_empty() && seen_preds.insert(trimmed.to_string()) {
            predecessors.push(trimmed.to_string());
        }
    }
    let cause = env
        .predecessors
        .last()
        .map(|edge| edge.cause.as_str().to_string());
    let actor = env
        .predecessors
        .last()
        .map(|edge| edge.actor.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            env.provenance
                .as_ref()
                .map(|p| p.actor_id.clone())
                .filter(|s| !s.trim().is_empty())
        });

    PortableCommitHistoryNote {
        schema: HISTORY_NOTES_SCHEMA,
        change_uid: env.change_uid.to_base32(),
        predecessors,
        cause,
        actor,
        provenance: env.provenance.clone(),
        attestations,
    }
}

fn normalize_note(note: &PortableCommitHistoryNote) -> PortableCommitHistoryNote {
    let mut out = note.clone();
    if out.schema == 0 {
        out.schema = HISTORY_NOTES_SCHEMA;
    }
    out
}

fn merge_provenance_in_place(base: &mut ProvenanceHeader, incoming: &ProvenanceHeader) -> bool {
    let mut changed = false;
    if base.actor_id.trim().is_empty() && !incoming.actor_id.trim().is_empty() {
        base.actor_id = incoming.actor_id.clone();
        changed = true;
    }
    if base.session_id.is_none() && incoming.session_id.is_some() {
        base.session_id = incoming.session_id.clone();
        changed = true;
    }
    if base.task_ref.is_none() && incoming.task_ref.is_some() {
        base.task_ref = incoming.task_ref.clone();
        changed = true;
    }
    if base.intent_summary.is_none() && incoming.intent_summary.is_some() {
        base.intent_summary = incoming.intent_summary.clone();
        changed = true;
    }
    let mut seen: BTreeSet<String> = base.attestation_oids.iter().cloned().collect();
    for oid in &incoming.attestation_oids {
        if !oid.trim().is_empty() && seen.insert(oid.clone()) {
            base.attestation_oids.push(oid.clone());
            changed = true;
        }
    }
    changed
}

fn merge_notes(
    base: &PortableCommitHistoryNote,
    incoming: &PortableCommitHistoryNote,
) -> PortableCommitHistoryNote {
    let schema = base.schema.max(incoming.schema).max(HISTORY_NOTES_SCHEMA);

    let change_uid = if !base.change_uid.trim().is_empty() {
        base.change_uid.clone()
    } else {
        incoming.change_uid.clone()
    };

    let mut seen_preds = BTreeSet::new();
    let mut predecessors =
        Vec::with_capacity(base.predecessors.len() + incoming.predecessors.len());
    for p in base.predecessors.iter().chain(incoming.predecessors.iter()) {
        let trimmed = p.trim();
        if !trimmed.is_empty() && seen_preds.insert(trimmed.to_string()) {
            predecessors.push(trimmed.to_string());
        }
    }

    let cause = base
        .cause
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| incoming.cause.clone().filter(|s| !s.trim().is_empty()));

    let actor = base
        .actor
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| incoming.actor.clone().filter(|s| !s.trim().is_empty()));

    let provenance = match (&base.provenance, &incoming.provenance) {
        (Some(a), Some(b)) => {
            let mut merged = a.clone();
            let _ = merge_provenance_in_place(&mut merged, b);
            Some(merged)
        }
        (Some(a), None) => Some(a.clone()),
        (None, Some(b)) => Some(b.clone()),
        (None, None) => None,
    };

    let mut seen_atts: BTreeSet<(String, String, i32)> = BTreeSet::new();
    let mut attestations =
        Vec::with_capacity(base.attestations.len() + incoming.attestations.len());
    for att in base.attestations.iter().chain(incoming.attestations.iter()) {
        let key = (
            att.policy_id.clone(),
            att.stdout_digest.clone(),
            att.exit_code,
        );
        if seen_atts.insert(key) {
            attestations.push(att.clone());
        }
    }

    PortableCommitHistoryNote {
        schema,
        change_uid,
        predecessors,
        cause,
        actor,
        provenance,
        attestations,
    }
}

fn resolve_optional_ref(repo: &Repository, refname: &str) -> Result<Option<Oid>, KineticError> {
    match repo.refs().resolve(refname) {
        Ok(oid) => Ok(Some(oid)),
        Err(RefsError::NotFound(_)) => Ok(None),
        Err(err) => Err(KineticError::Refs(err)),
    }
}

fn read_note_blob(repo: &Repository, blob_oid: &Oid) -> Option<PortableCommitHistoryNote> {
    let raw = repo.get_object(blob_oid).ok()?;
    if raw.kind != ObjectKind::Blob {
        return None;
    }
    let note: PortableCommitHistoryNote = serde_json::from_slice(&raw.payload).ok()?;
    if note.schema == 0 || note.schema > HISTORY_NOTES_SCHEMA {
        return None;
    }
    Some(note)
}

fn write_note_blob(
    repo: &mut Repository,
    note: &PortableCommitHistoryNote,
) -> Result<Oid, KineticError> {
    let mut bytes = serde_json::to_vec(note)?;
    bytes.push(b'\n');
    let format = repo.object_format();
    let oid = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Blob, bytes))?;
    Ok(oid)
}

fn put_notes_commit(
    repo: &mut Repository,
    tree_oid: Oid,
    parents: Vec<Oid>,
    sig: &Signature,
    message: &str,
) -> Result<Oid, KineticError> {
    let commit = Commit {
        tree: tree_oid,
        parents,
        author: sig.clone(),
        committer: sig.clone(),
        gpgsig: None,
        message: message.to_string(),
    };
    let payload = commit.encode()?;
    let format = repo.object_format();
    let oid = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Commit, payload))?;
    Ok(oid)
}

fn find_note_blob_in_tree(repo: &Repository, tree_oid: &Oid, remaining_hex: &str) -> Option<Oid> {
    let raw = repo.get_object(tree_oid).ok()?;
    if raw.kind != ObjectKind::Tree {
        return None;
    }
    let remaining_bytes = remaining_hex.as_bytes();
    let mut found_blob: Option<Oid> = None;
    let mut matching_subtrees: Vec<(Oid, usize)> = Vec::new();

    let visit_res = Tree::visit_raw(&raw.payload, repo.oid_kind(), |mode, name, oid| {
        if found_blob.is_some() {
            return;
        }
        if !mode.is_tree() {
            if name.len() == remaining_bytes.len() && name.eq_ignore_ascii_case(remaining_bytes) {
                found_blob = Some(oid);
            }
        } else if !name.is_empty()
            && name.len() < remaining_bytes.len()
            && name.iter().all(|b| b.is_ascii_hexdigit())
            && remaining_bytes[..name.len()].eq_ignore_ascii_case(name)
        {
            matching_subtrees.push((oid, name.len()));
        }
    });
    if visit_res.is_err() {
        return None;
    }
    if found_blob.is_some() {
        return found_blob;
    }
    for (sub_oid, consumed) in matching_subtrees {
        if let Some(blob) = find_note_blob_in_tree(repo, &sub_oid, &remaining_hex[consumed..]) {
            return Some(blob);
        }
    }
    None
}

fn read_notes_map_for_tip(
    repo: &Repository,
    tip: Option<Oid>,
) -> Result<BTreeMap<String, Oid>, KineticError> {
    let Some(tip_oid) = tip else {
        return Ok(BTreeMap::new());
    };
    let raw_commit = repo.get_object(&tip_oid)?;
    if raw_commit.kind != ObjectKind::Commit {
        return Err(KineticError::InvalidFormat(format!(
            "notes tip {} is not a commit",
            tip_oid.to_hex()
        )));
    }
    let commit = Commit::decode(&raw_commit.payload)?;
    let expected_hex_len = repo.oid_kind().digest_len() * 2;
    let mut out = BTreeMap::new();
    collect_notes_tree(repo, &commit.tree, "", expected_hex_len, &mut out)?;
    Ok(out)
}

fn collect_notes_tree(
    repo: &Repository,
    tree_oid: &Oid,
    prefix: &str,
    expected_hex_len: usize,
    out: &mut BTreeMap<String, Oid>,
) -> Result<(), KineticError> {
    let raw = repo.get_object(tree_oid)?;
    if raw.kind != ObjectKind::Tree {
        return Ok(());
    }
    let tree = Tree::decode(&raw.payload, repo.oid_kind())?;
    for entry in tree.entries {
        if entry.mode.is_tree() {
            if !entry.name.is_empty()
                && entry.name.bytes().all(|b| b.is_ascii_hexdigit())
                && prefix.len() + entry.name.len() < expected_hex_len
            {
                let mut next_prefix = String::with_capacity(prefix.len() + entry.name.len());
                next_prefix.push_str(prefix);
                next_prefix.push_str(&entry.name.to_ascii_lowercase());
                collect_notes_tree(repo, &entry.oid, &next_prefix, expected_hex_len, out)?;
            }
        } else if prefix.len() + entry.name.len() == expected_hex_len
            && entry.name.bytes().all(|b| b.is_ascii_hexdigit())
        {
            let mut full_hex = String::with_capacity(expected_hex_len);
            full_hex.push_str(prefix);
            full_hex.push_str(&entry.name.to_ascii_lowercase());
            if Oid::from_hex(&full_hex).is_ok() {
                out.insert(full_hex, entry.oid);
            }
        }
    }
    Ok(())
}

fn fanout_depth_for_count(count: usize, hex_len: usize) -> usize {
    if count <= FANOUT_FLAT_LIMIT {
        return 0;
    }
    let mut depth = 1usize;
    let mut capacity = FANOUT_FLAT_LIMIT.saturating_mul(256);
    while count > capacity && (depth + 1) * 2 < hex_len {
        depth += 1;
        capacity = capacity.saturating_mul(256);
    }
    depth
}

fn write_notes_tree(
    repo: &mut Repository,
    entries: &BTreeMap<String, Oid>,
) -> Result<Oid, KineticError> {
    let hex_len = repo.oid_kind().digest_len() * 2;
    let depth = fanout_depth_for_count(entries.len(), hex_len);
    let items: Vec<(&str, Oid)> = entries.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    write_notes_subtree(repo, &items, depth)
}

fn write_notes_subtree(
    repo: &mut Repository,
    items: &[(&str, Oid)],
    depth: usize,
) -> Result<Oid, KineticError> {
    let format = repo.object_format();
    if depth == 0 {
        let tree_entries: Vec<TreeEntry> = items
            .iter()
            .map(|(name, oid)| TreeEntry {
                mode: TreeMode::File,
                name: (*name).to_string(),
                oid: *oid,
            })
            .collect();
        let payload = Tree::new(tree_entries)?.encode()?;
        let tree_oid = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Tree, payload))?;
        return Ok(tree_oid);
    }

    let mut buckets: BTreeMap<&str, Vec<(&str, Oid)>> = BTreeMap::new();
    let mut direct_entries: Vec<TreeEntry> = Vec::new();
    for &(suffix, oid) in items {
        if suffix.len() > 2 {
            buckets
                .entry(&suffix[..2])
                .or_default()
                .push((&suffix[2..], oid));
        } else {
            direct_entries.push(TreeEntry {
                mode: TreeMode::File,
                name: suffix.to_string(),
                oid,
            });
        }
    }

    let mut tree_entries = Vec::with_capacity(buckets.len() + direct_entries.len());
    tree_entries.extend(direct_entries);
    for (prefix, group) in buckets {
        let sub_oid = write_notes_subtree(repo, &group, depth - 1)?;
        tree_entries.push(TreeEntry {
            mode: TreeMode::Tree,
            name: prefix.to_string(),
            oid: sub_oid,
        });
    }
    let payload = Tree::new(tree_entries)?.encode()?;
    let tree_oid = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Tree, payload))?;
    Ok(tree_oid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attest::{AttestationSpec, record_attestation};
    use crate::envelope::ActorKind;
    use crate::format::{resolve_object_path, sharded_object_path};
    use crate::store::KineticCommitSpec;
    use arks_hash::ObjectFormat;
    use std::fs;
    use std::path::Path;
    use std::process::Command;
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

    fn sig(ts: i64) -> Signature {
        Signature {
            name: "Notes Tester".into(),
            email: "notes@example.com".into(),
            timestamp: ts,
            timezone: "+0000".into(),
        }
    }

    fn put_commit(repo: &mut Repository, msg: &str, parent: Option<Oid>, ts: i64) -> Oid {
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, msg.as_bytes()),
            )
            .unwrap();
        let tree_payload = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "file.txt".into(),
            oid: blob,
        }])
        .unwrap()
        .encode()
        .unwrap();
        let tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree_payload),
            )
            .unwrap();
        let payload = Commit {
            tree,
            parents: parent.into_iter().collect(),
            author: sig(ts),
            committer: sig(ts),
            gpgsig: None,
            message: msg.to_string(),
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

    fn run_git(dir: &Path, args: &[&str]) -> Option<std::process::Output> {
        Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .ok()
    }

    #[test]
    fn flat_notes_read_write_and_stock_git_interop() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let c1 = put_commit(&mut repo, "first commit\n", None, 100);
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();

        assert_eq!(count_history_notes(&repo), 0);
        assert!(read_commit_history_note(&repo, &c1).is_none());

        let uid = ChangeUid::generate();
        let note = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: uid.to_base32(),
            predecessors: vec!["1111111111111111111111111111111111111111".into()],
            cause: Some("amend".into()),
            actor: Some("alice".into()),
            provenance: Some(ProvenanceHeader {
                actor_kind: ActorKind::Agent,
                actor_id: "agent-1".into(),
                session_id: Some("sess-42".into()),
                task_ref: Some("PR-3.5".into()),
                intent_summary: Some("canonical layout".into()),
                attestation_oids: vec!["att-1".into()],
            }),
            attestations: vec![PortableAttestationSummary {
                policy_id: "ci-unit".into(),
                exit_code: 0,
                stdout_digest: "sha256:abcd".into(),
                timestamp_ms: 1_700_000_000_000,
            }],
        };

        let tip1 = write_commit_history_note(&mut repo, &c1, &note, sig(101)).unwrap();
        // Idempotent second write returns identical tip.
        let tip2 = write_commit_history_note(&mut repo, &c1, &note, sig(102)).unwrap();
        assert_eq!(tip1, tip2);
        assert_eq!(count_history_notes(&repo), 1);
        assert_eq!(read_commit_history_note(&repo, &c1), Some(note.clone()));

        // Verify real stock `git notes --ref=arks/meta show` + `git fsck --full --strict`.
        if let Some(out) = run_git(
            dir.path(),
            &["notes", "--ref=arks/meta", "show", &c1.to_hex()],
        ) {
            assert!(
                out.status.success(),
                "stock git notes show failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let parsed: PortableCommitHistoryNote =
                serde_json::from_slice(&out.stdout).expect("valid JSON from git notes show");
            assert_eq!(parsed, note);
        }
        if let Some(out) = run_git(dir.path(), &["fsck", "--full", "--strict"]) {
            assert!(
                out.status.success(),
                "git fsck failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn fanout_notes_over_256_entries_and_non_hex_helpers_ignored() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let mut commits = Vec::with_capacity(270);
        let mut prev = None;
        for i in 0..270usize {
            let c = put_commit(&mut repo, &format!("commit {i}\n"), prev, 1000 + i as i64);
            let env = KineticEnvelope::new_draft(&c, ChangeUid::generate());
            kstore.put_envelope(&env).unwrap();
            commits.push((c, env.change_uid));
            prev = Some(c);
        }
        if let Some((last, _)) = commits.last() {
            repo.refs_mut()
                .update("refs/heads/main", last, None)
                .unwrap();
        }

        let report = export_kinetic_history_to_notes(&mut repo, &kstore, sig(2000)).unwrap();
        assert_eq!(report.exported, 270);
        assert_eq!(report.total_notes, 270);
        assert_eq!(report.notes_ref, HISTORY_NOTES_REF);
        assert_eq!(count_history_notes(&repo), 270);

        // Verify root notes tree uses 2-hex-char fan-out subtrees (> 256 entries).
        let tip = repo.refs().resolve(HISTORY_NOTES_REF).unwrap();
        let tip_commit = Commit::decode(&repo.get_object(&tip).unwrap().payload).unwrap();
        let root_tree = Tree::decode(
            &repo.get_object(&tip_commit.tree).unwrap().payload,
            repo.oid_kind(),
        )
        .unwrap();
        assert!(
            root_tree
                .entries
                .iter()
                .all(|e| e.mode.is_tree() && e.name.len() == 2)
        );

        // Every single note reads back accurately via targeted fan-out lookup.
        for (c, uid) in &commits {
            let loaded = read_commit_history_note(&repo, c).expect("fan-out note must load");
            assert_eq!(loaded.change_uid, uid.to_base32());
        }

        // Verify stock `git notes --ref=arks/meta show` & `git fsck --full --strict` on fanout tree!
        if let Some((sample_c, sample_uid)) = commits.get(123) {
            if let Some(out) = run_git(
                dir.path(),
                &["notes", "--ref=arks/meta", "show", &sample_c.to_hex()],
            ) {
                assert!(
                    out.status.success(),
                    "stock git notes show failed on fanout tree: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                let parsed: PortableCommitHistoryNote =
                    serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(parsed.change_uid, sample_uid.to_base32());
            }
        }
        if let Some(out) = run_git(dir.path(), &["fsck", "--full", "--strict"]) {
            assert!(
                out.status.success(),
                "git fsck failed on fanout notes tree: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        // Manually craft a 2-level fanout tree (`ab/cd/<36-hex>`) with non-hex helper entries
        // and confirm both targeted lookup and full map walk ignore helpers cleanly.
        let target_c = commits[0].0;
        let hex = target_c.to_hex();
        let deep_note = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: commits[0].1.to_base32(),
            predecessors: vec![],
            cause: Some("rebase".into()),
            actor: Some("bot".into()),
            provenance: None,
            attestations: vec![],
        };
        let note_blob = write_note_blob(&mut repo, &deep_note).unwrap();
        let helper_blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"doc"),
            )
            .unwrap();
        let leaf_tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![
                        TreeEntry {
                            mode: TreeMode::File,
                            name: hex[4..].to_string(),
                            oid: note_blob,
                        },
                        TreeEntry {
                            mode: TreeMode::File,
                            name: "README.txt".into(),
                            oid: helper_blob,
                        },
                    ])
                    .unwrap()
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        let mid_tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![TreeEntry {
                        mode: TreeMode::Tree,
                        name: hex[2..4].to_string(),
                        oid: leaf_tree,
                    }])
                    .unwrap()
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        let non_hex_dir = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![TreeEntry {
                        mode: TreeMode::File,
                        name: "meta.txt".into(),
                        oid: helper_blob,
                    }])
                    .unwrap()
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        let top_tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![
                        TreeEntry {
                            mode: TreeMode::Tree,
                            name: hex[..2].to_string(),
                            oid: mid_tree,
                        },
                        TreeEntry {
                            mode: TreeMode::Tree,
                            name: "helpers".into(),
                            oid: non_hex_dir,
                        },
                        TreeEntry {
                            mode: TreeMode::File,
                            name: "NOTICE".into(),
                            oid: helper_blob,
                        },
                    ])
                    .unwrap()
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        let deep_commit =
            put_notes_commit(&mut repo, top_tree, vec![tip], &sig(2001), "deep\n").unwrap();
        repo.refs_mut()
            .update(HISTORY_NOTES_REF, &deep_commit, Some(&tip))
            .unwrap();

        assert_eq!(count_history_notes(&repo), 1);
        assert_eq!(read_commit_history_note(&repo, &target_c), Some(deep_note));
    }

    #[test]
    fn export_import_roundtrip_and_load_or_synthesize_from_notes() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let blob = repo
            .store_mut()
            .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, b"v1"))
            .unwrap();
        let tree_payload = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "a.txt".into(),
            oid: blob,
        }])
        .unwrap()
        .encode()
        .unwrap();
        let tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree_payload),
            )
            .unwrap();

        let uid1 = ChangeUid::generate();
        let pred_hex = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
        let prov1 = ProvenanceHeader {
            actor_kind: ActorKind::Agent,
            actor_id: "lane-3.5-a".into(),
            session_id: Some("s-1".into()),
            task_ref: Some("TASK-1".into()),
            intent_summary: Some("portable notes".into()),
            attestation_oids: vec![],
        };
        // Commit WITHOUT Arks-Change-Id trailer to prove recovery comes strictly from notes!
        let (c1, _) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: tree,
                    parents: vec![],
                    author: sig(500),
                    committer: sig(500),
                    message: "no trailer commit\n".into(),
                    change_uid: uid1,
                    predecessors: vec![MutationEdge {
                        old_commit_oid: pred_hex.clone(),
                        cause: MutationCause::Amend,
                        timestamp_ms: 1234,
                        actor: "alice".into(),
                    }],
                    conflict_manifest: None,
                    provenance: Some(prov1.clone()),
                    visibility: Visibility::Public,
                    emit_change_id_trailer: false,
                },
            )
            .unwrap();

        let att = record_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: uid1.to_base32(),
                commit_oid: c1.to_hex(),
                tree_oid: tree.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: "sha256:9999".into(),
                policy_id: "unit-suite".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();

        let exp1 = export_kinetic_history_to_notes(&mut repo, &kstore, sig(501)).unwrap();
        assert_eq!(exp1.exported, 1);
        assert_eq!(exp1.total_notes, 1);
        let note = read_commit_history_note(&repo, &c1).unwrap();
        assert_eq!(note.change_uid, uid1.to_base32());
        assert_eq!(note.predecessors, vec![pred_hex.clone()]);
        assert_eq!(note.cause.as_deref(), Some("amend"));
        assert_eq!(note.actor.as_deref(), Some("alice"));
        assert_eq!(note.provenance, Some(prov1.clone()));
        assert_eq!(note.attestations.len(), 1);
        assert_eq!(note.attestations[0].policy_id, att.policy_id);

        // Idempotent re-export produces 0 changes.
        let exp2 = export_kinetic_history_to_notes(&mut repo, &kstore, sig(502)).unwrap();
        assert_eq!(exp2.exported, 0);
        assert_eq!(exp2.total_notes, 1);

        // Remove local `arks/kinetic/meta/<xx>/<rest>.json` to simulate a fresh clone with notes fetched.
        let meta_file =
            resolve_object_path(&meta_dir(repo.common_dir()), &c1.to_hex(), "json").unwrap();
        assert_eq!(
            meta_file,
            sharded_object_path(&meta_dir(repo.common_dir()), &c1.to_hex(), "json").unwrap()
        );
        fs::remove_file(&meta_file).unwrap();
        assert!(kstore.get_envelope(&c1).unwrap().is_none());

        // `load_or_synthesize_envelope` / `get_or_synth_envelope` MUST read `refs/notes/arks/meta`
        // BEFORE falling back to trailer or synthetic hash!
        let synth = kstore.load_or_synthesize_envelope(&repo, &c1).unwrap();
        assert_eq!(synth.change_uid, uid1);
        assert_eq!(synth.predecessors.len(), 1);
        assert_eq!(synth.predecessors[0].old_commit_oid, pred_hex);
        assert_eq!(synth.predecessors[0].cause, MutationCause::Amend);
        assert_eq!(synth.provenance, Some(prov1.clone()));

        // Also verify 32-char hex `change_uid` in a note parses cleanly in `load_or_synthesize_envelope`.
        let c2 = put_commit(&mut repo, "hex uid commit\n", Some(c1), 505);
        let hex_uid = ChangeUid::from_bytes([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ]);
        let hex_note = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: "0123456789abcdeffedcba9876543210".into(),
            predecessors: vec![c1.to_hex()],
            cause: Some("rebase".into()),
            actor: Some("bob".into()),
            provenance: None,
            attestations: vec![],
        };
        write_commit_history_note(&mut repo, &c2, &hex_note, sig(506)).unwrap();
        let synth_hex = kstore.load_or_synthesize_envelope(&repo, &c2).unwrap();
        assert_eq!(synth_hex.change_uid, hex_uid);
        assert_eq!(synth_hex.predecessors.len(), 1);
        assert_eq!(synth_hex.predecessors[0].old_commit_oid, c1.to_hex());

        // Import notes back into local `arks/kinetic/meta/`.
        let imp1 = import_kinetic_history_from_notes(&repo, &kstore).unwrap();
        assert_eq!(imp1.imported, 2);
        assert_eq!(imp1.skipped_existing, 0);
        assert_eq!(imp1.total_notes, 2);
        let restored = kstore.get_envelope(&c1).unwrap().unwrap();
        assert_eq!(restored.change_uid, uid1);
        assert_eq!(restored.provenance, Some(prov1));

        // Re-import is idempotent (all skipped).
        let imp2 = import_kinetic_history_from_notes(&repo, &kstore).unwrap();
        assert_eq!(imp2.imported, 0);
        assert_eq!(imp2.skipped_existing, 2);

        // Existing local envelope with a `conflict_ref` merges missing note predecessors
        // WITHOUT losing `conflict_ref`!
        let c3 = put_commit(&mut repo, "local conflict commit\n", Some(c2), 510);
        let uid3 = ChangeUid::generate();
        let local_conf = KineticEnvelope {
            commit_oid: c3.to_hex(),
            change_uid: uid3,
            predecessors: vec![],
            conflict_ref: Some("deadbeefconflictmanifest".into()),
            provenance: None,
            visibility: Visibility::Draft,
        };
        kstore.put_envelope(&local_conf).unwrap();
        let c3_note = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: uid3.to_base32(),
            predecessors: vec![c2.to_hex()],
            cause: Some("restack".into()),
            actor: Some("carol".into()),
            provenance: Some(ProvenanceHeader {
                actor_kind: ActorKind::Human,
                actor_id: "carol".into(),
                session_id: None,
                task_ref: Some("T-9".into()),
                intent_summary: None,
                attestation_oids: vec![],
            }),
            attestations: vec![],
        };
        write_commit_history_note(&mut repo, &c3, &c3_note, sig(511)).unwrap();

        let imp3 = import_kinetic_history_from_notes(&repo, &kstore).unwrap();
        assert_eq!(imp3.imported, 1);
        assert_eq!(imp3.skipped_existing, 2);
        let merged_local = kstore.get_envelope(&c3).unwrap().unwrap();
        assert_eq!(
            merged_local.conflict_ref.as_deref(),
            Some("deadbeefconflictmanifest"),
            "import must preserve existing local conflict_ref"
        );
        assert_eq!(merged_local.predecessors.len(), 1);
        assert_eq!(merged_local.predecessors[0].old_commit_oid, c2.to_hex());
        assert_eq!(
            merged_local
                .provenance
                .as_ref()
                .and_then(|p| p.task_ref.as_deref()),
            Some("T-9")
        );
    }

    #[test]
    fn merge_history_notes_refs_divergent_three_way_with_collision_union() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());

        let c_a = put_commit(&mut repo, "A\n", None, 10);
        let c_b = put_commit(&mut repo, "B\n", Some(c_a), 20);
        let c_shared = put_commit(&mut repo, "Shared\n", Some(c_b), 30);
        repo.refs_mut()
            .update("refs/heads/main", &c_shared, None)
            .unwrap();

        let uid_a = ChangeUid::generate();
        let uid_b = ChangeUid::generate();
        let uid_shared_target = ChangeUid::generate();
        let uid_shared_incoming = ChangeUid::generate();

        // Populate target ref (`refs/notes/arks/meta`) with c_a and c_shared.
        let note_a = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: uid_a.to_base32(),
            predecessors: vec![],
            cause: Some("create".into()),
            actor: Some("alice".into()),
            provenance: None,
            attestations: vec![],
        };
        let note_shared_tgt = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: uid_shared_target.to_base32(),
            predecessors: vec![c_a.to_hex()],
            cause: Some("amend".into()),
            actor: None,
            provenance: Some(ProvenanceHeader {
                actor_kind: ActorKind::Agent,
                actor_id: "agent-a".into(),
                session_id: Some("sess-a".into()),
                task_ref: None,
                intent_summary: None,
                attestation_oids: vec!["att-a".into()],
            }),
            attestations: vec![
                PortableAttestationSummary {
                    policy_id: "lint".into(),
                    exit_code: 0,
                    stdout_digest: "sha256:111".into(),
                    timestamp_ms: 100,
                },
                PortableAttestationSummary {
                    policy_id: "unit".into(),
                    exit_code: 0,
                    stdout_digest: "sha256:222".into(),
                    timestamp_ms: 101,
                },
            ],
        };
        write_commit_history_note(&mut repo, &c_a, &note_a, sig(100)).unwrap();
        let target_tip =
            write_commit_history_note(&mut repo, &c_shared, &note_shared_tgt, sig(101)).unwrap();

        // Build an independent divergent incoming ref (`refs/notes/arks/incoming`) with c_b + c_shared.
        let incoming_ref = "refs/notes/arks/incoming";
        let note_b = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: uid_b.to_base32(),
            predecessors: vec![],
            cause: Some("create".into()),
            actor: Some("bob".into()),
            provenance: None,
            attestations: vec![],
        };
        let note_shared_inc = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: uid_shared_incoming.to_base32(),
            predecessors: vec![c_a.to_hex(), c_b.to_hex()],
            cause: Some("rebase".into()),
            actor: Some("bob".into()),
            provenance: Some(ProvenanceHeader {
                actor_kind: ActorKind::Agent,
                actor_id: "agent-b".into(),
                session_id: None,
                task_ref: Some("TASK-42".into()),
                intent_summary: Some("merge test".into()),
                attestation_oids: vec!["att-a".into(), "att-b".into()],
            }),
            attestations: vec![
                // Exact duplicate of (policy_id, stdout_digest, exit_code) -> must dedup!
                PortableAttestationSummary {
                    policy_id: "lint".into(),
                    exit_code: 0,
                    stdout_digest: "sha256:111".into(),
                    timestamp_ms: 200,
                },
                // Distinct attestation -> must be unioned!
                PortableAttestationSummary {
                    policy_id: "integration".into(),
                    exit_code: 0,
                    stdout_digest: "sha256:333".into(),
                    timestamp_ms: 201,
                },
            ],
        };
        let mut inc_map = BTreeMap::new();
        inc_map.insert(c_b.to_hex(), write_note_blob(&mut repo, &note_b).unwrap());
        inc_map.insert(
            c_shared.to_hex(),
            write_note_blob(&mut repo, &note_shared_inc).unwrap(),
        );
        let inc_tree = write_notes_tree(&mut repo, &inc_map).unwrap();
        let inc_tip =
            put_notes_commit(&mut repo, inc_tree, vec![], &sig(200), "incoming\n").unwrap();
        repo.refs_mut()
            .update(incoming_ref, &inc_tip, None)
            .unwrap();

        let report =
            merge_history_notes_refs(&mut repo, HISTORY_NOTES_REF, incoming_ref, sig(300)).unwrap();
        assert_eq!(report.merged_entries, 3);
        assert_eq!(report.combined_collisions, 1);
        assert_eq!(report.notes_ref, HISTORY_NOTES_REF);

        // Verify merge commit records both parents cleanly.
        let merged_tip = repo.refs().resolve(HISTORY_NOTES_REF).unwrap();
        let merged_commit = Commit::decode(&repo.get_object(&merged_tip).unwrap().payload).unwrap();
        assert_eq!(merged_commit.parents, vec![target_tip, inc_tip]);

        assert_eq!(read_commit_history_note(&repo, &c_a), Some(note_a));
        assert_eq!(read_commit_history_note(&repo, &c_b), Some(note_b));

        let merged_shared = read_commit_history_note(&repo, &c_shared).unwrap();
        // Preserves earliest non-empty change_uid (target).
        assert_eq!(merged_shared.change_uid, uid_shared_target.to_base32());
        // Unions & dedups predecessors preserving order.
        assert_eq!(merged_shared.predecessors, vec![c_a.to_hex(), c_b.to_hex()]);
        // Preserves non-None cause (target) and fills missing actor (incoming).
        assert_eq!(merged_shared.cause.as_deref(), Some("amend"));
        assert_eq!(merged_shared.actor.as_deref(), Some("bob"));
        // Merges complementary provenance fields cleanly.
        let prov = merged_shared.provenance.unwrap();
        assert_eq!(prov.session_id.as_deref(), Some("sess-a"));
        assert_eq!(prov.task_ref.as_deref(), Some("TASK-42"));
        assert_eq!(prov.intent_summary.as_deref(), Some("merge test"));
        assert_eq!(prov.attestation_oids, vec!["att-a", "att-b"]);
        // Unions & dedups attestations by (policy_id, stdout_digest, exit_code).
        assert_eq!(merged_shared.attestations.len(), 3);
        let policy_ids: Vec<&str> = merged_shared
            .attestations
            .iter()
            .map(|a| a.policy_id.as_str())
            .collect();
        assert_eq!(policy_ids, vec!["lint", "unit", "integration"]);

        if let Some(out) = run_git(dir.path(), &["fsck", "--full", "--strict"]) {
            assert!(
                out.status.success(),
                "git fsck failed after 3-way notes merge: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn mirror_envelope_to_notes_attaches_attestations_and_unions_on_remirror() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let c1 = put_commit(&mut repo, "mirror me\n", None, 400);
        let uid = ChangeUid::generate();
        let env = KineticEnvelope::new_draft(&c1, uid);
        kstore.put_envelope(&env).unwrap();

        mirror_envelope_to_notes(&mut repo, &kstore, &env, sig(401)).unwrap();
        let first = read_commit_history_note(&repo, &c1).unwrap();
        assert_eq!(first.change_uid, uid.to_base32());
        assert!(first.attestations.is_empty());

        record_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: uid.to_base32(),
                commit_oid: c1.to_hex(),
                tree_oid: "0000000000000000000000000000000000000000".into(),
                command: vec!["cargo".into(), "clippy".into()],
                exit_code: 0,
                stdout_digest: "sha256:clippy-ok".into(),
                policy_id: "clippy".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();

        mirror_envelope_to_notes(&mut repo, &kstore, &env, sig(402)).unwrap();
        let second = read_commit_history_note(&repo, &c1).unwrap();
        assert_eq!(second.attestations.len(), 1);
        assert_eq!(second.attestations[0].policy_id, "clippy");
    }

    #[test]
    fn merge_history_notes_refs_handles_ancestor_noop_fast_forward_and_diverged() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());

        let c1 = put_commit(&mut repo, "c1\n", None, 100);
        let c2 = put_commit(&mut repo, "c2\n", Some(c1), 110);
        let c3 = put_commit(&mut repo, "c3\n", Some(c1), 120);

        let note1 = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: ChangeUid::generate().to_base32(),
            predecessors: vec![],
            cause: Some("create".into()),
            actor: Some("alice".into()),
            provenance: None,
            attestations: vec![],
        };
        let note2 = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: ChangeUid::generate().to_base32(),
            predecessors: vec![],
            cause: Some("create".into()),
            actor: Some("bob".into()),
            provenance: None,
            attestations: vec![],
        };
        let note3 = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: ChangeUid::generate().to_base32(),
            predecessors: vec![],
            cause: Some("create".into()),
            actor: Some("carol".into()),
            provenance: None,
            attestations: vec![],
        };

        let b1 = write_note_blob(&mut repo, &note1).unwrap();
        let b2 = write_note_blob(&mut repo, &note2).unwrap();
        let b3 = write_note_blob(&mut repo, &note3).unwrap();

        let mut base_map = BTreeMap::new();
        base_map.insert(c1.to_hex(), b1);
        let base_tree = write_notes_tree(&mut repo, &base_map).unwrap();
        let base_tip = put_notes_commit(&mut repo, base_tree, vec![], &sig(200), "base\n").unwrap();

        let mut ahead_map = base_map.clone();
        ahead_map.insert(c2.to_hex(), b2);
        let ahead_tree = write_notes_tree(&mut repo, &ahead_map).unwrap();
        let ahead_tip =
            put_notes_commit(&mut repo, ahead_tree, vec![base_tip], &sig(210), "ahead\n").unwrap();

        let mut div_map = base_map;
        div_map.insert(c3.to_hex(), b3);
        let div_tree = write_notes_tree(&mut repo, &div_map).unwrap();
        let div_tip =
            put_notes_commit(&mut repo, div_tree, vec![base_tip], &sig(220), "diverged\n").unwrap();

        // Direct checks on `is_commit_ancestor`.
        assert!(is_commit_ancestor(&repo, &base_tip, &base_tip));
        assert!(is_commit_ancestor(&repo, &base_tip, &ahead_tip));
        assert!(!is_commit_ancestor(&repo, &ahead_tip, &base_tip));
        assert!(!is_commit_ancestor(&repo, &ahead_tip, &div_tip));
        assert!(!is_commit_ancestor(&repo, &div_tip, &ahead_tip));

        let incoming_ref = "refs/notes/arks/incoming";

        // (a) `incoming` is an ancestor of `target` -> no-op, tip unchanged, no merge commit.
        repo.refs_mut()
            .update(HISTORY_NOTES_REF, &ahead_tip, None)
            .unwrap();
        repo.refs_mut()
            .update(incoming_ref, &base_tip, None)
            .unwrap();
        let noop_report =
            merge_history_notes_refs(&mut repo, HISTORY_NOTES_REF, incoming_ref, sig(300)).unwrap();
        assert_eq!(noop_report.merged_entries, 2);
        assert_eq!(noop_report.combined_collisions, 0);
        assert_eq!(repo.refs().resolve(HISTORY_NOTES_REF).unwrap(), ahead_tip);

        // (b) `target` is an ancestor of `incoming` -> CAS fast-forward directly to `incoming_tip`.
        repo.refs_mut()
            .update(HISTORY_NOTES_REF, &base_tip, Some(&ahead_tip))
            .unwrap();
        repo.refs_mut()
            .update(incoming_ref, &ahead_tip, Some(&base_tip))
            .unwrap();
        let ff_report =
            merge_history_notes_refs(&mut repo, HISTORY_NOTES_REF, incoming_ref, sig(310)).unwrap();
        assert_eq!(ff_report.merged_entries, 2);
        assert_eq!(ff_report.combined_collisions, 0);
        let ff_tip = repo.refs().resolve(HISTORY_NOTES_REF).unwrap();
        assert_eq!(ff_tip, ahead_tip);
        let ff_commit = Commit::decode(&repo.get_object(&ff_tip).unwrap().payload).unwrap();
        assert_eq!(ff_commit.parents, vec![base_tip]);

        // (c) Genuinely diverged tips -> 2-parent merge commit combining notes cleanly.
        repo.refs_mut()
            .update(incoming_ref, &div_tip, Some(&ahead_tip))
            .unwrap();
        let div_report =
            merge_history_notes_refs(&mut repo, HISTORY_NOTES_REF, incoming_ref, sig(320)).unwrap();
        assert_eq!(div_report.merged_entries, 3);
        assert_eq!(div_report.combined_collisions, 0);
        let merged_tip = repo.refs().resolve(HISTORY_NOTES_REF).unwrap();
        assert_ne!(merged_tip, ahead_tip);
        assert_ne!(merged_tip, div_tip);
        let merged_commit = Commit::decode(&repo.get_object(&merged_tip).unwrap().payload).unwrap();
        assert_eq!(merged_commit.parents, vec![ahead_tip, div_tip]);
        assert!(is_commit_ancestor(&repo, &base_tip, &merged_tip));
        assert!(is_commit_ancestor(&repo, &ahead_tip, &merged_tip));
        assert!(is_commit_ancestor(&repo, &div_tip, &merged_tip));
        assert_eq!(read_commit_history_note(&repo, &c1), Some(note1));
        assert_eq!(read_commit_history_note(&repo, &c2), Some(note2));
        assert_eq!(read_commit_history_note(&repo, &c3), Some(note3));
    }

    #[test]
    fn attestation_binding_does_not_copy_c1_attestation_onto_amended_c2() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let shared_uid = ChangeUid::generate();
        let c1 = put_commit(&mut repo, "v1\n", None, 500);
        let c2 = put_commit(&mut repo, "v2 amended\n", None, 510);
        let env1 = KineticEnvelope::new_draft(&c1, shared_uid);
        let mut env2 = KineticEnvelope::new_draft(&c2, shared_uid);
        env2.predecessors.push(MutationEdge {
            old_commit_oid: c1.to_hex(),
            cause: MutationCause::Amend,
            timestamp_ms: 510_000,
            actor: "alice".into(),
        });
        kstore.put_envelope(&env1).unwrap();
        kstore.put_envelope(&env2).unwrap();

        // Passing attestation bound strictly to C1 (same ChangeUid as amended C2).
        record_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: shared_uid.to_base32(),
                commit_oid: c1.to_hex(),
                tree_oid: "0000000000000000000000000000000000000000".into(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: "sha256:c1-pass".into(),
                policy_id: "unit-c1".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();

        // Both bulk export and single-envelope mirroring must keep C1's attestation off C2.
        export_kinetic_history_to_notes(&mut repo, &kstore, sig(520)).unwrap();
        let note1 = read_commit_history_note(&repo, &c1).unwrap();
        let note2 = read_commit_history_note(&repo, &c2).unwrap();
        assert_eq!(note1.attestations.len(), 1);
        assert_eq!(note1.attestations[0].policy_id, "unit-c1");
        assert!(
            note2.attestations.is_empty(),
            "passing attestation on C1 must NOT leak onto amended commit C2"
        );

        mirror_envelope_to_notes(&mut repo, &kstore, &env2, sig(521)).unwrap();
        let note2_after_mirror = read_commit_history_note(&repo, &c2).unwrap();
        assert!(
            note2_after_mirror.attestations.is_empty(),
            "mirror_envelope_to_notes must NOT copy C1's attestation onto C2"
        );

        // An attestation with an empty `commit_oid` still falls back to matching `change_uid`.
        record_attestation(
            repo.common_dir(),
            AttestationSpec {
                change_uid: shared_uid.to_base32(),
                commit_oid: "   ".into(),
                tree_oid: "0000000000000000000000000000000000000000".into(),
                command: vec!["policy-check".into()],
                exit_code: 0,
                stdout_digest: "sha256:change-wide".into(),
                policy_id: "change-fallback".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();

        export_kinetic_history_to_notes(&mut repo, &kstore, sig(522)).unwrap();
        let note2_with_fallback = read_commit_history_note(&repo, &c2).unwrap();
        let ids: Vec<&str> = note2_with_fallback
            .attestations
            .iter()
            .map(|a| a.policy_id.as_str())
            .collect();
        assert_eq!(ids, vec!["change-fallback"]);
    }

    #[test]
    fn import_kinetic_history_from_notes_upgrades_synthetic_change_uid() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let c1 = put_commit(&mut repo, "synth local\n", None, 600);
        let c2 = put_commit(&mut repo, "real local\n", Some(c1), 610);

        let synth_uid = ChangeUid::synthetic_for_commit(&c1);
        let imported_real_uid = ChangeUid::generate();
        assert_ne!(synth_uid, imported_real_uid);

        let local_real_uid = ChangeUid::generate();
        let other_note_uid = ChangeUid::generate();
        assert_ne!(local_real_uid, other_note_uid);

        let local_c1 = KineticEnvelope {
            commit_oid: c1.to_hex(),
            change_uid: synth_uid,
            predecessors: vec![],
            conflict_ref: Some("preserve-local-conflict".into()),
            provenance: None,
            visibility: Visibility::Draft,
        };
        let local_c2 = KineticEnvelope::new_draft(&c2, local_real_uid);
        kstore.put_envelope(&local_c1).unwrap();
        kstore.put_envelope(&local_c2).unwrap();

        let note_c1 = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: imported_real_uid.to_base32(),
            predecessors: vec![],
            cause: None,
            actor: None,
            provenance: None,
            attestations: vec![],
        };
        let note_c2 = PortableCommitHistoryNote {
            schema: HISTORY_NOTES_SCHEMA,
            change_uid: other_note_uid.to_base32(),
            predecessors: vec![],
            cause: None,
            actor: None,
            provenance: None,
            attestations: vec![],
        };
        write_commit_history_note(&mut repo, &c1, &note_c1, sig(620)).unwrap();
        write_commit_history_note(&mut repo, &c2, &note_c2, sig(621)).unwrap();

        let report1 = import_kinetic_history_from_notes(&repo, &kstore).unwrap();
        assert_eq!(report1.imported, 1);
        assert_eq!(report1.skipped_existing, 1);

        let upgraded_c1 = kstore.get_envelope(&c1).unwrap().unwrap();
        assert_eq!(upgraded_c1.change_uid, imported_real_uid);
        assert_eq!(
            upgraded_c1.conflict_ref.as_deref(),
            Some("preserve-local-conflict")
        );

        let kept_c2 = kstore.get_envelope(&c2).unwrap().unwrap();
        assert_eq!(kept_c2.change_uid, local_real_uid);

        // Re-import is strictly idempotent.
        let report2 = import_kinetic_history_from_notes(&repo, &kstore).unwrap();
        assert_eq!(report2.imported, 0);
        assert_eq!(report2.skipped_existing, 2);
    }

    #[test]
    fn export_and_import_support_legacy_flat_and_sharded_meta_envelopes() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let c_flat = put_commit(&mut repo, "legacy flat\n", None, 700);
        let c_sharded = put_commit(&mut repo, "new sharded\n", Some(c_flat), 710);
        let uid_flat = ChangeUid::generate();
        let uid_sharded = ChangeUid::generate();

        // Plant legacy flat envelope directly under `meta/<oid>.json`.
        let flat_env = KineticEnvelope::new_draft(&c_flat, uid_flat);
        let flat_path = meta_dir(repo.common_dir()).join(format!("{}.json", c_flat.to_hex()));
        fs::write(&flat_path, serde_json::to_vec(&flat_env).unwrap()).unwrap();

        // Write sharded envelope through `KineticStore::put_envelope`.
        let sharded_env = KineticEnvelope::new_draft(&c_sharded, uid_sharded);
        kstore.put_envelope(&sharded_env).unwrap();

        let exp = export_kinetic_history_to_notes(&mut repo, &kstore, sig(720)).unwrap();
        assert_eq!(exp.exported, 2);
        assert_eq!(
            read_commit_history_note(&repo, &c_flat).unwrap().change_uid,
            uid_flat.to_base32()
        );
        assert_eq!(
            read_commit_history_note(&repo, &c_sharded)
                .unwrap()
                .change_uid,
            uid_sharded.to_base32()
        );

        // Remove both local envelopes and re-import from notes -> written to sharded paths.
        fs::remove_file(&flat_path).unwrap();
        let sharded_path =
            sharded_object_path(&meta_dir(repo.common_dir()), &c_sharded.to_hex(), "json").unwrap();
        fs::remove_file(&sharded_path).unwrap();

        let imp = import_kinetic_history_from_notes(&repo, &kstore).unwrap();
        assert_eq!(imp.imported, 2);
        assert!(
            sharded_object_path(&meta_dir(repo.common_dir()), &c_flat.to_hex(), "json")
                .unwrap()
                .is_file()
        );
        assert!(sharded_path.is_file());
    }
}
