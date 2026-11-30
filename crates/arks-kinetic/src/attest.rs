//! Immutable SHA-256-chained `VerificationAttestation` records bound to `ChangeUid`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3.1, §9.1.
//!
//! Stored content-addressed under `.git/arks/kinetic/attestations/<attest_oid>.json`.
//! Powers both `verified()`/`unverified()` revset predicates (Wave 2) and
//! `arks sandbox eval` / Headless Agent Commit API attestations (Wave 6).

use crate::atomic::{now_ms, sha256_hex, write_content_addressed};
use crate::error::KineticError;
use crate::format::{attestations_dir, ensure_kinetic_layout};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Input specification to create a signed/chained verification attestation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttestationSpec {
    pub change_uid: String,
    pub commit_oid: String,
    pub tree_oid: String,
    pub command: Vec<String>,
    pub exit_code: i32,
    pub stdout_digest: String,
    pub policy_id: String,
    pub actor: String,
    pub prev_attest_oid: Option<String>,
}

/// Content-addressed immutable verification receipt stored in `.git/arks/kinetic/attestations/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationAttestation {
    pub attest_oid: String,
    pub change_uid: String,
    pub commit_oid: String,
    pub tree_oid: String,
    pub command: Vec<String>,
    pub exit_code: i32,
    pub stdout_digest: String,
    pub policy_id: String,
    pub actor: String,
    pub timestamp_ms: u64,
    pub prev_attest_oid: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct AttestationBody<'a> {
    change_uid: &'a str,
    commit_oid: &'a str,
    tree_oid: &'a str,
    command: &'a [String],
    exit_code: i32,
    stdout_digest: &'a str,
    policy_id: &'a str,
    actor: &'a str,
    timestamp_ms: u64,
    prev_attest_oid: Option<&'a str>,
}

impl VerificationAttestation {
    /// True iff this verification command succeeded (`exit_code == 0`).
    pub fn passed(&self) -> bool {
        self.exit_code == 0
    }

    /// Recompute SHA-256 content hash and confirm record has not been tampered with.
    pub fn verify_integrity(&self) -> Result<bool, KineticError> {
        let body = AttestationBody {
            change_uid: &self.change_uid,
            commit_oid: &self.commit_oid,
            tree_oid: &self.tree_oid,
            command: &self.command,
            exit_code: self.exit_code,
            stdout_digest: &self.stdout_digest,
            policy_id: &self.policy_id,
            actor: &self.actor,
            timestamp_ms: self.timestamp_ms,
            prev_attest_oid: self.prev_attest_oid.as_deref(),
        };
        let canonical = serde_json::to_vec(&body)?;
        Ok(sha256_hex(&canonical) == self.attest_oid)
    }
}

/// Persist a new SHA-256-chained `VerificationAttestation`.
pub fn record_attestation(
    common_dir: &Path,
    spec: AttestationSpec,
) -> Result<VerificationAttestation, KineticError> {
    ensure_kinetic_layout(common_dir)?;
    let ts = now_ms();
    let body = AttestationBody {
        change_uid: &spec.change_uid,
        commit_oid: &spec.commit_oid,
        tree_oid: &spec.tree_oid,
        command: &spec.command,
        exit_code: spec.exit_code,
        stdout_digest: &spec.stdout_digest,
        policy_id: &spec.policy_id,
        actor: &spec.actor,
        timestamp_ms: ts,
        prev_attest_oid: spec.prev_attest_oid.as_deref(),
    };
    let canonical = serde_json::to_vec(&body)?;
    let attest_oid = sha256_hex(&canonical);
    let rec = VerificationAttestation {
        attest_oid: attest_oid.clone(),
        change_uid: spec.change_uid,
        commit_oid: spec.commit_oid,
        tree_oid: spec.tree_oid,
        command: spec.command,
        exit_code: spec.exit_code,
        stdout_digest: spec.stdout_digest,
        policy_id: spec.policy_id,
        actor: spec.actor,
        timestamp_ms: ts,
        prev_attest_oid: spec.prev_attest_oid,
    };
    let bytes = serde_json::to_vec(&rec)?;
    write_content_addressed(&attestations_dir(common_dir), &attest_oid, "json", &bytes)?;
    Ok(rec)
}

/// Load a single attestation by ID.
pub fn load_attestation(
    common_dir: &Path,
    attest_oid: &str,
) -> Result<VerificationAttestation, KineticError> {
    let path = attestations_dir(common_dir).join(format!("{attest_oid}.json"));
    if !path.is_file() {
        return Err(KineticError::NotFound(format!(
            "attestation `{attest_oid}`"
        )));
    }
    let bytes = fs::read(&path)?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Verify an attestation chain back to root (`prev_attest_oid == None`).
pub fn verify_attestation_chain(
    common_dir: &Path,
    tip_attest_oid: &str,
) -> Result<Vec<VerificationAttestation>, KineticError> {
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cur = Some(tip_attest_oid.to_string());
    while let Some(id) = cur {
        if !seen.insert(id.clone()) {
            return Err(KineticError::InvalidFormat(
                "cycle detected in attestation chain".into(),
            ));
        }
        let rec = load_attestation(common_dir, &id)?;
        if !rec.verify_integrity()? {
            return Err(KineticError::InvalidFormat(format!(
                "tampered attestation `{id}`"
            )));
        }
        cur = rec.prev_attest_oid.clone();
        chain.push(rec);
    }
    Ok(chain)
}

/// Load all persisted attestations, sorted newest-first.
pub fn list_attestations(common_dir: &Path) -> Result<Vec<VerificationAttestation>, KineticError> {
    let dir = attestations_dir(common_dir);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.ends_with(".json") || name_str.ends_with(".tmp") {
            continue;
        }
        let bytes = fs::read(entry.path())?;
        let rec: VerificationAttestation = serde_json::from_slice(&bytes)?;
        out.push(rec);
    }
    out.sort_by(|a, b| {
        b.timestamp_ms
            .cmp(&a.timestamp_ms)
            .then_with(|| a.attest_oid.cmp(&b.attest_oid))
    });
    Ok(out)
}

/// Return the set of `(commit_oid, change_uid)` verified with passing (`exit_code == 0`)
/// and integrity-valid attestations.
pub fn verified_commit_and_change_sets(
    common_dir: &Path,
) -> Result<(BTreeSet<String>, BTreeSet<String>), KineticError> {
    let mut commits = BTreeSet::new();
    let mut changes = BTreeSet::new();
    for rec in list_attestations(common_dir)? {
        if rec.passed() && rec.verify_integrity()? {
            commits.insert(rec.commit_oid);
            changes.insert(rec.change_uid);
        }
    }
    Ok((commits, changes))
}
