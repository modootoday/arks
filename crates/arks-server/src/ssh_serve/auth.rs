use super::{HostEd25519, probe_authorized_keys, read_ssh_bytes, sign_ssh_ed25519};
use crate::ssh_pq_crypto::{
    is_supported_openssh_cert_type, parse_ecdsa_p256_public_blob, parse_sk_ecdsa_p256_public_blob,
    parse_sk_ed25519_public_blob, verify_openssh_user_cert, verify_ssh_user_key_signature,
};
use crate::web_ui::store::ForgeStore;
use ed25519_dalek::{Signer, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// One authorized SSH user public key entry parsed from `authorized_keys`.
struct AuthorizedUserKey {
    key_type: String,
    blob: Vec<u8>,
    /// Username extracted from an immediately preceding `# <user> (<title>)` comment line, if any.
    comment_user: Option<String>,
    no_touch_required: bool,
    verify_required: bool,
}

/// Authorized user keys and trusted CA public key blobs parsed from `authorized_keys`
/// and optional `ARKS_SERVE_SSH_TRUSTED_USER_CA_KEYS`.
struct AuthorizedKeysData {
    user_keys: Vec<AuthorizedUserKey>,
    trusted_ca_blobs: Vec<Vec<u8>>,
}

/// Authenticated SSH identity captured from `SSH_MSG_USERAUTH_REQUEST` + verified key/cert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SshAuthIdentity {
    /// Raw username sent in `SSH_MSG_USERAUTH_REQUEST`.
    pub(super) request_user: String,
    /// Username extracted from `# <user> (<title>)` in `authorized_keys`, or CA-verified principal.
    pub(super) key_comment_user: Option<String>,
    /// Verified SSH wire public key blob (or inner key blob for certificates).
    pub(super) public_blob: Vec<u8>,
}

/// Extract `<user>` from a `sync_authorized_keys` comment line of the form `# <user> (<title>)`.
fn parse_authorized_keys_comment_user(comment_line: &str) -> Option<String> {
    let rest = comment_line.trim().strip_prefix('#')?.trim();
    let (user_part, title_part) = rest.split_once('(')?;
    if !title_part.ends_with(')') {
        return None;
    }
    let user = user_part.trim();
    if user.is_empty()
        || user.len() > 80
        || user.starts_with('.')
        || !user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    Some(user.to_string())
}

fn is_supported_user_key_type(alg: &str) -> bool {
    matches!(
        alg,
        "ssh-ed25519"
            | crate::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH
            | "ecdsa-sha2-nistp256"
            | crate::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH
    )
}

fn is_supported_ca_key_type(alg: &str) -> bool {
    matches!(alg, "ssh-ed25519" | "ecdsa-sha2-nistp256")
}

fn validate_user_key_blob(alg: &str, blob: &[u8]) -> bool {
    match alg {
        "ssh-ed25519" => parse_ssh_ed25519_verifying(blob).is_some(),
        crate::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH => parse_sk_ed25519_public_blob(blob).is_ok(),
        "ecdsa-sha2-nistp256" => parse_ecdsa_p256_public_blob(blob).is_ok(),
        crate::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH => {
            parse_sk_ecdsa_p256_public_blob(blob).is_ok()
        }
        _ => false,
    }
}

/// Split an `authorized_keys` line into `(optional_options, key_type, base64_blob)` respecting
/// quoted option values (e.g., `command="..."`).
fn split_authorized_key_tokens(line: &str) -> Option<(Option<&str>, &str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    // Check if the first whitespace-delimited token is already a key type.
    let mut simple = trimmed.split_whitespace();
    let first = simple.next()?;
    if is_supported_user_key_type(first) {
        let b64 = simple.next()?;
        return Some((None, first, b64));
    }
    // Scan past options field, skipping whitespace inside double quotes.
    let bytes = trimmed.as_bytes();
    let mut idx = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    while idx < bytes.len() {
        let b = bytes[idx];
        if escaped {
            escaped = false;
        } else if b == b'\\' && in_quotes {
            escaped = true;
        } else if b == b'"' {
            in_quotes = !in_quotes;
        } else if b.is_ascii_whitespace() && !in_quotes {
            break;
        }
        idx += 1;
    }
    if idx >= bytes.len() {
        return None;
    }
    let opts = &trimmed[..idx];
    let rest = trimmed[idx..].trim_start();
    let mut rest_parts = rest.split_whitespace();
    let alg = rest_parts.next()?;
    let b64 = rest_parts.next()?;
    if !is_supported_user_key_type(alg) {
        return None;
    }
    Some((Some(opts), alg, b64))
}

fn options_contain_flag(opts: &str, flag: &str) -> bool {
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut tokens = Vec::new();
    for ch in opts.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' && in_quotes {
            escaped = true;
        } else if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == ',' && !in_quotes {
            tokens.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        tokens.push(cur.trim().to_string());
    }
    tokens.iter().any(|t| t == flag)
}

/// Parse one OpenSSH public key line (Ed25519, FIDO2 `sk-*`, or ECDSA P-256) into
/// `(key_type, wire_blob)`.
fn parse_authorized_user_key_line(line: &str) -> Option<(String, Vec<u8>)> {
    let (_opts, alg, b64) = split_authorized_key_tokens(line)?;
    let blob = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64).ok()?;
    if !validate_user_key_blob(alg, &blob) {
        return None;
    }
    Some((alg.to_string(), blob))
}

/// Parse a CA public key line (`@cert-authority [pattern] <alg> <b64>` or `<alg> <b64>`).
fn parse_ca_key_line(line: &str) -> Option<Vec<u8>> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }
    let (alg, b64) = if parts[0] == "@cert-authority" {
        if parts.len() >= 3 && is_supported_ca_key_type(parts[1]) {
            (parts[1], parts[2])
        } else if parts.len() >= 4 && is_supported_ca_key_type(parts[2]) {
            (parts[2], parts[3])
        } else {
            return None;
        }
    } else if parts.len() >= 2 && is_supported_ca_key_type(parts[0]) {
        (parts[0], parts[1])
    } else if let Some((Some(opts), alg, b64)) = split_authorized_key_tokens(trimmed) {
        if options_contain_flag(opts, "cert-authority") && is_supported_ca_key_type(alg) {
            (alg, b64)
        } else {
            return None;
        }
    } else {
        return None;
    };
    let blob = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64).ok()?;
    if !validate_user_key_blob(alg, &blob) {
        return None;
    }
    Some(blob)
}

/// Load trusted CA public key blobs from a file path or inline newline-separated key lines.
fn load_trusted_ca_keys_from_spec(spec: &str, out: &mut Vec<Vec<u8>>) {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return;
    }
    let path = Path::new(trimmed);
    if path.is_file() {
        if let Ok(raw) = std::fs::read_to_string(path) {
            for line in raw.lines() {
                if let Some(blob) = parse_ca_key_line(line) {
                    if !out.contains(&blob) {
                        out.push(blob);
                    }
                }
            }
        }
        return;
    }
    for line in trimmed.lines() {
        if let Some(blob) = parse_ca_key_line(line) {
            if !out.contains(&blob) {
                out.push(blob);
            }
        }
    }
}

/// Load authorized user keys (Ed25519, FIDO2 `sk-*`, ECDSA P-256) and trusted User CA keys
/// from `authorized_keys` (including `@cert-authority` / `cert-authority` lines) and
/// `ARKS_SERVE_SSH_TRUSTED_USER_CA_KEYS`, capturing `# <user> (<title>)` ownership comments.
fn load_authorized_keys_data(authorized_keys: &Path) -> AuthorizedKeysData {
    let mut data = AuthorizedKeysData {
        user_keys: Vec::new(),
        trusted_ca_blobs: Vec::new(),
    };
    if let Ok(raw) = std::fs::read_to_string(authorized_keys) {
        let mut pending_comment_user: Option<String> = None;
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() {
                pending_comment_user = None;
                continue;
            }
            if line.starts_with('#') {
                pending_comment_user = parse_authorized_keys_comment_user(line);
                continue;
            }
            let comment_user = pending_comment_user.take();
            if line.starts_with("@cert-authority") {
                if let Some(ca_blob) = parse_ca_key_line(line) {
                    if !data.trusted_ca_blobs.contains(&ca_blob) {
                        data.trusted_ca_blobs.push(ca_blob);
                    }
                }
                continue;
            }
            if let Some((opts, alg, b64)) = split_authorized_key_tokens(line) {
                let is_ca = opts
                    .map(|o| options_contain_flag(o, "cert-authority"))
                    .unwrap_or(false);
                if let Ok(blob) =
                    base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64)
                {
                    if is_ca {
                        if is_supported_ca_key_type(alg)
                            && validate_user_key_blob(alg, &blob)
                            && !data.trusted_ca_blobs.contains(&blob)
                        {
                            data.trusted_ca_blobs.push(blob);
                        }
                        continue;
                    }
                    if validate_user_key_blob(alg, &blob) {
                        let no_touch_required = opts
                            .map(|o| options_contain_flag(o, "no-touch-required"))
                            .unwrap_or(false);
                        let verify_required = opts
                            .map(|o| options_contain_flag(o, "verify-required"))
                            .unwrap_or(false);
                        data.user_keys.push(AuthorizedUserKey {
                            key_type: alg.to_string(),
                            blob,
                            comment_user,
                            no_touch_required,
                            verify_required,
                        });
                    }
                }
            }
        }
    }
    if let Ok(ca_spec) = std::env::var("ARKS_SERVE_SSH_TRUSTED_USER_CA_KEYS") {
        load_trusted_ca_keys_from_spec(&ca_spec, &mut data.trusted_ca_blobs);
    }
    data
}

/// Verify a non-certificate publickey signature against `authorized_keys`
/// (supports `ssh-ed25519`, `sk-ssh-ed25519 (OpenSSH)`, `ecdsa-sha2-nistp256`,
/// `sk-ecdsa-sha2-nistp256 (OpenSSH)`). Returns `Ok(comment_user)` on success.
pub(super) fn verify_publickey_against_authorized(
    authorized_keys: &Path,
    public_blob: &[u8],
    challenge: &[u8],
    signature_blob: &[u8],
) -> Result<Option<String>, String> {
    let data = load_authorized_keys_data(authorized_keys);
    if data.user_keys.is_empty() {
        return Err("authorized_keys has no supported public key lines".into());
    }
    let presented_vk = parse_ssh_ed25519_verifying(public_blob);
    let Some(matched) = data.user_keys.iter().find(|entry| {
        entry.blob.as_slice() == public_blob
            || presented_vk.as_ref().is_some_and(|vk| {
                parse_ssh_ed25519_verifying(&entry.blob)
                    .is_some_and(|stored| stored.as_bytes() == vk.as_bytes())
            })
    }) else {
        return Err("public key not in authorized_keys".into());
    };
    verify_ssh_user_key_signature(
        public_blob,
        challenge,
        signature_blob,
        !matched.no_touch_required,
        matched.verify_required,
    )?;
    Ok(matched.comment_user.clone())
}

/// Check a `publickey` query (`has_sig == false`) against `authorized_keys` and trusted user CAs.
pub(super) fn is_publickey_or_cert_authorized(
    authorized_keys: &Path,
    alg: &str,
    pubkey_blob: &[u8],
    request_user: &str,
) -> bool {
    let data = load_authorized_keys_data(authorized_keys);
    if is_supported_openssh_cert_type(alg) {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        return verify_openssh_user_cert(
            pubkey_blob,
            &data.trusted_ca_blobs,
            request_user,
            now_unix,
        )
        .is_ok_and(|cert| cert.cert_type_name == alg);
    }
    if !is_supported_user_key_type(alg) {
        return false;
    }
    data.user_keys.iter().any(|entry| {
        entry.key_type == alg
            && entry.blob.as_slice() == pubkey_blob
            && (!entry.verify_required
                || matches!(
                    entry.key_type.as_str(),
                    crate::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH
                        | crate::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH
                ))
    })
}

/// Verify a signed `publickey` auth request (direct key OR OpenSSH v01 user certificate).
/// Returns `(comment_or_cert_user, effective_inner_pubkey_blob)` on success.
pub(super) fn verify_userauth_publickey_or_cert(
    authorized_keys: &Path,
    alg: &str,
    pubkey_blob: &[u8],
    request_user: &str,
    challenge: &[u8],
    signature_blob: &[u8],
) -> Result<(Option<String>, Vec<u8>), String> {
    let data = load_authorized_keys_data(authorized_keys);
    if is_supported_openssh_cert_type(alg) {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let cert =
            verify_openssh_user_cert(pubkey_blob, &data.trusted_ca_blobs, request_user, now_unix)?;
        if cert.cert_type_name != alg {
            return Err(format!(
                "cert algorithm mismatch: header={alg}, blob={}",
                cert.cert_type_name
            ));
        }
        verify_ssh_user_key_signature(
            &cert.inner_key_blob,
            challenge,
            signature_blob,
            !cert.no_touch_required,
            cert.require_user_verification,
        )?;
        // Only bind the principal as an attested identity when the CA explicitly named
        // valid_principals (wildcard certs with empty principals stay subject to single-user rules).
        let attested_user = if cert.valid_principals.is_empty() {
            None
        } else {
            Some(request_user.to_string())
        };
        return Ok((attested_user, cert.inner_key_blob));
    }

    if !is_supported_user_key_type(alg) {
        return Err(format!("unsupported publickey algorithm: {alg}"));
    }
    let presented_vk = parse_ssh_ed25519_verifying(pubkey_blob);
    let Some(matched) = data.user_keys.iter().find(|entry| {
        entry.key_type == alg
            && (entry.blob.as_slice() == pubkey_blob
                || presented_vk.as_ref().is_some_and(|vk| {
                    parse_ssh_ed25519_verifying(&entry.blob)
                        .is_some_and(|stored| stored.as_bytes() == vk.as_bytes())
                }))
    }) else {
        return Err("public key not in authorized_keys".into());
    };
    verify_ssh_user_key_signature(
        pubkey_blob,
        challenge,
        signature_blob,
        !matched.no_touch_required,
        matched.verify_required,
    )?;
    Ok((matched.comment_user.clone(), pubkey_blob.to_vec()))
}

/// Resolve the effective authenticated username for an SSH session against `ForgeStore` (`SEC-02`).
///
/// Trust precedence prevents login-name spoofing:
/// 1. Cryptographic match of the verified key against `store.users[*].ssh_keys`.
/// 2. Key-matched `# <user> (<title>)` annotation from `authorized_keys` (or CA-attested
///    principal), cross-checked against `store.users` when users are configured.
/// 3. `SSH_MSG_USERAUTH_REQUEST` username ONLY in single-user mode (`store.users.is_empty()`);
///    when `ForgeStore` users exist, never fall back to an untrusted `request_user` even for
///    keyless accounts.
pub(super) fn resolve_ssh_identity(store: &ForgeStore, auth: &SshAuthIdentity) -> Option<String> {
    if store.corrupt {
        return None;
    }
    let presented_vk = parse_ssh_ed25519_verifying(&auth.public_blob);

    // 1. Direct cryptographic key match inside ForgeStore user records.
    if !auth.public_blob.is_empty() {
        for acct in &store.users {
            for rec in &acct.ssh_keys {
                if let Some((_alg, stored_blob)) =
                    parse_authorized_user_key_line(rec.public_key.trim())
                {
                    if stored_blob.as_slice() == auth.public_blob.as_slice() {
                        return Some(acct.username.clone());
                    }
                    if let (Some(vk), Some(stored_vk)) = (
                        presented_vk.as_ref(),
                        parse_ssh_ed25519_verifying(&stored_blob),
                    ) {
                        if stored_vk.as_bytes() == vk.as_bytes() {
                            return Some(acct.username.clone());
                        }
                    }
                }
            }
        }
    }

    // 2. `# <user> (<title>)` ownership annotation from `authorized_keys` or CA principal.
    if let Some(ref comment_user) = auth.key_comment_user {
        let cu = comment_user.trim();
        if !cu.is_empty() {
            if store.users.is_empty() {
                return Some(cu.to_string());
            }
            if let Some(acct) = store.users.iter().find(|u| u.username == cu) {
                return Some(acct.username.clone());
            }
            // Key explicitly belongs to an unknown user; never fall back to request_user.
            return None;
        }
    }

    // 3. Fallback to SSH `USERAUTH_REQUEST` username ONLY in single-user mode
    // (`store.users.is_empty()`). When `ForgeStore` accounts exist, fail closed
    // so an unannotated key cannot impersonate keyless accounts via `request_user`.
    if !store.users.is_empty() {
        return None;
    }
    let req_user = auth.request_user.trim();
    if req_user.is_empty() {
        return None;
    }
    Some(req_user.to_string())
}

/// Enforce `ForgeStore` repository RBAC on SSH `git-upload-pack` / `git-receive-pack` /
/// `git-lfs-authenticate` (`SEC-02`).
///
/// Mirrors `web_ui::auth_api`:
/// - Corrupted `ForgeStore` always fails closed for both reads and writes.
/// - Archived repositories always reject writes (`git-receive-pack` / LFS `upload`).
/// - Single-user mode (`store.users.is_empty()`) stays open.
/// - Public repositories allow reads (`git-upload-pack` / LFS `download`) for any authenticated key.
/// - Private repository reads require an `admin`, `maintainer`, or explicit `store.collaborators`
///   account; writes always require an `admin` or `maintainer` (matching HTTP parity).
pub(super) fn check_ssh_repo_rbac(
    store: &ForgeStore,
    effective_user: Option<&str>,
    is_write: bool,
) -> Result<(), String> {
    if store.corrupt {
        return Err("forge store is corrupted (fail-closed)".into());
    }
    if is_write && store.archived {
        return Err("repository is archived (read-only)".into());
    }
    if store.users.is_empty() {
        return Ok(());
    }
    let is_private = store.visibility == "private";
    if !is_write && !is_private {
        return Ok(());
    }
    let Some(username) = effective_user else {
        return Err(if is_write {
            "permission denied: SSH key is not bound to a repository write account".into()
        } else {
            "permission denied: private repository requires an authorized SSH user".into()
        });
    };
    let Some(acct) = store.users.iter().find(|u| u.username == username) else {
        return Err(format!(
            "permission denied: SSH user '{username}' is not registered"
        ));
    };
    let is_collaborator = store.collaborators.iter().any(|c| c == username);
    let is_privileged = acct.role == "admin" || acct.role == "maintainer";
    if is_privileged || (!is_write && is_collaborator) {
        Ok(())
    } else if is_write {
        Err(format!(
            "permission denied: role '{}' cannot push to this repository",
            acct.role
        ))
    } else {
        Err(format!(
            "permission denied: role '{}' cannot read private repository",
            acct.role
        ))
    }
}

/// Offline publickey verify Partial: parse authorized_keys + ed25519 verify path.
pub(super) fn publickey_verify_scaffold(
    authorized_keys: &Path,
    host: Option<&HostEd25519>,
) -> String {
    let mut notes = Vec::new();
    let auth_probe = probe_authorized_keys(authorized_keys);
    notes.push(format!("authorized_keys_probe={auth_probe}"));
    let data = load_authorized_keys_data(authorized_keys);
    notes.push(format!(
        "auth_key_lines={} trusted_cas={}",
        data.user_keys.len(),
        data.trusted_ca_blobs.len()
    ));
    if !data.user_keys.is_empty() {
        notes.push("auth_pubkey_line=parse_ok".into());
    }
    if let Some(h) = host {
        let challenge = Sha256::digest(b"arks-ssh-partial-auth-verify-challenge");
        let sig = h.signing.sign(&challenge);
        match h.signing.verifying_key().verify(&challenge, &sig) {
            Ok(()) => notes.push("auth_verify_selfcheck=ok (host key; offline Partial)".into()),
            Err(e) => notes.push(format!("auth_verify_selfcheck=fail ({e})")),
        }
        // If host pubkey is also listed in authorized_keys, prove authorized verify path.
        let sig_blob = sign_ssh_ed25519(h, &challenge);
        match verify_publickey_against_authorized(
            authorized_keys,
            &h.public_blob,
            &challenge,
            &sig_blob,
        ) {
            Ok(_) => notes.push("auth_authorized_keys_verify=ok (host key listed; Partial)".into()),
            Err(e) => notes.push(format!("auth_authorized_keys_verify=skip ({e})")),
        }
    } else {
        notes.push("auth_verify_selfcheck=skipped (no host key)".into());
    }
    notes.join("; ")
}

fn parse_ssh_ed25519_verifying(blob: &[u8]) -> Option<VerifyingKey> {
    let mut off = 0usize;
    let alg = read_ssh_bytes(blob, &mut off)?;
    if alg.as_slice() != b"ssh-ed25519" {
        return None;
    }
    let pub32 = read_ssh_bytes(blob, &mut off)?;
    if pub32.len() != 32 {
        return None;
    }
    let mut a = [0u8; 32];
    a.copy_from_slice(&pub32);
    VerifyingKey::from_bytes(&a).ok()
}
