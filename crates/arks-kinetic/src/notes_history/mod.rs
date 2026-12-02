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
mod tests;
