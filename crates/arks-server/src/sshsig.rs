//! OpenSSH `SSHSIG` commit signature verification (I-7) per
//! `.spec/sot/identity-and-access.sot.md` and OpenSSH `PROTOCOL.sshsig`.
//!
//! Produces an honest 4-state verdict:
//! - `Verified { signer, fingerprint }` — valid `ssh-ed25519` signature matching a registered user key
//! - `UnverifiedUnknownKey { fingerprint }` — cryptographically valid `ssh-ed25519` signature, but key is not registered in `ForgeStore`
//! - `BadSignature` — malformed `SSHSIG` armor or signature verification failure
//! - `Unsigned` — no `gpgsig` header present on the commit

use crate::web_ui::auth_api::ssh_key_fingerprint;
use crate::web_ui::store::ForgeStore;
use base64::Engine as _;
use ed25519_dalek::{Signature, Verifier as _, VerifyingKey};
use sha2::{Digest, Sha256, Sha512};

const SSHSIG_MAGIC: &[u8; 6] = b"SSHSIG";
const BEGIN_ARMOR: &str = "-----BEGIN SSH SIGNATURE-----";
const END_ARMOR: &str = "-----END SSH SIGNATURE-----";

/// 4-state commit signature verification verdict (I-7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitSigStatus {
    Verified { signer: String, fingerprint: String },
    UnverifiedUnknownKey { fingerprint: String },
    BadSignature,
    Unsigned,
}

impl CommitSigStatus {
    pub fn badge_label(&self) -> Option<String> {
        match self {
            Self::Verified { signer, .. } => Some(format!("Verified (@{signer})")),
            Self::UnverifiedUnknownKey { .. } => Some("Unverified (unknown key)".into()),
            Self::BadSignature => Some("Bad signature".into()),
            Self::Unsigned => None,
        }
    }
}

/// Extract `(gpgsig_value, unsigned_commit_payload)` from a raw Git commit object body.
pub fn split_commit_gpgsig(raw_commit: &[u8]) -> (Option<String>, Vec<u8>) {
    let text = String::from_utf8_lossy(raw_commit);
    let mut sig_lines: Vec<String> = Vec::new();
    let mut unsigned_lines: Vec<&str> = Vec::new();
    let mut in_headers = true;
    let mut in_sig = false;

    for line in text.split('\n') {
        if in_headers {
            if line.is_empty() {
                in_headers = false;
                in_sig = false;
                unsigned_lines.push(line);
                continue;
            }
            if let Some(rest) = line.strip_prefix("gpgsig ") {
                in_sig = true;
                sig_lines.push(rest.to_string());
                continue;
            }
            if in_sig {
                if let Some(cont) = line.strip_prefix(' ') {
                    sig_lines.push(cont.to_string());
                    continue;
                }
                in_sig = false;
            }
            unsigned_lines.push(line);
        } else {
            unsigned_lines.push(line);
        }
    }

    if sig_lines.is_empty() {
        (None, raw_commit.to_vec())
    } else {
        (
            Some(sig_lines.join("\n")),
            unsigned_lines.join("\n").into_bytes(),
        )
    }
}

/// Verify an OpenSSH `SSHSIG` signature over `signed_payload` against registered keys in `store`.
/// Returns `None` if `sig_armor` is not an OpenSSH signature (e.g., OpenPGP/X.509 — caller should
/// fall back to `"Signed (unverified)"`).
pub fn verify_commit_sshsig(
    sig_armor: &str,
    signed_payload: &[u8],
    store: &ForgeStore,
) -> Option<CommitSigStatus> {
    if !sig_armor.contains(BEGIN_ARMOR) {
        return None;
    }
    Some(verify_sshsig_inner(sig_armor, signed_payload, store))
}

fn verify_sshsig_inner(
    sig_armor: &str,
    signed_payload: &[u8],
    store: &ForgeStore,
) -> CommitSigStatus {
    let Some(blob) = decode_sshsig_armor(sig_armor) else {
        return CommitSigStatus::BadSignature;
    };
    let Some(parsed) = parse_sshsig_blob(&blob) else {
        return CommitSigStatus::BadSignature;
    };
    if parsed.namespace != "git" {
        return CommitSigStatus::BadSignature;
    }

    // Parse ssh-ed25519 public key wire blob: string("ssh-ed25519") || string(32-byte key).
    let Some((pk_type, pk_bytes)) = parse_ed25519_wire_pubkey(&parsed.pubkey_blob) else {
        return CommitSigStatus::BadSignature;
    };
    if pk_type != "ssh-ed25519" {
        return CommitSigStatus::BadSignature;
    }
    let Ok(verifying_key) = VerifyingKey::from_bytes(&pk_bytes) else {
        return CommitSigStatus::BadSignature;
    };

    // Parse signature wire blob: string("ssh-ed25519") || string(64-byte sig).
    let Some(sig_bytes) = parse_ed25519_wire_sig(&parsed.sig_blob) else {
        return CommitSigStatus::BadSignature;
    };
    let signature = Signature::from_bytes(&sig_bytes);

    // Compute H(signed_payload) per PROTOCOL.sshsig.
    let hashed_msg: Vec<u8> = match parsed.hash_alg.as_str() {
        "sha256" => Sha256::digest(signed_payload).to_vec(),
        "sha512" => Sha512::digest(signed_payload).to_vec(),
        _ => return CommitSigStatus::BadSignature,
    };

    // Build signed wrapper: "SSHSIG" || string(namespace) || string(reserved) || string(hash_alg) || string(H(msg))
    let mut to_verify = Vec::with_capacity(64 + hashed_msg.len());
    to_verify.extend_from_slice(SSHSIG_MAGIC);
    put_ssh_string(&mut to_verify, parsed.namespace.as_bytes());
    put_ssh_string(&mut to_verify, &parsed.reserved);
    put_ssh_string(&mut to_verify, parsed.hash_alg.as_bytes());
    put_ssh_string(&mut to_verify, &hashed_msg);

    if verifying_key.verify(&to_verify, &signature).is_err() {
        return CommitSigStatus::BadSignature;
    }

    let fp_b64 = base64::engine::general_purpose::STANDARD_NO_PAD
        .encode(Sha256::digest(&parsed.pubkey_blob));
    let fingerprint = format!("SHA256:{fp_b64}");

    // Check against all registered user SSH keys in ForgeStore.
    for u in &store.users {
        for k in &u.ssh_keys {
            let k_fp = if !k.fingerprint.is_empty() {
                Some(k.fingerprint.clone())
            } else {
                ssh_key_fingerprint(&k.public_key)
            };
            if k_fp.as_deref() == Some(fingerprint.as_str()) {
                return CommitSigStatus::Verified {
                    signer: u.username.clone(),
                    fingerprint,
                };
            }
        }
    }
    CommitSigStatus::UnverifiedUnknownKey { fingerprint }
}

struct ParsedSshSig {
    pubkey_blob: Vec<u8>,
    namespace: String,
    reserved: Vec<u8>,
    hash_alg: String,
    sig_blob: Vec<u8>,
}

fn decode_sshsig_armor(armor: &str) -> Option<Vec<u8>> {
    let start = armor.find(BEGIN_ARMOR)? + BEGIN_ARMOR.len();
    let end = armor[start..].find(END_ARMOR)?;
    let b64: String = armor[start..start + end]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

fn read_u32(data: &[u8], off: &mut usize) -> Option<u32> {
    if *off + 4 > data.len() {
        return None;
    }
    let v = u32::from_be_bytes([data[*off], data[*off + 1], data[*off + 2], data[*off + 3]]);
    *off += 4;
    Some(v)
}

fn read_ssh_string<'a>(data: &'a [u8], off: &mut usize) -> Option<&'a [u8]> {
    let len = read_u32(data, off)? as usize;
    if *off + len > data.len() {
        return None;
    }
    let slice = &data[*off..*off + len];
    *off += len;
    Some(slice)
}

fn put_ssh_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn parse_sshsig_blob(data: &[u8]) -> Option<ParsedSshSig> {
    if data.len() < 10 || &data[..6] != SSHSIG_MAGIC {
        return None;
    }
    let mut off = 6usize;
    let version = read_u32(data, &mut off)?;
    if version != 1 {
        return None;
    }
    let pubkey_blob = read_ssh_string(data, &mut off)?.to_vec();
    let namespace = std::str::from_utf8(read_ssh_string(data, &mut off)?)
        .ok()?
        .to_string();
    let reserved = read_ssh_string(data, &mut off)?.to_vec();
    let hash_alg = std::str::from_utf8(read_ssh_string(data, &mut off)?)
        .ok()?
        .to_string();
    let sig_blob = read_ssh_string(data, &mut off)?.to_vec();
    Some(ParsedSshSig {
        pubkey_blob,
        namespace,
        reserved,
        hash_alg,
        sig_blob,
    })
}

fn parse_ed25519_wire_pubkey(blob: &[u8]) -> Option<(String, [u8; 32])> {
    let mut off = 0usize;
    let alg = std::str::from_utf8(read_ssh_string(blob, &mut off)?)
        .ok()?
        .to_string();
    let key = read_ssh_string(blob, &mut off)?;
    if key.len() != 32 {
        return None;
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(key);
    Some((alg, arr))
}

fn parse_ed25519_wire_sig(blob: &[u8]) -> Option<[u8; 64]> {
    let mut off = 0usize;
    let alg = std::str::from_utf8(read_ssh_string(blob, &mut off)?).ok()?;
    if alg != "ssh-ed25519" {
        return None;
    }
    let sig = read_ssh_string(blob, &mut off)?;
    if sig.len() != 64 {
        return None;
    }
    let mut arr = [0u8; 64];
    arr.copy_from_slice(sig);
    Some(arr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::store::{SshKeyRecord, UserAccount};
    use ed25519_dalek::{Signer as _, SigningKey};

    fn make_test_sshsig(sk: &SigningKey, payload: &[u8]) -> (String, String) {
        let vk = sk.verifying_key();
        let mut pk_blob = Vec::new();
        put_ssh_string(&mut pk_blob, b"ssh-ed25519");
        put_ssh_string(&mut pk_blob, vk.as_bytes());
        let pubkey_line = format!(
            "ssh-ed25519 {}",
            base64::engine::general_purpose::STANDARD.encode(&pk_blob)
        );

        let hashed = Sha512::digest(payload);
        let mut to_sign = Vec::new();
        to_sign.extend_from_slice(SSHSIG_MAGIC);
        put_ssh_string(&mut to_sign, b"git");
        put_ssh_string(&mut to_sign, b"");
        put_ssh_string(&mut to_sign, b"sha512");
        put_ssh_string(&mut to_sign, &hashed);

        let sig = sk.sign(&to_sign);
        let mut sig_blob = Vec::new();
        put_ssh_string(&mut sig_blob, b"ssh-ed25519");
        put_ssh_string(&mut sig_blob, &sig.to_bytes());

        let mut raw = Vec::new();
        raw.extend_from_slice(SSHSIG_MAGIC);
        raw.extend_from_slice(&1u32.to_be_bytes());
        put_ssh_string(&mut raw, &pk_blob);
        put_ssh_string(&mut raw, b"git");
        put_ssh_string(&mut raw, b"");
        put_ssh_string(&mut raw, b"sha512");
        put_ssh_string(&mut raw, &sig_blob);

        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let armor = format!("{BEGIN_ARMOR}\n{b64}\n{END_ARMOR}");
        (pubkey_line, armor)
    }

    #[test]
    fn sshsig_verifies_registered_key_flags_unknown_key_and_rejects_tampered_payload() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let payload = b"tree 0000000000000000000000000000000000000000\n\nhello\n";
        let (pubkey_line, armor) = make_test_sshsig(&sk, payload);

        // 1. Unknown key -> UnverifiedUnknownKey
        let empty_store = ForgeStore::default();
        let st1 = verify_commit_sshsig(&armor, payload, &empty_store).unwrap();
        assert!(matches!(st1, CommitSigStatus::UnverifiedUnknownKey { .. }));
        assert_eq!(
            st1.badge_label().as_deref(),
            Some("Unverified (unknown key)")
        );

        // 2. Registered key -> Verified
        let mut store = ForgeStore::default();
        store.users.push(UserAccount {
            username: "alice".into(),
            password_hash: "x".into(),
            role: "admin".into(),
            ssh_keys: vec![SshKeyRecord {
                title: "laptop".into(),
                public_key: pubkey_line.clone(),
                added_at: 1,
                fingerprint: ssh_key_fingerprint(&pubkey_line).unwrap(),
            }],
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        let st2 = verify_commit_sshsig(&armor, payload, &store).unwrap();
        assert!(matches!(st2, CommitSigStatus::Verified { ref signer, .. } if signer == "alice"));

        // 3. Tampered payload -> BadSignature
        let st3 = verify_commit_sshsig(&armor, b"tampered", &store).unwrap();
        assert_eq!(st3, CommitSigStatus::BadSignature);
        assert_eq!(st3.badge_label().as_deref(), Some("Bad signature"));

        // 4. Non-SSHSIG (OpenPGP) -> None (caller falls back to Signed (unverified))
        assert!(verify_commit_sshsig("-----BEGIN PGP SIGNATURE-----", payload, &store).is_none());
    }
}
