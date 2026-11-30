//! Pure-Rust NaCl/libsodium SealedBox (`crypto_box_seal`) for encrypting
//! GitHub Actions secrets client-side against a repository/org/environment
//! X25519 public key (zero C libsodium FFI; built atop `x25519-dalek` 3.x /
//! `curve25519-dalek` 5.1+, `HSalsa20`, `BLAKE2b-192`, and `XSalsa20Poly1305`).
//!
//! Primary references:
//! - GitHub REST API Actions Secrets: https://docs.github.com/en/rest/actions/secrets
//! - Libsodium Sealed Boxes (`crypto_box_seal`):
//!   1. Generate ephemeral X25519 keypair `(sk_e, pk_e)`.
//!   2. Derive shared secret `s = X25519(sk_e, pk_r)` and NaCl `crypto_box_beforenm` key
//!      `k = HSalsa20(s, 0^16)`.
//!   3. Derive 24-byte nonce `n = BLAKE2b-192(pk_e || pk_r)`.
//!   4. Encrypt `c = XSalsa20Poly1305(k, n, plaintext)` and emit `pk_e || c` (48-byte overhead).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use blake2::digest::consts::U24;
use blake2::{Blake2b, Digest as _};
use crypto_secretbox::aead::Aead as _;
use crypto_secretbox::{KeyInit as _, Nonce, XSalsa20Poly1305};
use salsa20::cipher::typenum::U10;
use salsa20::hsalsa;
use x25519_dalek::{PublicKey, StaticSecret};

fn derive_box_key(shared_secret: &[u8; 32]) -> [u8; 32] {
    let key = salsa20::Key::from_slice(shared_secret);
    let zero_nonce = [0u8; 16].into();
    let derived = hsalsa::<U10>(key, &zero_nonce);
    let mut out = [0u8; 32];
    out.copy_from_slice(derived.as_slice());
    out
}

fn derive_seal_nonce(ephemeral_pk: &[u8; 32], recipient_pk: &[u8; 32]) -> [u8; 24] {
    let mut hasher = Blake2b::<U24>::new();
    hasher.update(ephemeral_pk);
    hasher.update(recipient_pk);
    let digest = hasher.finalize();
    let mut out = [0u8; 24];
    out.copy_from_slice(&digest);
    out
}

fn seal_with_ephemeral(
    ephemeral_sk: &StaticSecret,
    recipient_pk: &PublicKey,
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    let ephemeral_pk = PublicKey::from(ephemeral_sk);
    let shared = ephemeral_sk.diffie_hellman(recipient_pk);
    let box_key = derive_box_key(shared.as_bytes());
    let nonce_bytes = derive_seal_nonce(ephemeral_pk.as_bytes(), recipient_pk.as_bytes());

    let cipher = XSalsa20Poly1305::new((&box_key).into());
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|e| format!("sealed-box encryption failed: {e}"))?;

    let mut out = Vec::with_capacity(32 + ciphertext.len());
    out.extend_from_slice(ephemeral_pk.as_bytes());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Seal `plaintext` for the Base64-encoded 32-byte X25519 `public_key_b64`,
/// returning the Base64-encoded libsodium sealed box wire payload.
pub fn seal_secret_base64(public_key_b64: &str, plaintext: &[u8]) -> Result<String, String> {
    let raw_pk = B64
        .decode(public_key_b64.trim())
        .map_err(|e| format!("invalid base64 public key: {e}"))?;
    let pk_bytes: [u8; 32] = raw_pk.try_into().map_err(|v: Vec<u8>| {
        format!(
            "invalid X25519 public key length: expected 32 bytes, got {}",
            v.len()
        )
    })?;
    let recipient_pk = PublicKey::from(pk_bytes);
    let ephemeral_sk = StaticSecret::random();
    let sealed = seal_with_ephemeral(&ephemeral_sk, &recipient_pk, plaintext)?;
    Ok(B64.encode(sealed))
}

#[cfg(test)]
pub(crate) fn unseal_raw(recipient_sk: &StaticSecret, sealed: &[u8]) -> Result<Vec<u8>, String> {
    if sealed.len() < 48 {
        return Err("sealed payload shorter than 48-byte header+tag".into());
    }
    let mut eph_bytes = [0u8; 32];
    eph_bytes.copy_from_slice(&sealed[..32]);
    let ephemeral_pk = PublicKey::from(eph_bytes);
    let recipient_pk = PublicKey::from(recipient_sk);

    let shared = recipient_sk.diffie_hellman(&ephemeral_pk);
    let box_key = derive_box_key(shared.as_bytes());
    let nonce_bytes = derive_seal_nonce(ephemeral_pk.as_bytes(), recipient_pk.as_bytes());

    let cipher = XSalsa20Poly1305::new((&box_key).into());
    let nonce = Nonce::from_slice(&nonce_bytes);
    cipher
        .decrypt(nonce, &sealed[32..])
        .map_err(|e| format!("sealed-box decryption failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_box_roundtrip_and_overhead() {
        let sk = StaticSecret::random();
        let pk_b64 = B64.encode(PublicKey::from(&sk).as_bytes());
        let secret = b"super-secret-token-value-12345";

        let sealed_b64_1 = seal_secret_base64(&pk_b64, secret).expect("seal 1");
        let sealed_b64_2 = seal_secret_base64(&pk_b64, secret).expect("seal 2");
        // Fresh ephemeral key per call -> distinct ciphertexts.
        assert_ne!(sealed_b64_1, sealed_b64_2);

        let raw = B64.decode(&sealed_b64_1).expect("decode b64");
        // CRYPTO_BOX_SEALBYTES = 32 (ephemeral pk) + 16 (Poly1305 MAC) = 48.
        assert_eq!(raw.len(), secret.len() + 48);

        let opened = unseal_raw(&sk, &raw).expect("recipient must unseal");
        assert_eq!(opened, secret);
    }

    #[test]
    fn sealed_box_tampered_ciphertext_fails_closed() {
        let sk = StaticSecret::random();
        let pk_b64 = B64.encode(PublicKey::from(&sk).as_bytes());
        let mut raw = B64
            .decode(seal_secret_base64(&pk_b64, b"secret").expect("seal"))
            .expect("decode");
        raw[40] ^= 0x01;
        assert!(unseal_raw(&sk, &raw).is_err());
    }

    #[test]
    fn rejects_invalid_public_keys_fail_closed() {
        assert!(seal_secret_base64("not!!base64", b"x").is_err());
        assert!(seal_secret_base64(&B64.encode([0u8; 16]), b"x").is_err());
    }
}
