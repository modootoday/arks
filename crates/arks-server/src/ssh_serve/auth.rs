use super::{SshAuthIdentity, parse_authorized_ed25519_line, parse_ssh_ed25519_verifying};
use crate::web_ui::store::ForgeStore;

/// Resolve the effective authenticated username for an SSH session against `ForgeStore` (`SEC-02`).
///
/// Trust precedence prevents login-name spoofing:
/// 1. Cryptographic match of the verified Ed25519 key against `store.users[*].ssh_keys`.
/// 2. Key-matched `# <user> (<title>)` annotation from `authorized_keys` (cross-checked against
///    `store.users` when users are configured).
/// 3. `SSH_MSG_USERAUTH_REQUEST` username ONLY in single-user mode (`store.users.is_empty()`);
///    when `ForgeStore` users exist, never fall back to an untrusted `request_user` even for
///    keyless accounts.
pub(super) fn resolve_ssh_identity(store: &ForgeStore, auth: &SshAuthIdentity) -> Option<String> {
    if store.corrupt {
        return None;
    }
    let presented_vk = parse_ssh_ed25519_verifying(&auth.public_blob);

    // 1. Direct cryptographic key match inside ForgeStore user records.
    if let Some(ref vk) = presented_vk {
        for acct in &store.users {
            for rec in &acct.ssh_keys {
                if let Some((stored_vk, stored_blob)) =
                    parse_authorized_ed25519_line(rec.public_key.trim())
                    && (stored_vk.as_bytes() == vk.as_bytes()
                        || stored_blob.as_slice() == auth.public_blob.as_slice())
                {
                    return Some(acct.username.clone());
                }
            }
        }
    }

    // 2. `# <user> (<title>)` ownership annotation from `authorized_keys`.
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
