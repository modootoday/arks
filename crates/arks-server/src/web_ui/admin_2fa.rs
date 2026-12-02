//! Enterprise Admin Dashboard, Audit Log, Actions Artifacts, and Pure-Rust RFC 6238 TOTP 2FA
//! for `arks serve` Web UI (Wave 5 — B6/B7).
//!
//! Zero external crypto crates added for HOTP/TOTP: pure-Rust SHA-1 (FIPS 180-4),
//! HMAC-SHA1 (RFC 2104), HOTP (RFC 4226), and TOTP (RFC 6238).

use super::store::{
    ActionArtifact, AuditEntry, ForgeStore, active_forge_dir, forge_dir, now_unix,
    parse_form_urlencoded, resolve_forge_file_for_read,
};
use super::{ActiveTab, RepoContext, WEB_UI_CSP, format_timestamp, html_escape, render_page};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use base64::Engine as _;
use ed25519_dalek::{Signature as Ed25519Signature, Signer as _, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const AUDIT_GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Detailed verification report for `arks/forge/audit.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AuditVerifyReport {
    pub valid: bool,
    pub entries: usize,
    pub signed_entries: usize,
    pub unsigned_entries: usize,
    pub key_id: Option<String>,
}

/// Compute the 16-hex-character key identifier (`SHA-256(vk.as_bytes())[..8]`).
pub(crate) fn ed25519_key_id(vk: &VerifyingKey) -> String {
    let digest = Sha256::digest(vk.as_bytes());
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn hex_encode_32(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn hex_decode_32(raw: &str) -> Result<[u8; 32], String> {
    let s = raw.trim();
    if s.len() != 64 {
        return Err(format!("expected 64 hex chars, got {}", s.len()));
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
            .map_err(|_| "invalid hex character in Ed25519 key".to_string())?;
    }
    Ok(out)
}

fn write_key_file_atomic(
    path: &Path,
    content: &[u8],
    #[cfg_attr(not(unix), allow(unused_variables))] mode_0600: bool,
    create_only: bool,
) -> Result<bool, String> {
    use std::io::Write as _;
    static KEY_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create key dir: {e}"))?;
    }
    if create_only && path.exists() {
        return Ok(false);
    }
    let seq = KEY_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("signing.key");
    let tmp = path.with_file_name(format!(".{fname}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if mode_0600 {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write temp key file: {e}"));
    }
    #[cfg(unix)]
    if mode_0600 {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    if create_only {
        match fs::hard_link(&tmp, path) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp);
                #[cfg(unix)]
                if mode_0600 {
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
                }
                return Ok(true);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp);
                return Ok(false);
            }
            Err(_) => {
                if path.exists() {
                    let _ = fs::remove_file(&tmp);
                    return Ok(false);
                }
            }
        }
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("persist key file: {e}"));
    }
    #[cfg(unix)]
    if mode_0600 {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(true)
}

/// Load or atomically initialize a repo-local Ed25519 keypair `<dir>/<stem>.key` (mode `0600`)
/// and `<dir>/<stem>.pub` (32-byte hex-encoded verifying key).
pub(crate) fn load_or_init_ed25519_keypair(
    dir: &Path,
    stem: &str,
) -> Result<(SigningKey, String), String> {
    let key_path = dir.join(format!("{stem}.key"));
    let pub_path = dir.join(format!("{stem}.pub"));

    let sk = if key_path.exists() {
        let raw = fs::read_to_string(&key_path).map_err(|e| format!("read {stem}.key: {e}"))?;
        let seed = hex_decode_32(&raw)?;
        SigningKey::from_bytes(&seed)
    } else {
        let rand_vec = super::auth_api::csprng_bytes(32);
        let seed: [u8; 32] = rand_vec
            .as_slice()
            .try_into()
            .map_err(|_| "csprng returned unexpected length".to_string())?;
        let hex_seed = format!("{}\n", hex_encode_32(&seed));
        let created = write_key_file_atomic(&key_path, hex_seed.as_bytes(), true, true)?;
        if created {
            SigningKey::from_bytes(&seed)
        } else {
            let raw = fs::read_to_string(&key_path).map_err(|e| format!("read {stem}.key: {e}"))?;
            let existing_seed = hex_decode_32(&raw)?;
            SigningKey::from_bytes(&existing_seed)
        }
    };

    let vk = sk.verifying_key();
    if !pub_path.exists() {
        let hex_pub = format!("{}\n", hex_encode_32(vk.as_bytes()));
        let _ = write_key_file_atomic(&pub_path, hex_pub.as_bytes(), false, true)?;
    }
    let key_id = ed25519_key_id(&vk);
    Ok((sk, key_id))
}

fn load_audit_verifying_key_readonly(
    common_dir: &Path,
    jsonl_path: &Path,
) -> Result<(VerifyingKey, String), String> {
    let sibling = jsonl_path
        .parent()
        .map(|d| d.join("audit_signing.pub"))
        .filter(|p| p.exists());
    let pub_path =
        sibling.unwrap_or_else(|| resolve_forge_file_for_read(common_dir, "audit_signing.pub"));
    let raw = fs::read_to_string(&pub_path)
        .map_err(|e| format!("audit_signing.pub unreadable or missing: {e}"))?;
    let bytes = hex_decode_32(&raw).map_err(|e| format!("invalid audit_signing.pub: {e}"))?;
    let vk = VerifyingKey::from_bytes(&bytes)
        .map_err(|e| format!("invalid Ed25519 verifying key in audit_signing.pub: {e}"))?;
    let kid = ed25519_key_id(&vk);
    Ok((vk, kid))
}

fn compute_audit_entry_hash(prev_hash: &str, entry: &AuditEntry) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.id.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(entry.actor.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.action.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.target.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.created_at.to_string().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn audit_sig_payload(prev_hash: &str, entry_hash: &str) -> String {
    format!("arks-audit-v1|{prev_hash}|{entry_hash}")
}

fn last_audit_chain_hash(jsonl_path: &Path) -> String {
    let Ok(raw) = fs::read_to_string(jsonl_path) else {
        return AUDIT_GENESIS_HASH.to_string();
    };
    raw.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .and_then(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .and_then(|v| {
            v.get("entry_hash")
                .and_then(|h| h.as_str())
                .map(String::from)
        })
        .unwrap_or_else(|| AUDIT_GENESIS_HASH.to_string())
}

/// Verify the tamper-evident SHA-256 hash chain and optional/required Ed25519 chained
/// signatures of `arks/forge/audit.jsonl` (with v1.x fallback).
///
/// Strictly read-only: NEVER creates key files or directories on clean repositories.
pub fn verify_audit_chain_detailed(
    common_dir: &Path,
    require_signed: bool,
) -> Result<AuditVerifyReport, String> {
    let jsonl_path = resolve_forge_file_for_read(common_dir, "audit.jsonl");
    let raw = match fs::read_to_string(&jsonl_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AuditVerifyReport {
                valid: true,
                entries: 0,
                signed_entries: 0,
                unsigned_entries: 0,
                key_id: None,
            });
        }
        Err(e) => return Err(format!("failed to read audit.jsonl: {e}")),
    };
    let mut expected_prev = AUDIT_GENESIS_HASH.to_string();
    let mut count = 0usize;
    let mut signed_entries = 0usize;
    let mut unsigned_entries = 0usize;
    let mut cached_key: Option<(VerifyingKey, String)> = None;
    let mut observed_key_id: Option<String> = None;

    for (idx, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let line_no = idx + 1;
        let val: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| format!("line {line_no}: malformed JSON: {e}"))?;
        let entry: AuditEntry = serde_json::from_value(val.clone())
            .map_err(|e| format!("line {line_no}: invalid audit entry: {e}"))?;
        let prev = val
            .get("prev_hash")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("line {line_no}: missing prev_hash"))?;
        let hash = val
            .get("entry_hash")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("line {line_no}: missing entry_hash"))?;
        if prev != expected_prev {
            return Err(format!(
                "line {line_no}: prev_hash mismatch (expected {expected_prev}, got {prev})"
            ));
        }
        let recomputed = compute_audit_entry_hash(prev, &entry);
        if hash != recomputed {
            return Err(format!(
                "line {line_no}: entry_hash mismatch (tampered entry)"
            ));
        }

        let has_sig_meta = val.get("signature").is_some()
            || val.get("sig_alg").is_some()
            || val.get("key_id").is_some();
        if has_sig_meta {
            let sig_alg = val
                .get("sig_alg")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("line {line_no}: missing sig_alg"))?;
            if sig_alg != "ed25519" {
                return Err(format!("line {line_no}: unsupported sig_alg '{sig_alg}'"));
            }
            let entry_key_id = val
                .get("key_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("line {line_no}: missing key_id"))?;
            let sig_b64 = val
                .get("signature")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("line {line_no}: missing signature"))?;

            if cached_key.is_none() {
                cached_key = Some(
                    load_audit_verifying_key_readonly(common_dir, &jsonl_path)
                        .map_err(|e| format!("line {line_no}: {e}"))?,
                );
            }
            let Some((ref vk, ref pub_key_id)) = cached_key else {
                return Err(format!("line {line_no}: audit_signing.pub unavailable"));
            };
            if entry_key_id != pub_key_id {
                return Err(format!(
                    "line {line_no}: key_id mismatch (expected {pub_key_id}, got {entry_key_id})"
                ));
            }
            let sig_raw = base64::engine::general_purpose::STANDARD
                .decode(sig_b64.trim())
                .map_err(|e| format!("line {line_no}: invalid base64 signature: {e}"))?;
            let sig_bytes: [u8; 64] = sig_raw.as_slice().try_into().map_err(|_| {
                format!(
                    "line {line_no}: invalid Ed25519 signature length ({} bytes)",
                    sig_raw.len()
                )
            })?;
            let sig = Ed25519Signature::from_bytes(&sig_bytes);
            let payload = audit_sig_payload(prev, hash);
            vk.verify_strict(payload.as_bytes(), &sig)
                .map_err(|_| format!("line {line_no}: Ed25519 signature verification failed"))?;
            signed_entries += 1;
            observed_key_id = Some(pub_key_id.clone());
        } else {
            if require_signed {
                return Err(format!(
                    "line {line_no}: unsigned audit entry (require_signed enabled)"
                ));
            }
            unsigned_entries += 1;
        }

        expected_prev = recomputed;
        count += 1;
    }
    Ok(AuditVerifyReport {
        valid: true,
        entries: count,
        signed_entries,
        unsigned_entries,
        key_id: observed_key_id,
    })
}

/// Verify the tamper-evident SHA-256 hash chain of `arks/forge/audit.jsonl` (with v1.x fallback).
pub fn verify_audit_chain(common_dir: &Path) -> Result<usize, String> {
    verify_audit_chain_detailed(common_dir, false).map(|r| r.entries)
}

/// Handle `GET /admin/audit/verify` — verifies the SHA-256 hash chain and Ed25519 signatures of `audit.jsonl`.
pub fn handle_verify_audit_chain(repo: &Repository) -> HttpResponse {
    match verify_audit_chain_detailed(repo.common_dir(), false) {
        Ok(r) => HttpResponse {
            status: 200,
            content_type: "application/json; charset=utf-8".into(),
            body: serde_json::json!({
                "valid": true,
                "entries": r.entries,
                "signed_entries": r.signed_entries,
                "unsigned_entries": r.unsigned_entries,
                "key_id": r.key_id,
            })
            .to_string()
            .into_bytes(),
            www_authenticate: None,
            extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
        },
        Err(err) => HttpResponse {
            status: 409,
            content_type: "application/json; charset=utf-8".into(),
            body: serde_json::json!({"valid": false, "error": err})
                .to_string()
                .into_bytes(),
            www_authenticate: None,
            extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
        },
    }
}

/// Record an audit event into `ForgeStore` and append an Ed25519-signed hash-chained record
/// to `arks/forge/audit.jsonl`.
pub fn record_audit(common_dir: &Path, actor: &str, action: &str, target: &str) {
    use std::io::Write as _;
    let mut store = ForgeStore::lock_mut(common_dir);
    let next_id = store.audit_log.iter().map(|a| a.id).max().unwrap_or(0) + 1;
    let entry = AuditEntry {
        id: next_id,
        actor: actor.to_string(),
        action: action.to_string(),
        target: target.to_string(),
        created_at: now_unix(),
    };
    let forge_dir = active_forge_dir(common_dir);
    let _ = fs::create_dir_all(&forge_dir);
    let jsonl_path = forge_dir.join("audit.jsonl");
    let prev_hash = last_audit_chain_hash(&jsonl_path);
    let entry_hash = compute_audit_entry_hash(&prev_hash, &entry);
    let chained = match load_or_init_ed25519_keypair(&forge_dir, "audit_signing") {
        Ok((sk, key_id)) => {
            let payload = audit_sig_payload(&prev_hash, &entry_hash);
            let sig = sk.sign(payload.as_bytes());
            let sig_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
            serde_json::json!({
                "id": entry.id,
                "actor": entry.actor,
                "action": entry.action,
                "target": entry.target,
                "created_at": entry.created_at,
                "prev_hash": prev_hash,
                "entry_hash": entry_hash,
                "sig_alg": "ed25519",
                "key_id": key_id,
                "signature": sig_b64,
            })
        }
        Err(_) => serde_json::json!({
            "id": entry.id,
            "actor": entry.actor,
            "action": entry.action,
            "target": entry.target,
            "created_at": entry.created_at,
            "prev_hash": prev_hash,
            "entry_hash": entry_hash,
        }),
    };
    if let Ok(line) = serde_json::to_string(&chained)
        && let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&jsonl_path)
    {
        let _ = writeln!(f, "{line}");
        let _ = f.sync_all();
    }
    store.audit_log.push(entry);
    let max_entries = std::env::var("ARKS_AUDIT_MAX_ENTRIES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(10_000);
    if store.audit_log.len() > max_entries {
        let excess = store.audit_log.len() - max_entries;
        store.audit_log.drain(0..excess);
    }
    let _ = store.commit();
}

/// Render `GET /admin` — Admin user role management & filterable/exportable Audit Log viewer.
pub(crate) fn render_admin_dashboard(
    repo: &Repository,
    ctx: &RepoContext,
    query: &str,
) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let params = parse_form_urlencoded(query.as_bytes());
    let actor_filter = params.get("actor").map(|s| s.trim()).unwrap_or("");
    let action_filter = params.get("action").map(|s| s.trim()).unwrap_or("");
    let mut user_rows = String::new();
    for u in &store.users {
        let twofa = if u.totp_secret_b32.is_some() {
            "<span class=\"badge badge-green\">2FA On</span>"
        } else {
            "<span class=\"badge\">2FA Off</span>"
        };
        user_rows.push_str(&format!(
            "<tr><td><strong>@{}</strong> {twofa}</td>\
             <td class=\"mono\">{}</td>\
             <td class=\"u-right\">\
               <form method=\"post\" action=\"{m}/admin/users/{}/role\" class=\"u-inline-flex u-gap-1\">\
                 {csrf}\
                 <select class=\"input\" name=\"role\">\
                   <option value=\"admin\">admin</option>\
                   <option value=\"maintainer\">maintainer</option>\
                   <option value=\"reader\">reader</option>\
                 </select>\
                 <button class=\"btn\" type=\"submit\">Update Role</button>\
               </form></td></tr>",
            html_escape(&u.username),
            html_escape(&u.role),
            html_escape(&u.username),
        ));
    }
    if user_rows.is_empty() {
        user_rows
            .push_str("<tr><td colspan=\"3\" class=\"muted\">No registered users yet.</td></tr>");
    }

    let mut audit_rows = String::new();
    for a in store
        .audit_log
        .iter()
        .rev()
        .filter(|a| actor_filter.is_empty() || a.actor.contains(actor_filter))
        .filter(|a| action_filter.is_empty() || a.action.contains(action_filter))
        .take(100)
    {
        audit_rows.push_str(&format!(
            "<tr><td><strong>@{}</strong></td><td class=\"mono\">{}</td>\
             <td>{}</td><td class=\"muted\">{}</td></tr>",
            html_escape(&a.actor),
            html_escape(&a.action),
            html_escape(&a.target),
            html_escape(&format_timestamp(a.created_at)),
        ));
    }
    if audit_rows.is_empty() {
        audit_rows.push_str(
            "<tr><td colspan=\"4\" class=\"muted\">No audit log events recorded yet.</td></tr>",
        );
    }

    let body = format!(
        "<div class=\"toolbar\"><strong>Admin Dashboard &amp; Audit Log</strong> \
         <a class=\"btn\" href=\"{m}/admin/audit.csv\">Export CSV</a> \
         <a class=\"btn\" href=\"{m}/admin/audit.jsonl\">Export JSONL</a></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Users &amp; Roles</strong></div>\
         <table class=\"tree-table\">{user_rows}</table></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Audit Log</strong></div>\
         <table class=\"tree-table\">{audit_rows}</table></div>"
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Admin — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /admin/users/<username>/role`.
pub(crate) fn handle_admin_update_role(
    repo: &Repository,
    ctx: &RepoContext,
    username: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let new_role = match form.get("role").map(|s| s.trim()) {
        Some("admin") => "admin",
        Some("maintainer") => "maintainer",
        Some("reader") => "reader",
        _ => {
            return render_page(
                400,
                ctx,
                ActiveTab::Settings,
                "Invalid role",
                "Role must be one of: admin, maintainer, reader.",
            );
        }
    };
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let actor = super::auth_api::resolve_actor(&store, req)
        .map(|(u, _)| u)
        .unwrap_or_else(|| "admin".into());
    if would_remove_last_admin(&store.users, username, new_role) {
        return render_page(
            409,
            ctx,
            ActiveTab::Settings,
            "Cannot demote the last admin",
            "At least one admin must remain. Promote another user to admin first.",
        );
    }
    if let Some(u) = store.users.iter_mut().find(|u| u.username == username) {
        u.role = new_role.to_string();
        let _ = store.commit();
        record_audit(
            repo.common_dir(),
            &actor,
            "user.role_updated",
            &format!("{username} -> {new_role}"),
        );
    }
    ctx.redirect("/admin")
}

/// True when changing `username` to `new_role` would leave the store with zero admins.
pub(crate) fn would_remove_last_admin(
    users: &[super::store::UserAccount],
    username: &str,
    new_role: &str,
) -> bool {
    if new_role == "admin" {
        return false;
    }
    let target_is_admin = users
        .iter()
        .any(|u| u.username == username && u.role == "admin");
    let admins = users.iter().filter(|u| u.role == "admin").count();
    target_is_admin && admins == 1
}

fn is_safe_artifact_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.starts_with('.')
}

/// Handle `POST /actions/runs/<id>/artifacts` storing a workflow build artifact with SHA-256.
pub(crate) fn handle_upload_artifact(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let Ok(run_id) = id_str.parse::<u64>() else {
        return render_page(
            400,
            ctx,
            ActiveTab::Actions,
            "Invalid run ID",
            "Invalid run ID.",
        );
    };
    let form = parse_form_urlencoded(&req.body);
    let name = form.get("name").map(|s| s.trim()).unwrap_or("");
    if !is_safe_artifact_name(name) {
        return render_page(
            400,
            ctx,
            ActiveTab::Actions,
            "Invalid artifact",
            "Invalid artifact name.",
        );
    }
    let content = form
        .get("content")
        .cloned()
        .unwrap_or_default()
        .into_bytes();
    let dir = forge_dir(repo.common_dir())
        .join("artifacts")
        .join(format!("run-{run_id}"));
    if fs::create_dir_all(&dir).is_err() || fs::write(dir.join(name), &content).is_err() {
        return render_page(
            500,
            ctx,
            ActiveTab::Actions,
            "Error",
            "Failed to store artifact.",
        );
    }
    let mut hasher = Sha256::new();
    hasher.update(&content);
    let digest = hasher.finalize();
    let mut sha = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut sha, "{b:02x}");
    }
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    store
        .action_artifacts
        .retain(|a| !(a.run_id == run_id && a.name == name));
    store.action_artifacts.push(ActionArtifact {
        run_id,
        name: name.to_string(),
        sha256: sha,
        size_bytes: content.len(),
        created_at: now_unix(),
    });
    let _ = store.commit();
    ctx.redirect(&format!("/actions/runs/{run_id}"))
}

/// Handle `GET /actions/runs/<id>/artifacts/<name>` serving a stored Actions build artifact.
pub fn handle_download_artifact(repo: &Repository, id_str: &str, name: &str) -> HttpResponse {
    let Ok(run_id) = id_str.parse::<u64>() else {
        return HttpResponse {
            status: 404,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Artifact not found\n".to_vec(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        };
    };
    if !is_safe_artifact_name(name) {
        return HttpResponse {
            status: 400,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Invalid artifact name\n".to_vec(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        };
    }
    let rel = Path::new("artifacts")
        .join(format!("run-{run_id}"))
        .join(name);
    let path = resolve_forge_file_for_read(repo.common_dir(), &rel);
    let Ok(bytes) = fs::read(&path) else {
        return HttpResponse {
            status: 404,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Artifact not found\n".to_vec(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        };
    };
    HttpResponse {
        status: 200,
        content_type: "application/octet-stream".into(),
        body: bytes,
        www_authenticate: None,
        extra_headers: vec![
            ("Content-Security-Policy".into(), WEB_UI_CSP.into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
        ],
    }
}

/// Encode bytes as RFC 4648 Base32 (uppercase, no padding) for TOTP secret generation.
pub fn encode_base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut bits: u32 = 0;
    let mut bit_count: u8 = 0;
    for &b in bytes {
        bits = (bits << 8) | (b as u32);
        bit_count += 8;
        while bit_count >= 5 {
            bit_count -= 5;
            let idx = ((bits >> bit_count) & 0x1f) as usize;
            out.push(ALPHABET[idx] as char);
        }
    }
    if bit_count > 0 {
        let idx = ((bits << (5 - bit_count)) & 0x1f) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

/// Generate a spec-compliant pure-Rust ISO/IEC 18004 QR SVG for the `otpauth://` provisioning URI (zero CDN).
fn render_totp_qr_svg(uri: &str) -> String {
    super::qr_svg::encode_qr_svg_m(uri)
}

/// Generate 8 one-time recovery codes (`xxxx-xxxx`) from OS CSPRNG.
fn generate_recovery_codes() -> Vec<String> {
    let mut codes = Vec::with_capacity(8);
    for _ in 0..8 {
        let raw = super::auth_api::csprng_bytes(4);
        codes.push(format!(
            "{:02x}{:02x}-{:02x}{:02x}",
            raw[0], raw[1], raw[2], raw[3]
        ));
    }
    codes
}

/// Render `GET /settings/2fa` — RFC 6238 TOTP Two-Factor Authentication enrollment.
pub(crate) fn render_2fa_settings(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let actor = super::auth_api::resolve_actor(&store, req).map(|(u, _)| u);
    let enabled = actor.as_deref().is_some_and(|u| {
        store
            .users
            .iter()
            .any(|a| a.username == u && a.totp_secret_b32.is_some())
    });
    let status_badge = if enabled {
        "<span class=\"badge badge-green\">TOTP 2FA Enabled</span>"
    } else {
        "<span class=\"badge\">TOTP 2FA Disabled</span>"
    };
    let generated_secret = encode_base32(&super::auth_api::csprng_bytes(20));
    let account_label = actor.as_deref().unwrap_or("user");
    let otpauth_uri =
        format!("otpauth://totp/arks:{account_label}?secret={generated_secret}&issuer=arks");
    let qr_svg = render_totp_qr_svg(&otpauth_uri);
    let disable_section = if enabled {
        format!(
            "<div class=\"card u-mt-3\"><div class=\"card-header\"><strong>Disable 2FA</strong></div>\
             <form class=\"card-body\" method=\"post\" action=\"{m}/settings/2fa/disable\">\
               {csrf}\
               <button class=\"btn\" type=\"submit\">Disable TOTP 2FA</button>\
             </form></div>"
        )
    } else {
        String::new()
    };
    let body = format!(
        "<div class=\"toolbar\"><a href=\"{m}/settings\">← Settings</a> \
         <strong>Two-Factor Authentication (RFC 6238 TOTP)</strong> {status_badge}</div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Enroll TOTP Authenticator</strong></div>\
         <div class=\"card-body u-flex u-gap-4 u-wrap u-items-center\">\
           <div>{qr_svg}</div>\
           <div class=\"u-grow u-min-w-lg\">\
             <div class=\"muted u-mb-1\">Auto-generated provisioning URI:</div>\
             <code class=\"mono u-break-all u-mb-25\">{}</code>\
             <form method=\"post\" action=\"{m}/settings/2fa\" class=\"u-stack u-gap-25\">\
               {csrf}\
               <input class=\"input mono\" type=\"text\" name=\"secret\" value=\"{}\" required />\
               <input class=\"input\" type=\"text\" name=\"code\" placeholder=\"Current 6-digit TOTP code\" required />\
               <button class=\"btn btn-primary\" type=\"submit\">Verify &amp; Enable 2FA</button>\
             </form>\
           </div>\
         </div></div>{disable_section}",
        html_escape(&otpauth_uri),
        html_escape(&generated_secret),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("2FA Settings — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /settings/2fa` verifying a live 6-digit TOTP code before enabling 2FA.
pub(crate) fn handle_enable_2fa(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let m = ctx.mount_prefix();
    let form = parse_form_urlencoded(&req.body);
    let secret = form
        .get("secret")
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_default();
    let code = form.get("code").map(|s| s.trim()).unwrap_or("");
    if !verify_totp_window(&secret, code, now_unix()) {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid TOTP code",
            "<div class=\"card\"><div class=\"card-body\">TOTP verification failed. Check secret and current 6-digit code.</div></div>",
        );
    }
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let Some((user, _)) = super::auth_api::resolve_actor(&store, req) else {
        return render_page(
            401,
            ctx,
            ActiveTab::Settings,
            "Sign in required",
            "Sign in first.",
        );
    };
    let recovery = generate_recovery_codes();
    if let Some(acct) = store.users.iter_mut().find(|u| u.username == user) {
        acct.totp_secret_b32 = Some(secret);
        acct.recovery_codes = recovery.clone();
        let _ = store.commit();
        record_audit(repo.common_dir(), &user, "user.2fa_enabled", &user);
    }
    let codes_html: String = recovery
        .iter()
        .map(|c| format!("<li><code class=\"mono\">{}</code></li>", html_escape(c)))
        .collect();
    let body = format!(
        "<div class=\"card\"><div class=\"card-header\"><strong>2FA Enabled — Save Your Recovery Codes</strong></div>\
         <div class=\"card-body\"><p>Store these 8 one-time recovery codes in a safe place. Each code can be used once in place of a TOTP code:</p>\
         <ul>{codes_html}</ul><a class=\"btn btn-primary\" href=\"{m}/settings/2fa\">Done</a></div></div>"
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("2FA Recovery Codes — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /settings/2fa/disable` — disables TOTP 2FA for the signed-in user.
pub(crate) fn handle_disable_2fa(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let Some((user, _)) = super::auth_api::resolve_actor(&store, req) else {
        return render_page(
            401,
            ctx,
            ActiveTab::Settings,
            "Sign in required",
            "Sign in first.",
        );
    };
    if let Some(acct) = store.users.iter_mut().find(|u| u.username == user) {
        acct.totp_secret_b32 = None;
        acct.recovery_codes.clear();
        let _ = store.commit();
        record_audit(repo.common_dir(), &user, "user.2fa_disabled", &user);
    }
    ctx.redirect("/settings/2fa")
}

/// Decode RFC 4648 Base32 (ignoring whitespace and `=` padding).
pub fn decode_base32(input: &str) -> Option<Vec<u8>> {
    let mut bits: u32 = 0;
    let mut bit_count: u32 = 0;
    let mut out = Vec::new();
    for ch in input.bytes() {
        if ch.is_ascii_whitespace() || ch == b'=' {
            continue;
        }
        let v = match ch.to_ascii_uppercase() {
            b'A'..=b'Z' => ch.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => ch - b'2' + 26,
            _ => return None,
        };
        bits = (bits << 5) | u32::from(v);
        bit_count += 5;
        if bit_count >= 8 {
            bit_count -= 8;
            out.push(((bits >> bit_count) & 0xff) as u8);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Pure-Rust SHA-1 (FIPS 180-4) used exclusively for RFC 4226/6238 HMAC-SHA1 TOTP.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, b) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..20].copy_from_slice(&sha1_digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let inner_hash = sha1_digest(&inner);

    let mut outer = Vec::with_capacity(84);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    sha1_digest(&outer)
}

/// RFC 4226 6-digit HOTP value.
pub fn hotp_6(secret: &[u8], counter: u64) -> String {
    let mac = hmac_sha1(secret, &counter.to_be_bytes());
    let offset = (mac[19] & 0x0f) as usize;
    let bin = ((u32::from(mac[offset]) & 0x7f) << 24)
        | (u32::from(mac[offset + 1]) << 16)
        | (u32::from(mac[offset + 2]) << 8)
        | u32::from(mac[offset + 3]);
    format!("{:06}", bin % 1_000_000)
}

/// RFC 6238 6-digit TOTP value (30-second time step).
#[allow(dead_code)]
pub fn totp_6(secret: &[u8], unix_ts: i64) -> String {
    let step = (unix_ts.max(0) as u64) / 30;
    hotp_6(secret, step)
}

/// Verify a 6-digit TOTP code against a Base32 secret with ±1 step (30s) clock skew tolerance.
pub fn verify_totp_window(secret_b32: &str, code: &str, now_ts: i64) -> bool {
    let Some(secret) = decode_base32(secret_b32) else {
        return false;
    };
    let clean = code.trim();
    if clean.len() != 6 || !clean.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let base_step = (now_ts.max(0) as u64) / 30;
    for delta in [-1i64, 0, 1] {
        let step = base_step.saturating_add_signed(delta);
        if hotp_6(&secret, step) == clean {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_4226_and_6238_totp_known_answer_vectors() {
        // RFC 4226 Appendix D: secret = "12345678901234567890"
        let secret = b"12345678901234567890";
        assert_eq!(hotp_6(secret, 0), "755224");
        assert_eq!(hotp_6(secret, 1), "287082");
        assert_eq!(hotp_6(secret, 2), "359152");
        // RFC 6238 Appendix B: t=59 => step=1 => 6-digit suffix of 94287082 is 287082
        assert_eq!(totp_6(secret, 59), "287082");
        // Base32 encoding of "12345678901234567890" is GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ
        assert!(verify_totp_window(
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ",
            "287082",
            59
        ));
        assert!(!verify_totp_window(
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ",
            "000000",
            59
        ));
    }

    #[test]
    fn download_artifact_resolves_canonical_and_legacy_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let git = tmp.path();
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::create_dir_all(git.join("refs").join("heads")).unwrap();
        fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(git.join("config"), b"[core]\n\tbare = true\n").unwrap();
        let repo = Repository::open(git).unwrap();

        // 1. Legacy v1.x `arks-forge/artifacts/run-7/out.txt` fallback works when canonical absent.
        let legacy_path = git
            .join("arks-forge")
            .join("artifacts")
            .join("run-7")
            .join("out.txt");
        fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
        fs::write(&legacy_path, b"legacy-artifact").unwrap();
        let resp_legacy = handle_download_artifact(&repo, "7", "out.txt");
        assert_eq!(resp_legacy.status, 200);
        assert_eq!(resp_legacy.body, b"legacy-artifact");

        // 2. Canonical `arks/forge/artifacts/run-7/out.txt` takes precedence once present.
        let canonical_path = forge_dir(git)
            .join("artifacts")
            .join("run-7")
            .join("out.txt");
        fs::create_dir_all(canonical_path.parent().unwrap()).unwrap();
        fs::write(&canonical_path, b"canonical-artifact").unwrap();
        let resp_canon = handle_download_artifact(&repo, "7", "out.txt");
        assert_eq!(resp_canon.status, 200);
        assert_eq!(resp_canon.body, b"canonical-artifact");
    }

    #[test]
    fn signed_audit_jsonl_verifies_and_fails_closed_on_all_tampers() {
        let tmp = tempfile::TempDir::new().unwrap();
        let git = tmp.path();
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::create_dir_all(git.join("refs").join("heads")).unwrap();
        fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(git.join("config"), b"[core]\n\tbare = true\n").unwrap();
        let repo = Repository::open(git).unwrap();

        // Read-only verification on clean repo MUST NOT create key files or forge dirs.
        let clean = verify_audit_chain_detailed(git, true).unwrap();
        assert_eq!(
            clean,
            AuditVerifyReport {
                valid: true,
                entries: 0,
                signed_entries: 0,
                unsigned_entries: 0,
                key_id: None,
            }
        );
        assert!(!forge_dir(git).exists());

        // Fresh record_audit writes Ed25519 chained signed entries + 0600 private key.
        record_audit(git, "alice", "repo.settings_updated", "main");
        record_audit(git, "bob", "branch.rule_created", "release/*");

        let fdir = active_forge_dir(git);
        let key_path = fdir.join("audit_signing.key");
        let pub_path = fdir.join("audit_signing.pub");
        let audit_path = fdir.join("audit.jsonl");
        assert!(key_path.is_file());
        assert!(pub_path.is_file());
        assert!(audit_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "audit_signing.key must have 0600 permissions");
        }

        let rep = verify_audit_chain_detailed(git, true).unwrap();
        assert!(rep.valid);
        assert_eq!(rep.entries, 2);
        assert_eq!(rep.signed_entries, 2);
        assert_eq!(rep.unsigned_entries, 0);
        assert!(rep.key_id.as_deref().is_some_and(|k| k.len() == 16));
        assert_eq!(verify_audit_chain(git).unwrap(), 2);

        let http_ok = handle_verify_audit_chain(&repo);
        assert_eq!(http_ok.status, 200);
        let http_json: serde_json::Value = serde_json::from_slice(&http_ok.body).unwrap();
        assert_eq!(http_json["valid"], true);
        assert_eq!(http_json["entries"], 2);
        assert_eq!(http_json["signed_entries"], 2);
        assert_eq!(http_json["unsigned_entries"], 0);
        assert_eq!(http_json["key_id"], rep.key_id.as_deref().unwrap());

        let orig_audit = fs::read_to_string(&audit_path).unwrap();
        let orig_pub = fs::read_to_string(&pub_path).unwrap();

        // 1. Tampering any entry field fails closed.
        fs::write(&audit_path, orig_audit.replace("alice", "mallory")).unwrap();
        assert!(verify_audit_chain_detailed(git, true).is_err());
        assert_eq!(handle_verify_audit_chain(&repo).status, 409);

        // 2. Tampering the Ed25519 signature (bitflip) fails closed even with intact hashes.
        let mut lines: Vec<serde_json::Value> = orig_audit
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let orig_sig = lines[1]["signature"].as_str().unwrap();
        let mut sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(orig_sig)
            .unwrap();
        sig_bytes[0] ^= 0x01;
        lines[1]["signature"] =
            serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(&sig_bytes));
        let tampered_sig_body: String = lines
            .iter()
            .map(|v| format!("{}\n", serde_json::to_string(v).unwrap()))
            .collect();
        fs::write(&audit_path, &tampered_sig_body).unwrap();
        let err_sig = verify_audit_chain_detailed(git, true).unwrap_err();
        assert!(
            err_sig.contains("signature verification failed"),
            "unexpected signature tamper error: {err_sig}"
        );

        // 3. Restoring audit.jsonl and tampering audit_signing.pub fails closed.
        fs::write(&audit_path, &orig_audit).unwrap();
        let alt_sk = SigningKey::from_bytes(&[0x5au8; 32]);
        let alt_pub_hex = format!("{}\n", hex_encode_32(alt_sk.verifying_key().as_bytes()));
        fs::write(&pub_path, &alt_pub_hex).unwrap();
        assert!(verify_audit_chain_detailed(git, true).is_err());

        // Restore pubkey -> valid again.
        fs::write(&pub_path, &orig_pub).unwrap();
        assert!(verify_audit_chain_detailed(git, true).is_ok());

        // 4. Unsigned legacy entry passes require_signed=false and fails require_signed=true.
        let unsigned_entry = AuditEntry {
            id: 1,
            actor: "legacy".into(),
            action: "legacy.event".into(),
            target: "main".into(),
            created_at: 1_700_000_000,
        };
        let h = compute_audit_entry_hash(AUDIT_GENESIS_HASH, &unsigned_entry);
        let unsigned_line = serde_json::json!({
            "id": unsigned_entry.id,
            "actor": unsigned_entry.actor,
            "action": unsigned_entry.action,
            "target": unsigned_entry.target,
            "created_at": unsigned_entry.created_at,
            "prev_hash": AUDIT_GENESIS_HASH,
            "entry_hash": h,
        });
        fs::write(&audit_path, format!("{unsigned_line}\n")).unwrap();
        let legacy_ok = verify_audit_chain_detailed(git, false).unwrap();
        assert_eq!(legacy_ok.entries, 1);
        assert_eq!(legacy_ok.signed_entries, 0);
        assert_eq!(legacy_ok.unsigned_entries, 1);
        let legacy_strict_err = verify_audit_chain_detailed(git, true).unwrap_err();
        assert!(
            legacy_strict_err.contains("unsigned audit entry (require_signed enabled)"),
            "unexpected unsigned error: {legacy_strict_err}"
        );
    }
}
