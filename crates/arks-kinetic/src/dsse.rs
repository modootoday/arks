//! `in-toto` DSSE v1 + SLSA Provenance v1.0 + Ed25519 + Sigstore bundle verification (G69).
//!
//! Spec: `.spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md` §10.1.
//! Standards:
//! - DSSE v1 PAE (`https://github.com/secure-systems-lab/dsse/blob/master/protocol.md`)
//! - `in-toto` Statement v1 (`https://in-toto.io/Statement/v1`)
//! - SLSA Provenance v1.0 (`https://slsa.dev/provenance/v1`)
//! - Sigstore Bundle v0.3 (`application/vnd.dev.sigstore.bundle+json;version=0.3`)
//! - RFC 8032 Ed25519 strict verification (`ed25519-dalek` `verify_strict`).

#![forbid(unsafe_code)]

use crate::attest::VerificationAttestation;
use crate::error::KineticError;
use base64::Engine as _;
use base64::engine::general_purpose::{
    STANDARD as B64_STANDARD, STANDARD_NO_PAD as B64_STANDARD_NO_PAD, URL_SAFE as B64_URL_SAFE,
    URL_SAFE_NO_PAD as B64_URL_SAFE_NO_PAD,
};
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Standard DSSE `payloadType` for `in-toto` statements.
pub const IN_TOTO_PAYLOAD_TYPE: &str = "application/vnd.in-toto+json";
/// `in-toto` Statement v1 `_type` URI.
pub const IN_TOTO_STATEMENT_TYPE: &str = "https://in-toto.io/Statement/v1";
/// SLSA Provenance v1.0 `predicateType` URI.
pub const SLSA_PROVENANCE_V1_TYPE: &str = "https://slsa.dev/provenance/v1";
/// Sigstore Bundle v0.3 `mediaType`.
pub const SIGSTORE_BUNDLE_MEDIA_TYPE: &str = "application/vnd.dev.sigstore.bundle+json;version=0.3";

const BUILD_TYPE_URI: &str = "https://arks.dev/attestation/v1";
const BUILDER_ID_URI: &str = "https://arks.dev/kinetic/verifier/v1";

/// Maximum decoded DSSE payload size (512 KiB).
pub(crate) const MAX_DSSE_PAYLOAD_BYTES: usize = 512 * 1024;
/// Maximum base64-encoded length for a 512 KiB DSSE payload.
pub(crate) const MAX_DSSE_PAYLOAD_B64_BYTES: usize = MAX_DSSE_PAYLOAD_BYTES.div_ceil(3) * 4;
/// Maximum signature entries accepted on a single DSSE envelope.
pub(crate) const MAX_DSSE_SIGNATURES: usize = 64;

/// Single signature entry inside a DSSE v1 envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DsseSignature {
    pub keyid: String,
    pub sig: String,
}

/// DSSE v1 envelope carrying a base64-encoded payload and one or more signatures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DsseEnvelope {
    #[serde(rename = "payloadType")]
    pub payload_type: String,
    pub payload: String,
    pub signatures: Vec<DsseSignature>,
}

/// Sigstore Bundle v0.3 wrapping verification material and a DSSE envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigstoreBundle {
    #[serde(rename = "mediaType")]
    pub media_type: String,
    #[serde(rename = "verificationMaterial")]
    pub verification_material: serde_json::Value,
    #[serde(rename = "dsseEnvelope")]
    pub dsse_envelope: DsseEnvelope,
}

/// Verified metadata extracted from a cryptographically verified DSSE attestation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDsseAttestation {
    pub key_id: String,
    pub commit_oid: String,
    pub tree_oid: String,
    pub change_uid: String,
    pub policy_id: String,
}

/// Compute DSSE v1 Pre-Authentication Encoding (PAE):
/// `DSSEv1 <len(payload_type)> <payload_type> <len(payload)> <payload>`.
pub fn dsse_pae(payload_type: &str, payload: &[u8]) -> Vec<u8> {
    let prefix = format!(
        "DSSEv1 {} {} {} ",
        payload_type.len(),
        payload_type,
        payload.len()
    );
    let mut out = Vec::with_capacity(prefix.len().saturating_add(payload.len()));
    out.extend_from_slice(prefix.as_bytes());
    out.extend_from_slice(payload);
    out
}

/// Compute the deterministic 16-hex-character key ID for an Ed25519 verifying key:
/// lowercase hex of the first 8 bytes of `SHA-256(vk.as_bytes())`.
pub fn ed25519_key_id(vk: &VerifyingKey) -> String {
    let digest = Sha256::digest(vk.as_bytes());
    let mut out = String::with_capacity(16);
    for b in digest.iter().take(8) {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_hex_32(hex: &str) -> Result<[u8; 32], KineticError> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return Err(KineticError::InvalidFormat(
            "expected 64-character hex Ed25519 verifying key".into(),
        ));
    }
    let mut out = [0u8; 32];
    for (dst, &[hi_b, lo_b]) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        let hi = hex_nibble(hi_b).ok_or_else(|| {
            KineticError::InvalidFormat("invalid hex digit in Ed25519 verifying key".into())
        })?;
        let lo = hex_nibble(lo_b).ok_or_else(|| {
            KineticError::InvalidFormat("invalid hex digit in Ed25519 verifying key".into())
        })?;
        *dst = (hi << 4) | lo;
    }
    Ok(out)
}

fn decode_base64_variants(input: &str) -> Result<Vec<u8>, KineticError> {
    if input.is_empty() {
        return Err(KineticError::InvalidFormat("empty base64 value".into()));
    }
    B64_STANDARD
        .decode(input)
        .or_else(|_| B64_STANDARD_NO_PAD.decode(input))
        .or_else(|_| B64_URL_SAFE.decode(input))
        .or_else(|_| B64_URL_SAFE_NO_PAD.decode(input))
        .map_err(|err| KineticError::InvalidFormat(format!("invalid base64 encoding: {err}")))
}

/// Parse an Ed25519 verifying key from trimmed 64-character hex or standard/URL-safe base64
/// decoding to exactly 32 bytes.
pub fn parse_ed25519_verifying_key(raw: &str) -> Result<VerifyingKey, KineticError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(KineticError::InvalidFormat(
            "empty Ed25519 verifying key".into(),
        ));
    }
    let key_bytes: [u8; 32] =
        if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            decode_hex_32(trimmed)?
        } else {
            let decoded = decode_base64_variants(trimmed)?;
            <[u8; 32]>::try_from(decoded.as_slice()).map_err(|_| {
                KineticError::InvalidFormat(format!(
                    "Ed25519 verifying key must decode to 32 bytes, got {}",
                    decoded.len()
                ))
            })?
        };
    VerifyingKey::from_bytes(&key_bytes)
        .map_err(|err| KineticError::InvalidFormat(format!("invalid Ed25519 verifying key: {err}")))
}

/// Sign a [`VerificationAttestation`] as a canonical `in-toto` Statement v1 / SLSA Provenance
/// v1.0 DSSE envelope using Ed25519.
pub fn sign_attestation_dsse(
    att: &VerificationAttestation,
    signing_key: &SigningKey,
) -> Result<DsseEnvelope, KineticError> {
    let statement = serde_json::json!({
        "_type": IN_TOTO_STATEMENT_TYPE,
        "subject": [
            {
                "name": "git-commit",
                "digest": {
                    "gitCommit": att.commit_oid,
                    "gitTree": att.tree_oid,
                    "changeUid": att.change_uid
                }
            },
            {
                "name": "verification-stdout",
                "digest": {
                    "sha256": att.stdout_digest
                }
            }
        ],
        "predicateType": SLSA_PROVENANCE_V1_TYPE,
        "predicate": {
            "buildDefinition": {
                "buildType": BUILD_TYPE_URI,
                "externalParameters": {
                    "attestOid": att.attest_oid,
                    "changeUid": att.change_uid,
                    "commitOid": att.commit_oid,
                    "treeOid": att.tree_oid,
                    "policyId": att.policy_id,
                    "command": att.command,
                    "exitCode": att.exit_code,
                    "actor": att.actor,
                    "prevAttestOid": att.prev_attest_oid
                },
                "resolvedDependencies": [
                    {
                        "uri": format!("git+commit://{}", att.commit_oid),
                        "digest": {
                            "gitCommit": att.commit_oid,
                            "gitTree": att.tree_oid
                        }
                    }
                ]
            },
            "runDetails": {
                "builder": {
                    "id": BUILDER_ID_URI
                },
                "metadata": {
                    "invocationId": att.attest_oid,
                    "startedOn": att.timestamp_ms,
                    "finishedOn": att.timestamp_ms
                }
            }
        }
    });

    let payload_bytes = serde_json::to_vec(&statement)?;
    if payload_bytes.len() > MAX_DSSE_PAYLOAD_BYTES {
        return Err(KineticError::InvalidFormat(format!(
            "DSSE payload exceeds {MAX_DSSE_PAYLOAD_BYTES} byte limit"
        )));
    }
    let pae = dsse_pae(IN_TOTO_PAYLOAD_TYPE, &payload_bytes);
    let sig = signing_key.sign(&pae);
    let keyid = ed25519_key_id(&signing_key.verifying_key());

    Ok(DsseEnvelope {
        payload_type: IN_TOTO_PAYLOAD_TYPE.to_string(),
        payload: B64_STANDARD.encode(payload_bytes),
        signatures: vec![DsseSignature {
            keyid,
            sig: B64_STANDARD.encode(sig.to_bytes()),
        }],
    })
}

fn require_str_field<'a>(obj: &'a Value, key: &str, ctx: &str) -> Result<&'a str, KineticError> {
    obj.get(key).and_then(Value::as_str).ok_or_else(|| {
        KineticError::InvalidFormat(format!("DSSE {ctx} missing string field `{key}`"))
    })
}

fn verify_statement_bindings(
    statement: &Value,
    att: &VerificationAttestation,
) -> Result<(), KineticError> {
    if !statement.is_object() {
        return Err(KineticError::InvalidFormat(
            "DSSE payload must be a JSON object".into(),
        ));
    }
    let stmt_type = require_str_field(statement, "_type", "statement")?;
    if stmt_type != IN_TOTO_STATEMENT_TYPE {
        return Err(KineticError::InvalidFormat(format!(
            "unsupported in-toto statement _type `{stmt_type}`"
        )));
    }
    let pred_type = require_str_field(statement, "predicateType", "statement")?;
    if pred_type != SLSA_PROVENANCE_V1_TYPE {
        return Err(KineticError::InvalidFormat(format!(
            "unsupported in-toto predicateType `{pred_type}`"
        )));
    }

    let subjects = statement
        .get("subject")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            KineticError::InvalidFormat("DSSE statement missing `subject` array".into())
        })?;

    let mut commit_subject_count = 0usize;
    let mut stdout_subject_count = 0usize;
    for subj in subjects {
        let Some(name) = subj.get("name").and_then(Value::as_str) else {
            continue;
        };
        match name {
            "git-commit" => {
                commit_subject_count += 1;
                let digest = subj.get("digest").ok_or_else(|| {
                    KineticError::InvalidFormat("DSSE git-commit subject missing `digest`".into())
                })?;
                if require_str_field(digest, "gitCommit", "git-commit digest")? != att.commit_oid {
                    return Err(KineticError::InvalidFormat(
                        "DSSE git-commit subject `gitCommit` mismatch".into(),
                    ));
                }
                if require_str_field(digest, "gitTree", "git-commit digest")? != att.tree_oid {
                    return Err(KineticError::InvalidFormat(
                        "DSSE git-commit subject `gitTree` mismatch".into(),
                    ));
                }
                if require_str_field(digest, "changeUid", "git-commit digest")? != att.change_uid {
                    return Err(KineticError::InvalidFormat(
                        "DSSE git-commit subject `changeUid` mismatch".into(),
                    ));
                }
            }
            "verification-stdout" => {
                stdout_subject_count += 1;
                let digest = subj.get("digest").ok_or_else(|| {
                    KineticError::InvalidFormat(
                        "DSSE verification-stdout subject missing `digest`".into(),
                    )
                })?;
                if require_str_field(digest, "sha256", "verification-stdout digest")?
                    != att.stdout_digest
                {
                    return Err(KineticError::InvalidFormat(
                        "DSSE verification-stdout subject `sha256` mismatch".into(),
                    ));
                }
            }
            _ => {}
        }
    }
    if commit_subject_count != 1 {
        return Err(KineticError::InvalidFormat(format!(
            "DSSE statement must contain exactly one `git-commit` subject, found {commit_subject_count}"
        )));
    }
    if stdout_subject_count != 1 {
        return Err(KineticError::InvalidFormat(format!(
            "DSSE statement must contain exactly one `verification-stdout` subject, found {stdout_subject_count}"
        )));
    }

    let external_params = statement
        .get("predicate")
        .and_then(|p| p.get("buildDefinition"))
        .and_then(|b| b.get("externalParameters"))
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            KineticError::InvalidFormat(
                "DSSE SLSA predicate missing `buildDefinition.externalParameters`".into(),
            )
        })?;

    if require_str_field(external_params, "attestOid", "externalParameters")? != att.attest_oid {
        return Err(KineticError::InvalidFormat(
            "DSSE externalParameters `attestOid` mismatch".into(),
        ));
    }
    if require_str_field(external_params, "commitOid", "externalParameters")? != att.commit_oid {
        return Err(KineticError::InvalidFormat(
            "DSSE externalParameters `commitOid` mismatch".into(),
        ));
    }
    if require_str_field(external_params, "treeOid", "externalParameters")? != att.tree_oid {
        return Err(KineticError::InvalidFormat(
            "DSSE externalParameters `treeOid` mismatch".into(),
        ));
    }
    if require_str_field(external_params, "changeUid", "externalParameters")? != att.change_uid {
        return Err(KineticError::InvalidFormat(
            "DSSE externalParameters `changeUid` mismatch".into(),
        ));
    }
    if require_str_field(external_params, "policyId", "externalParameters")? != att.policy_id {
        return Err(KineticError::InvalidFormat(
            "DSSE externalParameters `policyId` mismatch".into(),
        ));
    }
    let exit_code = external_params
        .get("exitCode")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            KineticError::InvalidFormat("DSSE externalParameters missing integer `exitCode`".into())
        })?;
    if exit_code != 0 || exit_code != i64::from(att.exit_code) {
        return Err(KineticError::InvalidFormat(format!(
            "DSSE externalParameters `exitCode` must be 0, got {exit_code}"
        )));
    }
    if require_str_field(external_params, "actor", "externalParameters")? != att.actor {
        return Err(KineticError::InvalidFormat(
            "DSSE externalParameters `actor` mismatch".into(),
        ));
    }
    match (&att.prev_attest_oid, external_params.get("prevAttestOid")) {
        (Some(expected), Some(Value::String(actual))) if actual == expected => {}
        (None, None | Some(Value::Null)) => {}
        _ => {
            return Err(KineticError::InvalidFormat(
                "DSSE externalParameters `prevAttestOid` mismatch".into(),
            ));
        }
    }

    Ok(())
}

fn verify_dsse_envelope_inner(
    env: &DsseEnvelope,
    att: &VerificationAttestation,
    trusted_keys: &[VerifyingKey],
    required_key_id: Option<&str>,
) -> Result<VerifiedDsseAttestation, KineticError> {
    if trusted_keys.is_empty() {
        return Err(KineticError::InvalidFormat(
            "cannot verify DSSE attestation with empty trusted key set".into(),
        ));
    }
    if !att.passed() {
        return Err(KineticError::InvalidFormat(format!(
            "attestation `{}` did not pass (exit_code={})",
            att.attest_oid, att.exit_code
        )));
    }
    if !att.verify_integrity()? {
        return Err(KineticError::InvalidFormat(format!(
            "attestation `{}` failed SHA-256 content integrity check",
            att.attest_oid
        )));
    }
    if env.payload_type != IN_TOTO_PAYLOAD_TYPE {
        return Err(KineticError::InvalidFormat(format!(
            "unexpected DSSE payloadType `{}`",
            env.payload_type
        )));
    }
    if env.signatures.is_empty() {
        return Err(KineticError::InvalidFormat(
            "DSSE envelope contains no signatures".into(),
        ));
    }
    if env.signatures.len() > MAX_DSSE_SIGNATURES {
        return Err(KineticError::InvalidFormat(format!(
            "DSSE envelope signature count {} exceeds limit {MAX_DSSE_SIGNATURES}",
            env.signatures.len()
        )));
    }
    if env.payload.len() > MAX_DSSE_PAYLOAD_B64_BYTES {
        return Err(KineticError::InvalidFormat(format!(
            "DSSE base64 payload exceeds {MAX_DSSE_PAYLOAD_BYTES} byte cap"
        )));
    }
    let payload_bytes = decode_base64_variants(&env.payload)?;
    if payload_bytes.len() > MAX_DSSE_PAYLOAD_BYTES {
        return Err(KineticError::InvalidFormat(format!(
            "DSSE decoded payload exceeds {MAX_DSSE_PAYLOAD_BYTES} byte cap"
        )));
    }

    let pae = dsse_pae(&env.payload_type, &payload_bytes);
    let mut matched_key_id: Option<String> = None;

    'outer: for entry in &env.signatures {
        let Ok(sig_bytes) = decode_base64_variants(&entry.sig) else {
            continue;
        };
        let Ok(sig_arr) = <[u8; 64]>::try_from(sig_bytes.as_slice()) else {
            continue;
        };
        let sig = Signature::from_bytes(&sig_arr);
        for vk in trusted_keys {
            let key_id = ed25519_key_id(vk);
            if let Some(req_id) = required_key_id
                && req_id != key_id
            {
                continue;
            }
            if !entry.keyid.is_empty() && entry.keyid != key_id {
                continue;
            }
            if vk.verify_strict(&pae, &sig).is_ok() {
                matched_key_id = Some(key_id);
                break 'outer;
            }
        }
    }

    let Some(key_id) = matched_key_id else {
        return Err(KineticError::InvalidFormat(match required_key_id {
            Some(req_id) => format!(
                "DSSE envelope has no valid Ed25519 signature from a trusted key matching hint `{req_id}`"
            ),
            None => "DSSE envelope has no valid Ed25519 signature from a trusted key".into(),
        }));
    };

    let statement: Value = serde_json::from_slice(&payload_bytes)?;
    verify_statement_bindings(&statement, att)?;

    Ok(VerifiedDsseAttestation {
        key_id,
        commit_oid: att.commit_oid.clone(),
        tree_oid: att.tree_oid.clone(),
        change_uid: att.change_uid.clone(),
        policy_id: att.policy_id.clone(),
    })
}

/// Strictly verify the DSSE envelope embedded in `att` against `trusted_keys`.
///
/// Fails closed on empty `trusted_keys`, non-zero `exit_code`, SHA-256 content tampering,
/// missing or oversized DSSE payload, untrusted/invalid Ed25519 signatures, or any mismatch
/// between `att` and the signed `in-toto` Statement v1 / SLSA Provenance v1.0 claims.
pub fn verify_attestation_dsse(
    att: &VerificationAttestation,
    trusted_keys: &[VerifyingKey],
) -> Result<VerifiedDsseAttestation, KineticError> {
    let env = att.dsse_envelope.as_ref().ok_or_else(|| {
        KineticError::InvalidFormat(format!(
            "attestation `{}` is missing required DSSE envelope",
            att.attest_oid
        ))
    })?;
    verify_dsse_envelope_inner(env, att, trusted_keys, None)
}

/// Wrap a [`DsseEnvelope`] and its signing [`VerifyingKey`] into a Sigstore Bundle v0.3.
pub fn to_sigstore_bundle(envelope: &DsseEnvelope, vk: &VerifyingKey) -> SigstoreBundle {
    let hint = ed25519_key_id(vk);
    SigstoreBundle {
        media_type: SIGSTORE_BUNDLE_MEDIA_TYPE.to_string(),
        verification_material: serde_json::json!({
            "publicKey": {
                "hint": hint
            },
            "tlogEntries": []
        }),
        dsse_envelope: envelope.clone(),
    }
}

/// Strictly verify a Sigstore Bundle v0.3 carrying a DSSE attestation against `att` and
/// `trusted_keys`.
///
/// Checks `mediaType == SIGSTORE_BUNDLE_MEDIA_TYPE`, enforces `verificationMaterial.publicKey.hint`
/// when present, and verifies the embedded `dsseEnvelope` fail-closed against `trusted_keys` & `att`.
pub fn verify_sigstore_bundle_dsse(
    bundle: &SigstoreBundle,
    att: &VerificationAttestation,
    trusted_keys: &[VerifyingKey],
) -> Result<VerifiedDsseAttestation, KineticError> {
    if bundle.media_type != SIGSTORE_BUNDLE_MEDIA_TYPE {
        return Err(KineticError::InvalidFormat(format!(
            "unexpected Sigstore bundle mediaType `{}`",
            bundle.media_type
        )));
    }
    if !bundle.verification_material.is_object() {
        return Err(KineticError::InvalidFormat(
            "Sigstore bundle `verificationMaterial` must be a JSON object".into(),
        ));
    }
    let required_key_id = if let Some(pk) = bundle.verification_material.get("publicKey") {
        if !pk.is_object() {
            return Err(KineticError::InvalidFormat(
                "Sigstore bundle `verificationMaterial.publicKey` must be a JSON object".into(),
            ));
        }
        if let Some(hint_val) = pk.get("hint") {
            let Some(hint) = hint_val.as_str() else {
                return Err(KineticError::InvalidFormat(
                    "Sigstore bundle `verificationMaterial.publicKey.hint` must be a string".into(),
                ));
            };
            if hint.is_empty() {
                return Err(KineticError::InvalidFormat(
                    "Sigstore bundle `verificationMaterial.publicKey.hint` must not be empty"
                        .into(),
                ));
            }
            Some(hint)
        } else {
            None
        }
    } else {
        None
    };

    verify_dsse_envelope_inner(&bundle.dsse_envelope, att, trusted_keys, required_key_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::sha256_hex;
    use crate::attest::{AttestationSpec, record_attestation};
    use tempfile::TempDir;

    fn make_attestation(
        commit_oid: &str,
        tree_oid: &str,
        exit_code: i32,
        stdout_digest: &str,
    ) -> VerificationAttestation {
        let dir = TempDir::new().unwrap();
        record_attestation(
            dir.path(),
            AttestationSpec {
                change_uid: "00000000000000000000000042".into(),
                commit_oid: commit_oid.into(),
                tree_oid: tree_oid.into(),
                command: vec!["cargo".into(), "test".into()],
                exit_code,
                stdout_digest: stdout_digest.into(),
                policy_id: "g69-ci".into(),
                actor: "ci-verifier".into(),
                prev_attest_oid: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn dsse_pae_matches_standard_v1_format() {
        let pae = dsse_pae("http://example.com/HelloWorld", b"hello world");
        assert_eq!(
            pae,
            b"DSSEv1 29 http://example.com/HelloWorld 11 hello world"
        );
        let empty = dsse_pae(IN_TOTO_PAYLOAD_TYPE, b"");
        assert_eq!(empty, b"DSSEv1 28 application/vnd.in-toto+json 0 ");
    }

    #[test]
    fn parse_ed25519_verifying_key_accepts_hex_and_base64_and_rejects_invalid() {
        let sk = SigningKey::from_bytes(&[0x11u8; 32]);
        let vk = sk.verifying_key();
        let bytes = vk.as_bytes();

        let hex_lower: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let hex_upper = hex_lower.to_ascii_uppercase();
        let b64_std = B64_STANDARD.encode(bytes);
        let b64_std_no_pad = B64_STANDARD_NO_PAD.encode(bytes);
        let b64_url = B64_URL_SAFE.encode(bytes);
        let b64_url_no_pad = B64_URL_SAFE_NO_PAD.encode(bytes);

        for candidate in [
            hex_lower,
            format!("  {hex_upper}\n"),
            b64_std,
            b64_std_no_pad,
            format!("\t{b64_url} "),
            b64_url_no_pad,
        ] {
            let parsed = parse_ed25519_verifying_key(&candidate).unwrap();
            assert_eq!(parsed.as_bytes(), vk.as_bytes());
        }

        let bad_hex = "zz".repeat(32);
        let bad_len_31 = B64_STANDARD.encode([0u8; 31]);
        let bad_len_33 = B64_STANDARD.encode([0u8; 33]);
        for bad in [
            "",
            "   ",
            "abcd",
            bad_hex.as_str(),
            bad_len_31.as_str(),
            bad_len_33.as_str(),
            "not-valid-base64!!!",
        ] {
            assert!(
                parse_ed25519_verifying_key(bad).is_err(),
                "expected error for invalid verifying key `{bad}`"
            );
        }
    }

    #[test]
    fn sign_verify_happy_path_and_sigstore_bundle_roundtrip() {
        let sk = SigningKey::from_bytes(&[0x22u8; 32]);
        let vk = sk.verifying_key();
        let commit = "a".repeat(40);
        let tree = "b".repeat(40);
        let stdout_digest = sha256_hex(b"all tests passed");

        let mut att = make_attestation(&commit, &tree, 0, &stdout_digest);
        let env = sign_attestation_dsse(&att, &sk).unwrap();
        assert_eq!(env.payload_type, IN_TOTO_PAYLOAD_TYPE);
        assert_eq!(env.signatures.len(), 1);
        assert_eq!(env.signatures[0].keyid, ed25519_key_id(&vk));
        assert_eq!(env.signatures[0].keyid.len(), 16);

        // Confirm SLSA Provenance v1.0 structure in decoded statement.
        let decoded = B64_STANDARD.decode(&env.payload).unwrap();
        let stmt: Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(stmt["_type"], IN_TOTO_STATEMENT_TYPE);
        assert_eq!(stmt["predicateType"], SLSA_PROVENANCE_V1_TYPE);
        assert_eq!(
            stmt["predicate"]["buildDefinition"]["buildType"],
            "https://arks.dev/attestation/v1"
        );
        assert_eq!(
            stmt["predicate"]["runDetails"]["builder"]["id"],
            "https://arks.dev/kinetic/verifier/v1"
        );
        assert_eq!(
            stmt["predicate"]["buildDefinition"]["resolvedDependencies"][0]["uri"],
            format!("git+commit://{commit}")
        );

        att.dsse_envelope = Some(env.clone());
        let verified = verify_attestation_dsse(&att, &[vk]).unwrap();
        assert_eq!(
            verified,
            VerifiedDsseAttestation {
                key_id: ed25519_key_id(&vk),
                commit_oid: commit.clone(),
                tree_oid: tree.clone(),
                change_uid: att.change_uid.clone(),
                policy_id: "g69-ci".into(),
            }
        );

        // Empty keyid on a valid signature still verifies against trusted key.
        let mut empty_keyid_att = att.clone();
        empty_keyid_att.dsse_envelope = Some(DsseEnvelope {
            payload_type: env.payload_type.clone(),
            payload: env.payload.clone(),
            signatures: vec![DsseSignature {
                keyid: String::new(),
                sig: env.signatures[0].sig.clone(),
            }],
        });
        assert_eq!(
            verify_attestation_dsse(&empty_keyid_att, &[vk]).unwrap(),
            verified
        );

        // Sigstore Bundle v0.3 roundtrip (including JSON serialization).
        let bundle = to_sigstore_bundle(&env, &vk);
        assert_eq!(bundle.media_type, SIGSTORE_BUNDLE_MEDIA_TYPE);
        let bundle_json = serde_json::to_vec(&bundle).unwrap();
        let roundtripped: SigstoreBundle = serde_json::from_slice(&bundle_json).unwrap();
        assert_eq!(roundtripped, bundle);
        let verified_bundle = verify_sigstore_bundle_dsse(&roundtripped, &att, &[vk]).unwrap();
        assert_eq!(verified_bundle, verified);

        // Sigstore bundle without publicKey.hint still verifies strictly against trusted_keys.
        let mut no_hint = bundle.clone();
        no_hint.verification_material = serde_json::json!({ "tlogEntries": [] });
        assert_eq!(
            verify_sigstore_bundle_dsse(&no_hint, &att, &[vk]).unwrap(),
            verified
        );

        // Wrong Sigstore mediaType fails closed.
        let mut bad_media = bundle.clone();
        bad_media.media_type = "application/vnd.dev.sigstore.bundle+json;version=0.1".into();
        assert!(verify_sigstore_bundle_dsse(&bad_media, &att, &[vk]).is_err());

        // Wrong publicKey.hint fails closed.
        let mut bad_hint = bundle;
        bad_hint.verification_material = serde_json::json!({
            "publicKey": { "hint": "0000000000000000" }
        });
        assert!(verify_sigstore_bundle_dsse(&bad_hint, &att, &[vk]).is_err());
    }

    #[test]
    fn verify_rejects_tampered_payload_tampered_signature_untrusted_and_empty_keys() {
        let sk = SigningKey::from_bytes(&[0x33u8; 32]);
        let vk = sk.verifying_key();
        let untrusted_sk = SigningKey::from_bytes(&[0x44u8; 32]);
        let untrusted_vk = untrusted_sk.verifying_key();

        let commit = "c".repeat(40);
        let tree = "d".repeat(40);
        let stdout_digest = sha256_hex(b"ok");
        let base_att = make_attestation(&commit, &tree, 0, &stdout_digest);
        let env = sign_attestation_dsse(&base_att, &sk).unwrap();

        let mut valid_att = base_att.clone();
        valid_att.dsse_envelope = Some(env.clone());

        // Empty trusted key set fails closed.
        assert!(verify_attestation_dsse(&valid_att, &[]).is_err());

        // Untrusted key fails closed.
        assert!(verify_attestation_dsse(&valid_att, &[untrusted_vk]).is_err());

        // Missing envelope fails closed.
        assert!(verify_attestation_dsse(&base_att, &[vk]).is_err());

        // Empty signatures list fails closed.
        let mut empty_sigs_att = valid_att.clone();
        empty_sigs_att.dsse_envelope = Some(DsseEnvelope {
            payload_type: env.payload_type.clone(),
            payload: env.payload.clone(),
            signatures: Vec::new(),
        });
        assert!(verify_attestation_dsse(&empty_sigs_att, &[vk]).is_err());

        // Tampered payload fails closed.
        let mut tampered_payload_bytes = B64_STANDARD.decode(&env.payload).unwrap();
        tampered_payload_bytes.push(b' ');
        let mut tampered_payload_att = valid_att.clone();
        tampered_payload_att.dsse_envelope = Some(DsseEnvelope {
            payload_type: env.payload_type.clone(),
            payload: B64_STANDARD.encode(tampered_payload_bytes),
            signatures: env.signatures.clone(),
        });
        assert!(verify_attestation_dsse(&tampered_payload_att, &[vk]).is_err());

        // Tampered signature fails closed.
        let mut sig_bytes = B64_STANDARD.decode(&env.signatures[0].sig).unwrap();
        sig_bytes[0] ^= 0x01;
        let mut tampered_sig_att = valid_att.clone();
        tampered_sig_att.dsse_envelope = Some(DsseEnvelope {
            payload_type: env.payload_type.clone(),
            payload: env.payload.clone(),
            signatures: vec![DsseSignature {
                keyid: env.signatures[0].keyid.clone(),
                sig: B64_STANDARD.encode(sig_bytes),
            }],
        });
        assert!(verify_attestation_dsse(&tampered_sig_att, &[vk]).is_err());

        // Wrong keyid on signature entry fails closed.
        let mut bad_keyid_att = valid_att.clone();
        bad_keyid_att.dsse_envelope = Some(DsseEnvelope {
            payload_type: env.payload_type.clone(),
            payload: env.payload.clone(),
            signatures: vec![DsseSignature {
                keyid: "ffffffffffffffff".into(),
                sig: env.signatures[0].sig.clone(),
            }],
        });
        assert!(verify_attestation_dsse(&bad_keyid_att, &[vk]).is_err());

        // Wrong payloadType fails closed.
        let mut bad_type_att = valid_att;
        bad_type_att.dsse_envelope = Some(DsseEnvelope {
            payload_type: "application/json".into(),
            payload: env.payload,
            signatures: env.signatures,
        });
        assert!(verify_attestation_dsse(&bad_type_att, &[vk]).is_err());
    }

    #[test]
    fn verify_rejects_mismatched_commit_tree_stdout_and_nonzero_exit() {
        let sk = SigningKey::from_bytes(&[0x55u8; 32]);
        let vk = sk.verifying_key();

        let commit_a = "1".repeat(40);
        let commit_b = "9".repeat(40);
        let tree_a = "2".repeat(40);
        let tree_b = "8".repeat(40);
        let stdout_a = sha256_hex(b"stdout-a");
        let stdout_b = sha256_hex(b"stdout-b");

        let att_a = make_attestation(&commit_a, &tree_a, 0, &stdout_a);
        let env_a = sign_attestation_dsse(&att_a, &sk).unwrap();

        // Envelope from commit A transplanted onto valid attestation for commit B fails closed.
        let mut att_wrong_commit = make_attestation(&commit_b, &tree_a, 0, &stdout_a);
        att_wrong_commit.dsse_envelope = Some(env_a.clone());
        assert!(verify_attestation_dsse(&att_wrong_commit, &[vk]).is_err());

        // Envelope from tree A transplanted onto valid attestation for tree B fails closed.
        let mut att_wrong_tree = make_attestation(&commit_a, &tree_b, 0, &stdout_a);
        att_wrong_tree.dsse_envelope = Some(env_a.clone());
        assert!(verify_attestation_dsse(&att_wrong_tree, &[vk]).is_err());

        // Envelope from stdout A transplanted onto valid attestation for stdout B fails closed.
        let mut att_wrong_stdout = make_attestation(&commit_a, &tree_a, 0, &stdout_b);
        att_wrong_stdout.dsse_envelope = Some(env_a);
        assert!(verify_attestation_dsse(&att_wrong_stdout, &[vk]).is_err());

        // Signed attestation with non-zero exit_code fails closed.
        let mut att_failed = make_attestation(&commit_a, &tree_a, 1, &stdout_a);
        let env_failed = sign_attestation_dsse(&att_failed, &sk).unwrap();
        att_failed.dsse_envelope = Some(env_failed);
        assert!(verify_attestation_dsse(&att_failed, &[vk]).is_err());
    }
}
