//! Self-hosted multi-user auth, session cookies, RBAC, self-service SSH keys & PATs,
//! RFC 8628 self-hosted OAuth Device Flow, and unified `/api/v1/*` JSON REST API
//! sharing the single atomic `ForgeStore`.

use super::store::{
    DeviceCodeRecord, ForgeStore, PatRecord, SessionRecord, SshKeyRecord, UserAccount, now_unix,
    parse_form_urlencoded, parse_labels_csv,
};
use super::{
    ActiveTab, RepoContext, WEB_UI_CSP, format_timestamp, html_escape, redirect_see_other,
    render_page,
};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn generate_token(prefix: &str) -> String {
    let seq = NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let seed = format!("{prefix}:{}:{}:{}", now_unix(), std::process::id(), seq);
    let hex = sha256_hex(seed.as_bytes());
    format!("{prefix}{}", &hex[..32])
}

pub(crate) fn hash_user_password(username: &str, password: &str) -> String {
    hash_password(username, password)
}

fn hash_password(username: &str, password: &str) -> String {
    sha256_hex(format!("arks-pw-v1:{username}:{password}").as_bytes())
}

pub fn json_response(status: u16, value: &serde_json::Value) -> HttpResponse {
    HttpResponse {
        status,
        content_type: "application/json; charset=utf-8".into(),
        body: serde_json::to_vec_pretty(value).unwrap_or_else(|_| b"{}".to_vec()),
        www_authenticate: None,
        extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
    }
}

/// Decode standard Base64 (RFC 4648) for `Authorization: Basic ...` parsing.
fn decode_base64_basic(input: &str) -> Option<String> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Resolve the authenticated `(username, role)` from `Authorization: Bearer ...`,
/// `Authorization: Basic ...` (user:password or user:pat), or `Cookie: arks_session=...`.
pub fn resolve_actor(store: &ForgeStore, req: &HttpRequest) -> Option<(String, String)> {
    let now = now_unix();
    if let Some(ref auth) = req.authorization {
        if let Some(tok) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("token "))
        {
            let h = sha256_hex(tok.trim().as_bytes());
            if let Some(pat) = store.pats.iter().find(|p| p.token_hash == h) {
                let role = store
                    .users
                    .iter()
                    .find(|u| u.username == pat.username)
                    .map(|u| u.role.clone())
                    .unwrap_or_else(|| "maintainer".into());
                return Some((pat.username.clone(), role));
            }
        }
        if let Some(b64) = auth.strip_prefix("Basic ") {
            if let Some(decoded) = decode_base64_basic(b64.trim()) {
                if let Some((user, secret)) = decoded.split_once(':') {
                    // 1. Check PAT as Basic password (`git clone http://user:arks_pat_...@host/...`).
                    let secret_hash = sha256_hex(secret.as_bytes());
                    if let Some(pat) = store.pats.iter().find(|p| {
                        p.token_hash == secret_hash && (user.is_empty() || p.username == user)
                    }) {
                        let role = store
                            .users
                            .iter()
                            .find(|u| u.username == pat.username)
                            .map(|u| u.role.clone())
                            .unwrap_or_else(|| "maintainer".into());
                        return Some((pat.username.clone(), role));
                    }
                    // 2. Check salted user password.
                    if let Some(acct) = store.users.iter().find(|u| u.username == user) {
                        if hash_password(&acct.username, secret) == acct.password_hash {
                            return Some((acct.username.clone(), acct.role.clone()));
                        }
                    }
                }
            }
        }
    }
    if let Some(ref cookie_hdr) = req.cookie {
        for part in cookie_hdr.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix("arks_session=") {
                if let Some(sess) = store
                    .sessions
                    .iter()
                    .find(|s| s.token == val && s.expires_at > now)
                {
                    let role = store
                        .users
                        .iter()
                        .find(|u| u.username == sess.username)
                        .map(|u| u.role.clone())
                        .unwrap_or_else(|| "maintainer".into());
                    return Some((sess.username.clone(), role));
                }
            }
        }
    }
    None
}

/// Resolve active session `(username, csrf_token)` for Web UI header & form `_csrf` decoration.
pub fn resolve_session_with_csrf(
    store: &ForgeStore,
    req: &HttpRequest,
) -> Option<(String, String)> {
    let now = now_unix();
    let cookie_hdr = req.cookie.as_deref()?;
    for part in cookie_hdr.split(';') {
        if let Some(val) = part.trim().strip_prefix("arks_session=") {
            if let Some(sess) = store
                .sessions
                .iter()
                .find(|s| s.token == val && s.expires_at > now)
            {
                return Some((sess.username.clone(), sess.csrf_token.clone()));
            }
        }
    }
    None
}

/// Unified Git Smart HTTP authentication against `ForgeStore` users/PATs.
/// When zero users exist, loopback access stays open; once users exist, `git-receive-pack`
/// requires an `admin` or `maintainer` credential (Basic password, Basic PAT, or Bearer PAT).
pub fn check_git_http_auth(
    git_dir: &std::path::Path,
    req: &HttpRequest,
    is_write: bool,
) -> Result<(), HttpResponse> {
    let store = ForgeStore::load(git_dir);
    let is_private = store.visibility == "private";
    if store.users.is_empty() || (!is_write && !is_private) {
        return Ok(());
    }
    match resolve_actor(&store, req) {
        Some((_, role)) if !is_write || role == "admin" || role == "maintainer" => Ok(()),
        Some((_, role)) => Err(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: format!("Forbidden: role '{role}' cannot push to this repository.\n")
                .into_bytes(),
            www_authenticate: None,
            extra_headers: Vec::new(),
        }),
        None => Err(HttpResponse {
            status: 401,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Authentication required for git-receive-pack.\n".to_vec(),
            www_authenticate: Some("Basic realm=\"arks\"".into()),
            extra_headers: Vec::new(),
        }),
    }
}

/// Check if a write operation is permitted. When zero users are registered, single-user
/// loopback mode allows writes; once users exist, a valid `admin` or `maintainer` session/PAT is required.
pub fn enforce_write_rbac(
    store: &ForgeStore,
    req: &HttpRequest,
) -> Result<Option<String>, HttpResponse> {
    // Cross-site POST CSRF protection: if browser sends `Origin`, its authority MUST match `Host`.
    if let (Some(origin), Some(host)) = (req.origin.as_deref(), req.host.as_deref()) {
        let origin_host = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .unwrap_or(origin)
            .split('/')
            .next()
            .unwrap_or("");
        if !origin_host.eq_ignore_ascii_case(host.trim()) {
            return Err(HttpResponse {
                status: 403,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"Forbidden: cross-origin POST rejected (CSRF Origin mismatch).\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
            });
        }
    }

    if store.users.is_empty() {
        return Ok(None);
    }

    // If a session cookie is active and the form includes `_csrf`, verify exact match.
    let sid = req.cookie.as_deref().and_then(|raw| {
        raw.split(';')
            .find_map(|p| p.trim().strip_prefix("arks_session="))
    });
    if let Some(sid) = sid {
        if let Some(sess) = store.sessions.iter().find(|s| s.token == sid) {
            let form = parse_form_urlencoded(&req.body);
            if let Some(provided) = form.get("_csrf") {
                if provided != &sess.csrf_token {
                    return Err(HttpResponse {
                        status: 403,
                        content_type: "text/plain; charset=utf-8".into(),
                        body: b"Forbidden: invalid CSRF token.\n".to_vec(),
                        www_authenticate: None,
                        extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
                    });
                }
            }
        }
    }

    match resolve_actor(store, req) {
        Some((user, role)) if role == "admin" || role == "maintainer" => Ok(Some(user)),
        Some((_, role)) => Err(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: format!("Forbidden: role '{role}' does not have write permission.\n").into_bytes(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        }),
        None => Err(HttpResponse {
            status: 401,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Authentication required. Sign in at /login or supply Authorization: Bearer <pat>.\n".to_vec(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        }),
    }
}

/// Render `GET /login`.
pub fn render_login(_repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let body = "\
        <div class=\"card\" style=\"max-width:420px;margin:24px auto\">\
        <div class=\"card-header\"><strong>Sign in to arks Forge</strong></div>\
        <form class=\"card-body\" method=\"post\" action=\"/login\" style=\"display:flex;flex-direction:column;gap:10px\">\
          <input class=\"input\" type=\"text\" name=\"username\" placeholder=\"Username\" required />\
          <input class=\"input\" type=\"password\" name=\"password\" placeholder=\"Password\" required />\
          <button class=\"btn btn-primary\" type=\"submit\">Sign in</button>\
          <div class=\"muted\">New here? <a href=\"/register\">Create an account</a></div>\
        </form></div>";
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Sign in — {}", ctx.name),
        body,
    )
}

/// Render `GET /register`.
pub fn render_register(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let store = ForgeStore::load(repo.common_dir());
    let role_note = if store.users.is_empty() {
        "First registered account automatically receives the <strong>admin</strong> role."
    } else {
        "New accounts receive the <strong>maintainer</strong> role (or choose reader)."
    };
    let body = format!(
        "<div class=\"card\" style=\"max-width:420px;margin:24px auto\">\
         <div class=\"card-header\"><strong>Register Account</strong></div>\
         <form class=\"card-body\" method=\"post\" action=\"/register\" style=\"display:flex;flex-direction:column;gap:10px\">\
           <p class=\"muted\" style=\"margin:0\">{role_note}</p>\
           <input class=\"input\" type=\"text\" name=\"username\" placeholder=\"Username\" required />\
           <input class=\"input\" type=\"password\" name=\"password\" placeholder=\"Password\" required />\
           <select class=\"input\" name=\"role\">\
             <option value=\"maintainer\">maintainer</option>\
             <option value=\"reader\">reader</option>\
           </select>\
           <button class=\"btn btn-primary\" type=\"submit\">Create Account</button>\
         </form></div>"
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Register — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /register`.
pub fn handle_register(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let username = form.get("username").map(|s| s.trim()).unwrap_or("");
    let password = form.get("password").map(String::as_str).unwrap_or("");
    if username.is_empty() || password.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid registration",
            "Username and password are required.",
        );
    }
    let mut store = ForgeStore::load(repo.common_dir());
    if store
        .users
        .iter()
        .any(|u| u.username.eq_ignore_ascii_case(username))
    {
        return render_page(
            409,
            ctx,
            ActiveTab::Settings,
            "Account exists",
            "Username is already registered.",
        );
    }
    let role = if store.users.is_empty() {
        "admin".to_string()
    } else {
        match form.get("role").map(String::as_str) {
            Some("reader") => "reader".to_string(),
            _ => "maintainer".to_string(),
        }
    };
    store.users.push(UserAccount {
        username: username.to_string(),
        password_hash: hash_password(username, password),
        role,
        ssh_keys: Vec::new(),
        created_at: now_unix(),
        totp_secret_b32: None,
    });
    let tok = generate_token("arks_sess_");
    let csrf = generate_token("csrf_");
    store.sessions.push(SessionRecord {
        token: tok.clone(),
        username: username.to_string(),
        csrf_token: csrf,
        expires_at: now_unix() + 86_400 * 7,
    });
    let _ = store.save(repo.common_dir());
    let mut resp = redirect_see_other("/");
    resp.extra_headers.push((
        "Set-Cookie".into(),
        format!("arks_session={tok}; HttpOnly; SameSite=Lax; Path=/"),
    ));
    resp
}

/// Handle `POST /login`.
pub fn handle_login(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let username = form.get("username").map(|s| s.trim()).unwrap_or("");
    let password = form.get("password").map(String::as_str).unwrap_or("");
    let mut store = ForgeStore::load(repo.common_dir());
    let expected = hash_password(username, password);
    let Some(acct) = store
        .users
        .iter()
        .find(|u| u.username == username && u.password_hash == expected)
        .cloned()
    else {
        return render_page(
            401,
            ctx,
            ActiveTab::Settings,
            "Invalid credentials",
            "<div class=\"card\"><div class=\"card-body\">Invalid username or password.</div></div>",
        );
    };
    if let Some(ref secret) = acct.totp_secret_b32 {
        let totp = form.get("totp").map(|s| s.trim()).unwrap_or("");
        if !super::admin_2fa::verify_totp_window(secret, totp, now_unix()) {
            return render_page(
                401,
                ctx,
                ActiveTab::Settings,
                "2FA Required",
                "<div class=\"card\"><div class=\"card-body\">Valid 6-digit TOTP 2FA code required.</div></div>",
            );
        }
    }
    let tok = generate_token("arks_sess_");
    let csrf = generate_token("csrf_");
    store.sessions.push(SessionRecord {
        token: tok.clone(),
        username: username.to_string(),
        csrf_token: csrf,
        expires_at: now_unix() + 86_400 * 7,
    });
    let _ = store.save(repo.common_dir());
    let mut resp = redirect_see_other("/");
    resp.extra_headers.push((
        "Set-Cookie".into(),
        format!("arks_session={tok}; HttpOnly; SameSite=Lax; Path=/"),
    ));
    resp
}

/// Handle `POST /logout`.
pub fn handle_logout(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let mut store = ForgeStore::load(repo.common_dir());
    if let Some(ref cookie_hdr) = req.cookie {
        for part in cookie_hdr.split(';') {
            if let Some(val) = part.trim().strip_prefix("arks_session=") {
                store.sessions.retain(|s| s.token != val);
            }
        }
    }
    let _ = store.save(repo.common_dir());
    let mut resp = redirect_see_other("/login");
    resp.extra_headers.push((
        "Set-Cookie".into(),
        "arks_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0".into(),
    ));
    resp
}

/// Sync all registered user SSH public keys to `<git_dir>/arks-forge/authorized_keys`.
fn sync_authorized_keys(git_dir: &Path, store: &ForgeStore) {
    let path = git_dir.join("arks-forge").join("authorized_keys");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut lines = Vec::new();
    for u in &store.users {
        for k in &u.ssh_keys {
            lines.push(format!(
                "# {} ({})\n{}",
                u.username,
                k.title,
                k.public_key.trim()
            ));
        }
    }
    let _ = fs::write(path, lines.join("\n") + "\n");
}

/// Render `GET /settings/keys` — self-service SSH key management.
pub fn render_ssh_keys(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let store = ForgeStore::load(repo.common_dir());
    let actor = resolve_actor(&store, req)
        .map(|(u, _)| u)
        .unwrap_or_else(|| "operator".into());
    let mut rows = String::new();
    for u in &store.users {
        for (idx, k) in u.ssh_keys.iter().enumerate() {
            rows.push_str(&format!(
                "<tr><td><strong>{}</strong> <span class=\"badge\">@{}</span>\
                 <div class=\"muted mono\" style=\"font-size:12px\">{}</div></td>\
                 <td style=\"text-align:right\"><form method=\"post\" action=\"/settings/keys/{}/{idx}/delete\">\
                 <button class=\"btn\" type=\"submit\">Delete</button></form></td></tr>",
                html_escape(&k.title),
                html_escape(&u.username),
                html_escape(&k.public_key.chars().take(60).collect::<String>()),
                html_escape(&u.username),
            ));
        }
    }
    if rows.is_empty() {
        rows.push_str(
            "<tr><td colspan=\"2\" class=\"muted\">No SSH public keys registered yet.</td></tr>",
        );
    }
    let body = format!(
        "<div class=\"toolbar\"><strong>SSH Public Keys</strong>\
         <span class=\"muted\">Synced to <code>arks-forge/authorized_keys</code></span></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Registered Keys</strong></div>\
         <table class=\"tree-table\">{rows}</table></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Add SSH Key</strong></div>\
         <form class=\"card-body\" method=\"post\" action=\"/settings/keys\" style=\"display:flex;flex-direction:column;gap:10px\">\
           <input class=\"input\" type=\"text\" name=\"username\" value=\"{}\" placeholder=\"Username\" required />\
           <input class=\"input\" type=\"text\" name=\"title\" placeholder=\"Key title (e.g. Laptop Ed25519)\" required />\
           <textarea class=\"input mono\" name=\"public_key\" rows=\"3\" placeholder=\"ssh-ed25519 AAAA...\" required></textarea>\
           <button class=\"btn btn-primary\" type=\"submit\">Add SSH Key</button>\
         </form></div>",
        html_escape(&actor),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("SSH Keys — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /settings/keys`.
pub fn handle_add_ssh_key(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let title = form.get("title").map(|s| s.trim()).unwrap_or("");
    let pubkey = form.get("public_key").map(|s| s.trim()).unwrap_or("");
    let mut store = ForgeStore::load(repo.common_dir());
    let username = resolve_actor(&store, req)
        .map(|(u, _)| u)
        .or_else(|| form.get("username").map(|s| s.trim().to_string()))
        .unwrap_or_else(|| "operator".into());
    if title.is_empty() || pubkey.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid SSH key",
            "Title and public key are required.",
        );
    }
    if let Some(user) = store.users.iter_mut().find(|u| u.username == username) {
        user.ssh_keys.push(SshKeyRecord {
            title: title.to_string(),
            public_key: pubkey.to_string(),
            added_at: now_unix(),
        });
    } else {
        store.users.push(UserAccount {
            username,
            password_hash: String::new(),
            role: "maintainer".into(),
            ssh_keys: vec![SshKeyRecord {
                title: title.to_string(),
                public_key: pubkey.to_string(),
                added_at: now_unix(),
            }],
            created_at: now_unix(),
            totp_secret_b32: None,
        });
    }
    sync_authorized_keys(repo.common_dir(), &store);
    let _ = store.save(repo.common_dir());
    redirect_see_other("/settings/keys")
}

/// Render `GET /settings/tokens` — Personal Access Token management.
pub fn render_tokens(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let store = ForgeStore::load(repo.common_dir());
    let actor = resolve_actor(&store, req)
        .map(|(u, _)| u)
        .unwrap_or_else(|| "operator".into());
    let mut rows = String::new();
    for p in &store.pats {
        rows.push_str(&format!(
            "<tr><td><strong>{}</strong> <span class=\"badge\">@{}</span> \
             <code class=\"muted\">{}…</code> <span class=\"muted\">{}</span></td>\
             <td style=\"text-align:right\"><form method=\"post\" action=\"/settings/tokens/{}/revoke\">\
             <button class=\"btn\" type=\"submit\">Revoke</button></form></td></tr>",
            html_escape(&p.name),
            html_escape(&p.username),
            html_escape(&p.prefix),
            html_escape(&format_timestamp(p.created_at)),
            p.id,
        ));
    }
    if rows.is_empty() {
        rows.push_str(
            "<tr><td colspan=\"2\" class=\"muted\">No Personal Access Tokens issued yet.</td></tr>",
        );
    }
    let body = format!(
        "<div class=\"toolbar\"><strong>Personal Access Tokens (PAT)</strong></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Active Tokens</strong></div>\
         <table class=\"tree-table\">{rows}</table></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Generate Token</strong></div>\
         <form class=\"card-body\" method=\"post\" action=\"/settings/tokens\" style=\"display:flex;gap:8px;flex-wrap:wrap\">\
           <input class=\"input\" type=\"text\" name=\"username\" value=\"{}\" placeholder=\"Username\" required />\
           <input class=\"input\" type=\"text\" name=\"name\" placeholder=\"Token label (e.g. CI bot)\" required style=\"flex:2\" />\
           <button class=\"btn btn-primary\" type=\"submit\">Generate PAT</button>\
         </form></div>",
        html_escape(&actor),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Tokens — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /settings/tokens` — creates a new PAT and displays it once.
pub fn handle_create_token(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let name = form
        .get("name")
        .map(|s| s.trim())
        .unwrap_or("default-token");
    let mut store = ForgeStore::load(repo.common_dir());
    let username = resolve_actor(&store, req)
        .map(|(u, _)| u)
        .or_else(|| form.get("username").map(|s| s.trim().to_string()))
        .unwrap_or_else(|| "operator".into());
    let raw_tok = generate_token("arks_pat_");
    let id = store.next_pat_id.max(1);
    store.next_pat_id = id + 1;
    store.pats.push(PatRecord {
        id,
        username,
        name: name.to_string(),
        token_hash: sha256_hex(raw_tok.as_bytes()),
        prefix: raw_tok.chars().take(14).collect(),
        created_at: now_unix(),
    });
    let _ = store.save(repo.common_dir());
    let body = format!(
        "<div class=\"card\"><div class=\"card-header\"><strong>Token Created (copy now)</strong></div>\
         <div class=\"card-body\"><p>Your new Personal Access Token:</p>\
         <pre class=\"mono\">{}</pre>\
         <a class=\"btn\" href=\"/settings/tokens\">Back to Tokens</a></div></div>",
        html_escape(&raw_tok),
    );
    render_page(200, ctx, ActiveTab::Settings, "Token Created", &body)
}

/// Handle `POST /settings/tokens/<id>/revoke`.
pub fn handle_revoke_token(repo: &Repository, id_str: &str) -> HttpResponse {
    if let Ok(id) = id_str.parse::<u64>() {
        let mut store = ForgeStore::load(repo.common_dir());
        store.pats.retain(|p| p.id != id);
        let _ = store.save(repo.common_dir());
    }
    redirect_see_other("/settings/tokens")
}

/// Self-hosted RFC 8628 `POST /login/device/code`.
pub fn handle_device_code(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let mut store = ForgeStore::load(repo.common_dir());
    let device_code = generate_token("arks_dev_");
    let raw_hex = sha256_hex(device_code.as_bytes()).to_ascii_uppercase();
    let user_code = format!("{}-{}", &raw_hex[..4], &raw_hex[4..8]);
    store.device_codes.push(DeviceCodeRecord {
        device_code: device_code.clone(),
        user_code: user_code.clone(),
        approved_user: None,
        expires_at: now_unix() + 600,
    });
    let _ = store.save(repo.common_dir());
    let verification_uri = format!("{}login/device", ctx.clone_url);
    json_response(
        200,
        &serde_json::json!({
            "device_code": device_code,
            "user_code": user_code,
            "verification_uri": verification_uri,
            "expires_in": 600,
            "interval": 1
        }),
    )
}

/// Render `GET /login/device` browser approval form.
pub fn render_device_approve(_repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let body = "\
        <div class=\"card\" style=\"max-width:440px;margin:24px auto\">\
        <div class=\"card-header\"><strong>Authorize CLI Device</strong></div>\
        <form class=\"card-body\" method=\"post\" action=\"/login/device\" style=\"display:flex;flex-direction:column;gap:10px\">\
          <input class=\"input mono\" type=\"text\" name=\"user_code\" placeholder=\"XXXX-YYYY\" required />\
          <input class=\"input\" type=\"text\" name=\"username\" placeholder=\"Username (default: operator)\" />\
          <button class=\"btn btn-primary\" type=\"submit\">Approve Device</button>\
        </form></div>";
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Authorize Device — {}", ctx.name),
        body,
    )
}

/// Handle `POST /login/device` marking `user_code` as approved.
pub fn handle_device_approve(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let code = form.get("user_code").map(|s| s.trim()).unwrap_or("");
    let mut store = ForgeStore::load(repo.common_dir());
    let user = resolve_actor(&store, req)
        .map(|(u, _)| u)
        .or_else(|| {
            form.get("username")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| "operator".into());
    if let Some(rec) = store
        .device_codes
        .iter_mut()
        .find(|d| d.user_code.eq_ignore_ascii_case(code))
    {
        rec.approved_user = Some(user);
        let _ = store.save(repo.common_dir());
        return render_page(
            200,
            ctx,
            ActiveTab::Settings,
            "Device Authorized",
            "<div class=\"card\"><div class=\"card-body\">Device authorized! You may return to your terminal.</div></div>",
        );
    }
    render_page(
        404,
        ctx,
        ActiveTab::Settings,
        "Invalid code",
        "<div class=\"card\"><div class=\"card-body\">Unknown or expired device user code.</div></div>",
    )
}

/// Self-hosted RFC 8628 `POST /login/oauth/access_token`.
pub fn handle_device_token(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let device_code = form.get("device_code").map(|s| s.trim()).unwrap_or("");
    let mut store = ForgeStore::load(repo.common_dir());
    let now = now_unix();
    let Some(idx) = store
        .device_codes
        .iter()
        .position(|d| d.device_code == device_code)
    else {
        return json_response(400, &serde_json::json!({"error": "invalid_grant"}));
    };
    if store.device_codes[idx].expires_at < now {
        store.device_codes.remove(idx);
        let _ = store.save(repo.common_dir());
        return json_response(400, &serde_json::json!({"error": "expired_token"}));
    }
    let Some(approved_user) = store.device_codes[idx].approved_user.clone() else {
        return json_response(200, &serde_json::json!({"error": "authorization_pending"}));
    };
    store.device_codes.remove(idx);
    let raw_tok = generate_token("arks_pat_");
    let id = store.next_pat_id.max(1);
    store.next_pat_id = id + 1;
    store.pats.push(PatRecord {
        id,
        username: approved_user,
        name: "oauth-device-cli".into(),
        token_hash: sha256_hex(raw_tok.as_bytes()),
        prefix: raw_tok.chars().take(14).collect(),
        created_at: now,
    });
    let _ = store.save(repo.common_dir());
    json_response(
        200,
        &serde_json::json!({
            "access_token": raw_tok,
            "token_type": "bearer",
            "scope": "repo"
        }),
    )
}

/// Unified `/api/v1/*` JSON REST API backed by the exact same `ForgeStore` as the Web UI.
pub fn handle_unified_api(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let path = req.path.as_str();
    if !path.starts_with("/api/v1/") {
        return None;
    }
    let mut store = ForgeStore::load(repo.common_dir());
    match (req.method.as_str(), path) {
        ("GET", "/api/v1/repo") => Some(json_response(
            200,
            &serde_json::json!({
                "name": ctx.name,
                "description": ctx.description,
                "default_branch": ctx.default_branch,
                "branches": ctx.branches.len(),
                "tags": ctx.tags.len(),
                "issues_count": store.issues.len(),
                "releases_count": store.releases.len(),
            }),
        )),
        ("GET", "/api/v1/issues") => Some(json_response(
            200,
            &serde_json::to_value(&store.issues).unwrap_or_default(),
        )),
        ("POST", "/api/v1/issues") => {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed: serde_json::Value =
                serde_json::from_slice(&req.body).unwrap_or_else(|_| {
                    let f = parse_form_urlencoded(&req.body);
                    serde_json::to_value(f).unwrap_or_default()
                });
            let title = parsed
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if title.is_empty() {
                return Some(json_response(
                    400,
                    &serde_json::json!({"error": "title is required"}),
                ));
            }
            let body = parsed
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let author = actor
                .or_else(|| {
                    parsed
                        .get("author")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                })
                .unwrap_or_else(|| "api".into());
            let labels = parsed
                .get("labels")
                .and_then(|v| v.as_str())
                .map(parse_labels_csv)
                .unwrap_or_default();
            let id = store.create_issue(title.to_string(), body, author, labels, None);
            let _ = store.save(repo.common_dir());
            let created = store.issues.iter().find(|i| i.id == id).cloned();
            Some(json_response(
                201,
                &serde_json::to_value(created).unwrap_or_default(),
            ))
        }
        ("GET", "/api/v1/pulls") => Some(json_response(
            200,
            &serde_json::to_value(&store.pull_requests).unwrap_or_default(),
        )),
        ("GET", "/api/v1/releases") => Some(json_response(
            200,
            &serde_json::to_value(&store.releases).unwrap_or_default(),
        )),
        _ => Some(json_response(
            404,
            &serde_json::json!({"error": "unknown /api/v1 endpoint"}),
        )),
    }
}
