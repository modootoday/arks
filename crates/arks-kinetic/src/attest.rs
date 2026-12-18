//! Immutable SHA-256-chained `VerificationAttestation` records bound to `ChangeUid`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3.1, §9.1.
//!
//! Stored content-addressed under `.git/arks/kinetic/attestations/<xx>/<rest>.json`
//! (with transparent read fallback for legacy flat `<attest_oid>.json`).
//! Powers both `verified()`/`unverified()` revset predicates (Wave 2) and
//! `arks sandbox eval` / Headless Agent Commit API attestations (Wave 6).

use crate::atomic::{
    now_ms, read_file_if_exists_retrying, sha256_hex, write_atomic_nosync,
    write_content_addressed_sharded,
};
use crate::error::KineticError;
use crate::format::{
    attestations_dir, ensure_kinetic_layout, list_object_files, resolve_object_path,
};
use crate::store::validate_safe_id;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Maximum bytes retained per persisted verification log (64 KiB).
pub const MAX_ATTESTATION_LOG_BYTES: usize = 64 * 1024;
const LOG_TRUNCATION_MARKER: &str = "\n... [truncated; output exceeded 65536 byte cap]\n";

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

/// Cryptographically bound OS-level confinement metadata captured during `arks sandbox eval`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfinementAttestation {
    pub requested_mode: String,
    pub backend: String,
    pub enforced: bool,
    pub network_isolated: bool,
    pub git_dir_protected: bool,
    pub env_scrubbed: bool,
    pub scrubbed_env_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsse_envelope: Option<crate::dsse::DsseEnvelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confinement: Option<ConfinementAttestation>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confinement: Option<&'a ConfinementAttestation>,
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
            confinement: self.confinement.as_ref(),
        };
        let canonical = serde_json::to_vec(&body)?;
        Ok(sha256_hex(&canonical) == self.attest_oid)
    }
}

fn build_attestation(
    spec: AttestationSpec,
    dsse_envelope: Option<crate::dsse::DsseEnvelope>,
    log_ref: Option<String>,
    confinement: Option<ConfinementAttestation>,
) -> Result<VerificationAttestation, KineticError> {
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
        confinement: confinement.as_ref(),
    };
    let canonical = serde_json::to_vec(&body)?;
    let attest_oid = sha256_hex(&canonical);
    Ok(VerificationAttestation {
        attest_oid,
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
        dsse_envelope,
        log_ref,
        confinement,
    })
}

/// Directory storing bounded verification logs referenced by `VerificationAttestation.log_ref`.
pub fn attestation_logs_dir(common_dir: &Path) -> PathBuf {
    attestations_dir(common_dir).join("logs")
}

/// Bound `bytes` to `max_bytes` UTF-8-safely, appending a truncation marker when truncated.
pub fn format_bounded_output_bytes(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    if bytes.len() <= max_bytes {
        return (String::from_utf8_lossy(bytes).into_owned(), false);
    }
    let slice = &bytes[..max_bytes];
    let mut s = String::from_utf8_lossy(slice).into_owned();
    s.push_str(LOG_TRUNCATION_MARKER);
    (s, true)
}

/// Persist bounded verification log bytes under `<common_dir>/arks/kinetic/attestations/logs/<attest_oid>.log`.
pub fn save_attestation_log(
    common_dir: &Path,
    attest_oid: &str,
    bytes: &[u8],
) -> Result<(PathBuf, bool), KineticError> {
    ensure_kinetic_layout(common_dir)?;
    let safe_id = validate_safe_id(attest_oid, "attestation")?;
    let logs_dir = attestation_logs_dir(common_dir);
    fs::create_dir_all(&logs_dir)?;
    let path = logs_dir.join(format!("{safe_id}.log"));
    let truncated = bytes.len() > MAX_ATTESTATION_LOG_BYTES;
    let payload: Vec<u8> = if truncated {
        let mut buf = bytes[..MAX_ATTESTATION_LOG_BYTES].to_vec();
        buf.extend_from_slice(LOG_TRUNCATION_MARKER.as_bytes());
        buf
    } else {
        bytes.to_vec()
    };
    write_atomic_nosync(&path, &payload)?;
    Ok((path, truncated))
}

/// Persist a new SHA-256-chained `VerificationAttestation` with an optional pre-built DSSE
/// envelope.
pub fn record_attestation_with_dsse(
    common_dir: &Path,
    spec: AttestationSpec,
    dsse_envelope: Option<crate::dsse::DsseEnvelope>,
) -> Result<VerificationAttestation, KineticError> {
    ensure_kinetic_layout(common_dir)?;
    if let Some(env) = dsse_envelope.as_ref() {
        if env.payload.len() > crate::dsse::MAX_DSSE_PAYLOAD_B64_BYTES {
            return Err(KineticError::InvalidFormat(format!(
                "DSSE base64 payload exceeds {} byte cap",
                crate::dsse::MAX_DSSE_PAYLOAD_BYTES
            )));
        }
        if env.signatures.len() > crate::dsse::MAX_DSSE_SIGNATURES {
            return Err(KineticError::InvalidFormat(format!(
                "DSSE envelope signature count {} exceeds limit {}",
                env.signatures.len(),
                crate::dsse::MAX_DSSE_SIGNATURES
            )));
        }
    }
    let rec = build_attestation(spec, dsse_envelope, None, None)?;
    let bytes = serde_json::to_vec(&rec)?;
    write_content_addressed_sharded(
        &attestations_dir(common_dir),
        &rec.attest_oid,
        "json",
        &bytes,
    )?;
    Ok(rec)
}

/// Persist a new SHA-256-chained `VerificationAttestation` alongside optional bounded log bytes.
pub fn record_attestation_with_log(
    common_dir: &Path,
    spec: AttestationSpec,
    log_bytes: Option<&[u8]>,
) -> Result<(VerificationAttestation, Option<PathBuf>, bool), KineticError> {
    record_attestation_with_log_and_confinement(common_dir, spec, log_bytes, None)
}

/// Persist a new SHA-256-chained `VerificationAttestation` alongside optional bounded log bytes
/// and cryptographically committed [`ConfinementAttestation`].
pub fn record_attestation_with_log_and_confinement(
    common_dir: &Path,
    spec: AttestationSpec,
    log_bytes: Option<&[u8]>,
    confinement: Option<ConfinementAttestation>,
) -> Result<(VerificationAttestation, Option<PathBuf>, bool), KineticError> {
    ensure_kinetic_layout(common_dir)?;
    let mut rec = build_attestation(spec, None, None, confinement)?;
    let (log_path, truncated) = if let Some(raw) = log_bytes {
        let (path, trunc) = save_attestation_log(common_dir, &rec.attest_oid, raw)?;
        rec.log_ref = Some(format!("logs/{}.log", rec.attest_oid));
        (Some(path), trunc)
    } else {
        (None, false)
    };
    let bytes = serde_json::to_vec(&rec)?;
    write_content_addressed_sharded(
        &attestations_dir(common_dir),
        &rec.attest_oid,
        "json",
        &bytes,
    )?;
    Ok((rec, log_path, truncated))
}

/// Persist a new SHA-256-chained `VerificationAttestation` (unsigned; `dsse_envelope: None`).
pub fn record_attestation(
    common_dir: &Path,
    spec: AttestationSpec,
) -> Result<VerificationAttestation, KineticError> {
    record_attestation_with_dsse(common_dir, spec, None)
}

/// Persist a new SHA-256-chained `VerificationAttestation` signed as an `in-toto` DSSE / SLSA
/// Provenance v1.0 envelope with `signing_key`.
pub fn record_signed_attestation(
    common_dir: &Path,
    spec: AttestationSpec,
    signing_key: &ed25519_dalek::SigningKey,
) -> Result<VerificationAttestation, KineticError> {
    ensure_kinetic_layout(common_dir)?;
    let mut rec = build_attestation(spec, None, None, None)?;
    let envelope = crate::dsse::sign_attestation_dsse(&rec, signing_key)?;
    rec.dsse_envelope = Some(envelope);
    let bytes = serde_json::to_vec(&rec)?;
    write_content_addressed_sharded(
        &attestations_dir(common_dir),
        &rec.attest_oid,
        "json",
        &bytes,
    )?;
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

/// Return `Ok(true)` iff at least one persisted attestation matches `commit_oid` and `tree_oid`
/// and passes strict `in-toto` DSSE / SLSA Provenance v1.0 verification against `trusted_keys`.
///
/// Fails closed (`Ok(false)`) when `trusted_keys` is empty or no attestation satisfies strict
/// Ed25519 DSSE verification.
pub fn has_valid_signed_attestation(
    common_dir: &Path,
    commit_oid: &str,
    tree_oid: &str,
    trusted_keys: &[ed25519_dalek::VerifyingKey],
) -> Result<bool, KineticError> {
    if trusted_keys.is_empty() {
        return Ok(false);
    }
    for rec in list_attestations(common_dir)? {
        if rec.commit_oid == commit_oid
            && rec.tree_oid == tree_oid
            && crate::dsse::verify_attestation_dsse(&rec, trusted_keys).is_ok()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Return `Ok(true)` iff at least one integrity-valid passing attestation matches
/// `commit_oid` + `tree_oid` and recorded enforced OS-level confinement (plus network
/// isolation when `require_network_isolation` is `true`).
pub fn has_valid_confined_attestation(
    common_dir: &Path,
    commit_oid: &str,
    tree_oid: &str,
    require_network_isolation: bool,
) -> Result<bool, KineticError> {
    for rec in list_attestations(common_dir)? {
        if rec.commit_oid == commit_oid
            && rec.tree_oid == tree_oid
            && rec.passed()
            && rec.verify_integrity().unwrap_or(false)
            && let Some(ref conf) = rec.confinement
            && conf.enforced
            && (!require_network_isolation || conf.network_isolated)
        {
            return Ok(true);
        }
    }
    Ok(false)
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
            confinement: None,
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
            dsse_envelope: None,
            log_ref: None,
            confinement: None,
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

    #[test]
    fn record_signed_attestation_and_has_valid_signed_attestation_fail_closed() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        let sk = ed25519_dalek::SigningKey::from_bytes(&[0x61u8; 32]);
        let vk = sk.verifying_key();
        let wrong_vk = ed25519_dalek::SigningKey::from_bytes(&[0x62u8; 32]).verifying_key();

        let commit = "a".repeat(40);
        let tree = "b".repeat(40);
        let wrong_tree = "c".repeat(40);

        // Unsigned attestation MUST NOT satisfy signed attestation gate.
        record_attestation(
            common,
            AttestationSpec {
                change_uid: "00000000000000000000000010".into(),
                commit_oid: commit.clone(),
                tree_oid: tree.clone(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: sha256_hex(b"unsigned-ok"),
                policy_id: "unit".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap();
        assert!(!has_valid_signed_attestation(common, &commit, &tree, &[vk]).unwrap());

        // Signed failing attestation (exit_code != 0) MUST fail closed.
        record_signed_attestation(
            common,
            AttestationSpec {
                change_uid: "00000000000000000000000010".into(),
                commit_oid: commit.clone(),
                tree_oid: tree.clone(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 1,
                stdout_digest: sha256_hex(b"signed-fail"),
                policy_id: "unit".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
            &sk,
        )
        .unwrap();
        assert!(!has_valid_signed_attestation(common, &commit, &tree, &[vk]).unwrap());

        // Valid signed passing attestation allows matching commit + tree + trusted key.
        let signed = record_signed_attestation(
            common,
            AttestationSpec {
                change_uid: "00000000000000000000000010".into(),
                commit_oid: commit.clone(),
                tree_oid: tree.clone(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: sha256_hex(b"signed-ok"),
                policy_id: "unit".into(),
                actor: "ci".into(),
                prev_attest_oid: None,
            },
            &sk,
        )
        .unwrap();
        assert!(signed.dsse_envelope.is_some());
        assert!(has_valid_signed_attestation(common, &commit, &tree, &[vk]).unwrap());

        // Empty keys, wrong key, wrong tree, and wrong commit all fail closed.
        assert!(!has_valid_signed_attestation(common, &commit, &tree, &[]).unwrap());
        assert!(!has_valid_signed_attestation(common, &commit, &tree, &[wrong_vk]).unwrap());
        assert!(!has_valid_signed_attestation(common, &commit, &wrong_tree, &[vk]).unwrap());
        assert!(!has_valid_signed_attestation(common, &"d".repeat(40), &tree, &[vk]).unwrap());

        // Tampering with the on-disk sharded file fails closed.
        let path =
            sharded_object_path(&attestations_dir(common), &signed.attest_oid, "json").unwrap();
        let mut tampered_rec = load_attestation(common, &signed.attest_oid).unwrap();
        tampered_rec.actor = "tampered-actor".into();
        fs::write(&path, serde_json::to_vec(&tampered_rec).unwrap()).unwrap();
        assert!(!has_valid_signed_attestation(common, &commit, &tree, &[vk]).unwrap());

        // Stripping the DSSE envelope on disk also fails closed.
        let mut stripped_rec = signed.clone();
        stripped_rec.dsse_envelope = None;
        fs::write(&path, serde_json::to_vec(&stripped_rec).unwrap()).unwrap();
        assert!(!has_valid_signed_attestation(common, &commit, &tree, &[vk]).unwrap());
    }

    #[test]
    fn confinement_attestation_binds_to_oid_and_fails_closed() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        let commit = "1".repeat(40);
        let tree = "2".repeat(40);

        let mk_spec = |exit_code: i32| AttestationSpec {
            change_uid: "01jfh2k3m4n5p6q7r8s9t0abcd".into(),
            commit_oid: commit.clone(),
            tree_oid: tree.clone(),
            command: vec!["true".into()],
            exit_code,
            stdout_digest: "e3b0c44298fc1c14".into(),
            policy_id: "sandbox-eval".into(),
            actor: "agent".into(),
            prev_attest_oid: None,
        };

        // 1. Degraded confinement (`enforced: false`) fails closed.
        let degraded = ConfinementAttestation {
            requested_mode: "auto".into(),
            backend: "env-only".into(),
            enforced: false,
            network_isolated: false,
            git_dir_protected: false,
            env_scrubbed: true,
            scrubbed_env_count: 2,
            reason: Some("no OS container available".into()),
        };
        record_attestation_with_log_and_confinement(common, mk_spec(0), None, Some(degraded))
            .unwrap();
        assert!(!has_valid_confined_attestation(common, &commit, &tree, false).unwrap());

        // 2. Enforced without network isolation satisfies non-net check, rejects net check.
        let landlock = ConfinementAttestation {
            requested_mode: "strict".into(),
            backend: "linux-landlock".into(),
            enforced: true,
            network_isolated: false,
            git_dir_protected: true,
            env_scrubbed: true,
            scrubbed_env_count: 1,
            reason: None,
        };
        record_attestation_with_log_and_confinement(
            common,
            mk_spec(1),
            None,
            Some(landlock.clone()),
        )
        .unwrap();
        assert!(!has_valid_confined_attestation(common, &commit, &tree, false).unwrap());

        let (ll_pass, _, _) =
            record_attestation_with_log_and_confinement(common, mk_spec(0), None, Some(landlock))
                .unwrap();
        assert!(has_valid_confined_attestation(common, &commit, &tree, false).unwrap());
        assert!(!has_valid_confined_attestation(common, &commit, &tree, true).unwrap());

        // Tampering with `confinement.network_isolated` invalidates `verify_integrity()`.
        let ll_path =
            sharded_object_path(&attestations_dir(common), &ll_pass.attest_oid, "json").unwrap();
        let mut tampered = load_attestation(common, &ll_pass.attest_oid).unwrap();
        tampered.confinement.as_mut().unwrap().network_isolated = true;
        assert!(!tampered.verify_integrity().unwrap());
        fs::write(&ll_path, serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(!has_valid_confined_attestation(common, &commit, &tree, true).unwrap());

        // 3. Enforced with network isolation satisfies both checks.
        let bwrap = ConfinementAttestation {
            requested_mode: "strict".into(),
            backend: "linux-bwrap".into(),
            enforced: true,
            network_isolated: true,
            git_dir_protected: true,
            env_scrubbed: true,
            scrubbed_env_count: 3,
            reason: None,
        };
        record_attestation_with_log_and_confinement(common, mk_spec(0), None, Some(bwrap)).unwrap();
        assert!(has_valid_confined_attestation(common, &commit, &tree, true).unwrap());
    }
}
