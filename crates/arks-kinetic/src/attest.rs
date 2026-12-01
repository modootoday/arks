//! Immutable SHA-256-chained `VerificationAttestation` records bound to `ChangeUid`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3.1, §9.1.
//!
//! Stored content-addressed under `.git/arks/kinetic/attestations/<xx>/<rest>.json`
//! (with transparent read fallback for legacy flat `<attest_oid>.json`).
//! Powers both `verified()`/`unverified()` revset predicates (Wave 2) and
//! `arks sandbox eval` / Headless Agent Commit API attestations (Wave 6).

use crate::atomic::{
    now_ms, read_file_if_exists_retrying, sha256_hex, write_content_addressed_sharded,
};
use crate::error::KineticError;
use crate::format::{
    attestations_dir, ensure_kinetic_layout, list_object_files, resolve_object_path,
};
use crate::store::validate_safe_id;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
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
    write_content_addressed_sharded(&attestations_dir(common_dir), &attest_oid, "json", &bytes)?;
    Ok(rec)
}

/// Load a single attestation by ID (probing sharded path first, then legacy flat fallback).
pub fn load_attestation(
    common_dir: &Path,
    attest_oid: &str,
) -> Result<VerificationAttestation, KineticError> {
    let safe_id = validate_safe_id(attest_oid, "attestation")?;
    let Some(path) = resolve_object_path(&attestations_dir(common_dir), &safe_id, "json") else {
        return Err(KineticError::NotFound(format!(
            "attestation `{attest_oid}`"
        )));
    };
    let Some(bytes) = read_file_if_exists_retrying(&path)? else {
        return Err(KineticError::NotFound(format!(
            "attestation `{attest_oid}`"
        )));
    };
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

/// Load all persisted attestations (from both 2-hex sharded buckets and legacy flat files),
/// sorted newest-first.
pub fn list_attestations(common_dir: &Path) -> Result<Vec<VerificationAttestation>, KineticError> {
    let dir = attestations_dir(common_dir);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for (_id, path) in list_object_files(&dir, "json")? {
        let Some(bytes) = read_file_if_exists_retrying(&path)? else {
            continue;
        };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::sharded_object_path;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn record_load_list_and_legacy_flat_attestations_work_together() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();

        let att1 = record_attestation(
            common,
            AttestationSpec {
                change_uid: "00000000000000000000000001".into(),
                commit_oid: "1".repeat(40),
                tree_oid: "2".repeat(40),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: sha256_hex(b"pass-1"),
                policy_id: "unit".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();

        // Newly written attestation MUST reside at the 2-hex sharded path.
        let sharded_path =
            sharded_object_path(&attestations_dir(common), &att1.attest_oid, "json").unwrap();
        assert!(sharded_path.is_file());
        assert!(
            !attestations_dir(common)
                .join(format!("{}.json", att1.attest_oid))
                .exists()
        );

        let att2 = record_attestation(
            common,
            AttestationSpec {
                change_uid: "00000000000000000000000001".into(),
                commit_oid: "1".repeat(40),
                tree_oid: "2".repeat(40),
                command: vec!["cargo".into(), "clippy".into()],
                exit_code: 0,
                stdout_digest: sha256_hex(b"pass-2"),
                policy_id: "clippy".into(),
                actor: "ci".into(),
                prev_attest_oid: Some(att1.attest_oid.clone()),
            },
        )
        .unwrap();

        let chain = verify_attestation_chain(common, &att2.attest_oid).unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(
            load_attestation(
                common,
                &format!("  {}  ", att1.attest_oid.to_ascii_uppercase())
            )
            .unwrap(),
            att1
        );

        // Plant a legacy flat attestation directly in `attestations/<id>.json`.
        let legacy_commit = "3".repeat(40);
        let legacy_tree = "4".repeat(40);
        let legacy_cmd = vec!["legacy".to_string()];
        let legacy_body = AttestationBody {
            change_uid: "00000000000000000000000002",
            commit_oid: &legacy_commit,
            tree_oid: &legacy_tree,
            command: &legacy_cmd,
            exit_code: 0,
            stdout_digest: "sha256:legacy",
            policy_id: "legacy-check",
            actor: "legacy-bot",
            timestamp_ms: 42,
            prev_attest_oid: None,
        };
        let legacy_oid = sha256_hex(&serde_json::to_vec(&legacy_body).unwrap());
        let legacy_rec = VerificationAttestation {
            attest_oid: legacy_oid.clone(),
            change_uid: legacy_body.change_uid.to_string(),
            commit_oid: legacy_body.commit_oid.to_string(),
            tree_oid: legacy_body.tree_oid.to_string(),
            command: legacy_body.command.to_vec(),
            exit_code: 0,
            stdout_digest: legacy_body.stdout_digest.to_string(),
            policy_id: legacy_body.policy_id.to_string(),
            actor: legacy_body.actor.to_string(),
            timestamp_ms: 42,
            prev_attest_oid: None,
        };
        let flat_path = attestations_dir(common).join(format!("{legacy_oid}.json"));
        fs::write(&flat_path, serde_json::to_vec(&legacy_rec).unwrap()).unwrap();

        assert_eq!(load_attestation(common, &legacy_oid).unwrap(), legacy_rec);
        let listed = list_attestations(common).unwrap();
        assert_eq!(listed.len(), 3);
        assert!(listed.contains(&att1));
        assert!(listed.contains(&att2));
        assert!(listed.contains(&legacy_rec));
    }

    #[test]
    fn load_attestation_rejects_invalid_and_traversal_ids() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        ensure_kinetic_layout(common).unwrap();

        for bad in [
            "",
            "   ",
            ".",
            "..",
            "a/b",
            "a\\b",
            "../meta/foo",
            "a\0b",
            "c:x",
        ] {
            assert!(
                matches!(
                    load_attestation(common, bad),
                    Err(KineticError::InvalidFormat(_))
                ),
                "expected InvalidFormat for bad attestation id `{bad:?}`"
            );
        }
        assert!(matches!(
            load_attestation(common, &"a".repeat(64)),
            Err(KineticError::NotFound(_))
        ));
    }
}
