use super::{
    MIN_PASSWORD_LEN, SESSION_ABS_SECS, VALID_PAT_SCOPES, audit_req_meta,
    corrupt_store_json_response, corrupt_store_response, ct_str_eq, default_registration_role,
    extract_session_cookie_value, generate_token, hash_session_token, hash_user_password,
    json_response, password_needs_rehash, registration_disabled, resolve_actor,
    sanitize_single_line_label, session_cookie_header, session_token_matches, sha256_hex,
    verify_csrf_if_mutating, verify_logout_csrf, verify_user_password,
};
use crate::http::{HttpRequest, HttpResponse};
use crate::web::core::ctx::UiCtx;
use crate::web::core::html::{Attr, HtmlBuf, Render};
use crate::web::core::route::AppRoute;
use crate::web::ui::components::{Badge, BadgeTone, Card, Form, TextInput};
use crate::web_ui::store::{
    DeviceCodeRecord, ForgeStore, PatRecord, SessionRecord, SshKeyRecord, UserAccount, now_unix,
    parse_form_urlencoded,
};
use crate::web_ui::{
    ActiveTab, RepoContext, WEB_UI_CSP, format_timestamp, render_page, render_view,
};
use arks_repo::Repository;
use sha2::{Digest, Sha256};
use std::path::Path;

/// Render `GET /login`.
pub fn render_login(_repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let login_action = ctx.url(AppRoute::Login);
    let register_href = ctx.url(AppRoute::Register);
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Sign in — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el(
                "div",
                &[Attr::Class("card u-max-w-sm u-center-box")],
                |c: &mut HtmlBuf| {
                    c.el("div", &[Attr::Class("card-header")], |h: &mut HtmlBuf| {
                        h.el("strong", &[], "Sign in to arks Forge");
                    });
                    Form::post(
                        ctx,
                        &login_action,
                        "card-body u-stack u-gap-25",
                        |f: &mut HtmlBuf| {
                            TextInput::text("username", "", "Username")
                                .required()
                                .render_to(f);
                            TextInput::password("password", "Password")
                                .required()
                                .render_to(f);
                            TextInput::text("totp", "", "6-digit 2FA code (if enabled)")
                                .render_to(f);
                            f.el(
                                "button",
                                &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                                "Sign in",
                            );
                            f.el("div", &[Attr::Class("muted")], |d: &mut HtmlBuf| {
                                d.text("New here? ");
                                d.el("a", &[Attr::Href(&register_href)], "Create an account");
                            });
                        },
                    )
                    .render_to(c);
                },
            );
        },
    )
}

/// Render `GET /register`.
pub fn render_register(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let store = ctx.forge_store(repo.common_dir());
    let first_user = store.users.is_empty();
    let reg_action = ctx.url(AppRoute::Register);
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Register — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el(
                "div",
                &[Attr::Class("card u-max-w-sm u-center-box")],
                |c: &mut HtmlBuf| {
                    c.el("div", &[Attr::Class("card-header")], |h: &mut HtmlBuf| {
                        h.el("strong", &[], "Register Account");
                    });
                    Form::post(
                        ctx,
                        &reg_action,
                        "card-body u-stack u-gap-25",
                        |f: &mut HtmlBuf| {
                            f.el("p", &[Attr::Class("muted u-m-0")], |p: &mut HtmlBuf| {
                                if first_user {
                                    p.text("First registered account automatically receives the ");
                                    p.el("strong", &[], "admin");
                                    p.text(" role.");
                                } else {
                                    p.text("New accounts receive the ");
                                    p.el("strong", &[], "maintainer");
                                    p.text(" role (or choose reader).");
                                }
                            });
                            TextInput::text("username", "", "Username")
                                .required()
                                .render_to(f);
                            TextInput::password("password", "Password")
                                .required()
                                .render_to(f);
                            f.el(
                                "select",
                                &[Attr::Class("input"), Attr::Name("role")],
                                |s: &mut HtmlBuf| {
                                    s.el("option", &[Attr::Value("maintainer")], "maintainer");
                                    s.el("option", &[Attr::Value("reader")], "reader");
                                },
                            );
                            f.el(
                                "button",
                                &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                                "Create Account",
                            );
                        },
                    )
                    .render_to(c);
                },
            );
        },
    )
}

/// Handle `POST /register`.
pub fn handle_register(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    if registration_disabled() {
        return render_page(
            403,
            ctx,
            ActiveTab::Settings,
            "Registration Disabled",
            "Public self-registration is disabled by operator policy (ARKS_DISABLE_REGISTRATION).",
        );
    }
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
    if password.chars().count() < MIN_PASSWORD_LEN {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Password too short",
            "Password must be at least 8 characters.",
        );
    }
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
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
    } else if default_registration_role() == "reader" {
        "reader".to_string()
    } else {
        match form.get("role").map(String::as_str) {
            Some("reader") => "reader".to_string(),
            _ => "maintainer".to_string(),
        }
    };
    let now = now_unix();
    store.users.push(UserAccount {
        username: username.to_string(),
        password_hash: hash_user_password(username, password),
        role,
        ssh_keys: Vec::new(),
        created_at: now,
        totp_secret_b32: None,
        recovery_codes: Vec::new(),
        external_ids: Vec::new(),
    });
    let tok = generate_token("arks_sess_");
    let csrf = generate_token("csrf_");
    store.sessions.push(SessionRecord {
        token: hash_session_token(&tok),
        username: username.to_string(),
        csrf_token: csrf,
        expires_at: now + SESSION_ABS_SECS,
        last_seen_at: now,
    });
    let _ = store.commit();
    crate::web_ui::admin_2fa::record_audit(
        repo.common_dir(),
        username,
        "auth.register",
        &audit_req_meta(req),
    );
    let mut resp = ctx.redirect("/");
    resp.extra_headers
        .push(("Set-Cookie".into(), session_cookie_header(&tok, req, false)));
    resp
}

static LOGIN_FAILURES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<i64>>>,
> = std::sync::OnceLock::new();

fn login_limit_key(client_ip: &str, username: &str) -> String {
    format!("{}:{}", client_ip.trim(), username.to_ascii_lowercase())
}

pub(crate) fn is_login_rate_limited_for(client_ip: &str, username: &str) -> bool {
    let now = now_unix();
    let map =
        LOGIN_FAILURES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let Ok(mut guard) = map.lock() else {
        return false;
    };
    let entry = guard
        .entry(login_limit_key(client_ip, username))
        .or_default();
    entry.retain(|&ts| now - ts < 60);
    entry.len() >= 10
}

pub(crate) fn record_login_failure_for(client_ip: &str, username: &str) {
    let now = now_unix();
    let map =
        LOGIN_FAILURES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(mut guard) = map.lock() {
        let entry = guard
            .entry(login_limit_key(client_ip, username))
            .or_default();
        entry.retain(|&ts| now - ts < 60);
        entry.push(now);
    }
}

#[allow(dead_code)]
pub(crate) fn is_login_rate_limited(username: &str) -> bool {
    is_login_rate_limited_for("", username)
}

#[allow(dead_code)]
pub(crate) fn record_login_failure(username: &str) {
    record_login_failure_for("", username);
}

/// Handle `POST /login`.
pub fn handle_login(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let username = form.get("username").map(|s| s.trim()).unwrap_or("");
    let password = form.get("password").map(String::as_str).unwrap_or("");
    let client_ip = req.client_ip().unwrap_or("");
    if is_login_rate_limited_for(client_ip, username) {
        let mut resp = render_page(
            429,
            ctx,
            ActiveTab::Settings,
            "Too Many Requests",
            "<div class=\"card\"><div class=\"card-body\">Too many failed login attempts. Try again in 60 seconds.</div></div>",
        );
        resp.extra_headers.push(("Retry-After".into(), "60".into()));
        return resp;
    }
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let Some(acct) = store
        .users
        .iter()
        .find(|u| {
            u.username == username && verify_user_password(username, password, &u.password_hash)
        })
        .cloned()
    else {
        record_login_failure_for(client_ip, username);
        drop(store);
        crate::web_ui::admin_2fa::record_audit(
            repo.common_dir(),
            if username.is_empty() {
                "anonymous"
            } else {
                username
            },
            "auth.login.failure",
            &audit_req_meta(req),
        );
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
        let totp_ok = crate::web_ui::admin_2fa::verify_totp_window(secret, totp, now_unix());
        let mut used_recovery = false;
        if !totp_ok {
            if let Some(u) = store.users.iter_mut().find(|u| u.username == username) {
                if let Some(pos) = u.recovery_codes.iter().position(|c| ct_str_eq(c, totp)) {
                    u.recovery_codes.remove(pos);
                    used_recovery = true;
                }
            }
        }
        if !totp_ok && !used_recovery {
            record_login_failure_for(client_ip, username);
            drop(store);
            crate::web_ui::admin_2fa::record_audit(
                repo.common_dir(),
                username,
                "auth.login.failure",
                &format!("reason=totp {}", audit_req_meta(req)),
            );
            return render_page(
                401,
                ctx,
                ActiveTab::Settings,
                "2FA Required",
                "<div class=\"card\"><div class=\"card-body\">Valid 6-digit TOTP 2FA code or recovery code required.</div></div>",
            );
        }
    }
    // Transparently upgrade legacy or lower-iteration password hashes on login.
    if password_needs_rehash(&acct.password_hash) {
        if let Some(u) = store.users.iter_mut().find(|u| u.username == username) {
            u.password_hash = hash_user_password(username, password);
        }
    }
    let now = now_unix();
    let tok = generate_token("arks_sess_");
    let csrf = generate_token("csrf_");
    store.sessions.push(SessionRecord {
        token: hash_session_token(&tok),
        username: username.to_string(),
        csrf_token: csrf,
        expires_at: now + SESSION_ABS_SECS,
        last_seen_at: now,
    });
    let _ = store.commit();
    crate::web_ui::admin_2fa::record_audit(
        repo.common_dir(),
        username,
        "auth.login.success",
        &audit_req_meta(req),
    );
    let mut resp = ctx.redirect("/");
    resp.extra_headers
        .push(("Set-Cookie".into(), session_cookie_header(&tok, req, false)));
    resp
}

/// Handle `POST /logout` (requires valid CSRF token or matching same-origin `Origin`).
pub fn handle_logout(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if let Err(denied) = verify_logout_csrf(&store, req, req.sec_fetch_site.as_deref()) {
        return denied;
    }
    let actor = resolve_actor(&store, req).map(|(u, _)| u);
    if let Some(ref cookie_hdr) = req.cookie {
        if let Some(val) = extract_session_cookie_value(cookie_hdr) {
            store
                .sessions
                .retain(|s| !session_token_matches(&s.token, val));
        }
    }
    let _ = store.commit();
    if let Some(user) = actor {
        crate::web_ui::admin_2fa::record_audit(
            repo.common_dir(),
            &user,
            "auth.logout",
            &audit_req_meta(req),
        );
    }
    let mut resp = ctx.redirect("/login");
    resp.extra_headers
        .push(("Set-Cookie".into(), session_cookie_header("", req, true)));
    resp
}

/// Key types accepted by both the Web UI and `ssh_serve` (exact parity per I-5).
const ALLOWED_OPENSSH_KEY_TYPES: &[&str] = &["ssh-ed25519"];

/// Compute the OpenSSH SHA-256 fingerprint (`SHA256:<unpadded-base64>`) for a validated key line.
pub fn ssh_key_fingerprint(public_key: &str) -> Option<String> {
    use base64::Engine as _;
    let mut parts = public_key.split_whitespace();
    let _key_type = parts.next()?;
    let key_b64 = parts.next()?;
    let wire = base64::engine::general_purpose::STANDARD
        .decode(key_b64)
        .ok()?;
    let digest = Sha256::digest(&wire);
    let b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest);
    Some(format!("SHA256:{b64}"))
}

/// Strictly validate and normalize an OpenSSH public key line (`SEC-03`).
///
/// Rejects `\r`, `\n`, NUL, control characters, authorized_keys option prefixes
/// (such as `command="..."`, `from="..."`, `restrict`), unknown key types, and
/// malformed/short base64 key blobs.
pub fn validate_openssh_public_key(raw: &str) -> Result<String, String> {
    use base64::Engine as _;
    if raw
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return Err("SSH public key must be a single line without CR, LF, or control chars".into());
    }
    let trimmed = raw.trim_matches([' ', '\t']);
    if trimmed.is_empty() {
        return Err("SSH public key cannot be empty".into());
    }
    let mut parts = trimmed.splitn(3, [' ', '\t']);
    let key_type = parts.next().unwrap_or("");
    if !ALLOWED_OPENSSH_KEY_TYPES.contains(&key_type) {
        return Err(format!(
            "unsupported or unsafe SSH key type/prefix `{key_type}`"
        ));
    }
    let rest_after_type = trimmed[key_type.len()..].trim_start_matches([' ', '\t']);
    let (key_b64, comment) = match rest_after_type.find([' ', '\t']) {
        Some(idx) => (
            &rest_after_type[..idx],
            rest_after_type[idx..].trim_matches([' ', '\t']),
        ),
        None => (rest_after_type, ""),
    };
    if key_b64.is_empty() {
        return Err("SSH public key is missing base64 key blob".into());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(key_b64)
        .map_err(|e| format!("invalid base64 SSH key blob: {e}"))?;
    if decoded.len() < 16 {
        return Err("SSH public key blob is too short".into());
    }
    if comment.is_empty() {
        Ok(format!("{key_type} {key_b64}"))
    } else {
        Ok(format!("{key_type} {key_b64} {comment}"))
    }
}

/// Sync all registered user SSH public keys and repo deploy keys atomically to
/// `<git_dir>/arks/forge/authorized_keys` (or active legacy `<git_dir>/arks-forge/authorized_keys`).
pub(crate) fn sync_authorized_keys(git_dir: &Path, store: &ForgeStore) {
    let path = crate::web_ui::store::active_forge_dir(git_dir).join("authorized_keys");
    let mut lines = Vec::new();
    for u in &store.users {
        let safe_user = sanitize_single_line_label(&u.username);
        for k in &u.ssh_keys {
            let Ok(clean_key) = validate_openssh_public_key(&k.public_key) else {
                continue;
            };
            let safe_title = sanitize_single_line_label(&k.title);
            lines.push(format!("# {safe_user} ({safe_title})\n{clean_key}"));
        }
    }
    for dk in &store.deploy_keys {
        let Ok(clean_key) = validate_openssh_public_key(&dk.public_key) else {
            continue;
        };
        let safe_title = sanitize_single_line_label(&dk.title);
        let mode = if dk.read_only { "ro" } else { "rw" };
        lines.push(format!(
            "# deploy-key#{} ({safe_title}, {mode})\n{clean_key}",
            dk.id
        ));
    }
    let payload = if lines.is_empty() {
        String::new()
    } else {
        lines.join("\n") + "\n"
    };
    let _ = crate::web_ui::store::atomic_write_file(&path, payload.as_bytes());
}

/// Render `GET /settings/keys` — self-service SSH key management.
pub fn render_ssh_keys(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let store = ctx.forge_store(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let actor = resolve_actor(&store, req)
        .map(|(u, _)| u)
        .unwrap_or_else(|| "operator".into());
    let add_action = ctx.path("/settings/keys");
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("SSH Keys — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el("div", &[Attr::Class("toolbar")], |tb: &mut HtmlBuf| {
                tb.el("strong", &[], "SSH Public Keys");
                tb.el("span", &[Attr::Class("muted")], |s: &mut HtmlBuf| {
                    s.text("Synced to ");
                    s.el("code", &[], "arks/forge/authorized_keys");
                });
            });
            Card::flush_simple("Registered Keys", |c: &mut HtmlBuf| {
                c.el("table", &[Attr::Class("tree-table")], |t: &mut HtmlBuf| {
                    let mut count = 0usize;
                    for u in &store.users {
                        for (idx, k) in u.ssh_keys.iter().enumerate() {
                            count += 1;
                            let user_badge = format!("@{}", u.username);
                            let fp = if !k.fingerprint.is_empty() {
                                k.fingerprint.clone()
                            } else {
                                ssh_key_fingerprint(&k.public_key).unwrap_or_default()
                            };
                            let key_preview: String = k.public_key.chars().take(60).collect();
                            let del_action =
                                ctx.path(&format!("/settings/keys/{}/{idx}/delete", u.username));
                            t.el("tr", &[], |tr: &mut HtmlBuf| {
                                tr.el("td", &[], |td: &mut HtmlBuf| {
                                    td.el("strong", &[], k.title.as_str());
                                    td.text(" ");
                                    Badge::new(&user_badge, BadgeTone::Neutral).render_to(td);
                                    if !fp.is_empty() {
                                        td.el("div", &[Attr::Class("mono u-text-sm")], fp.as_str());
                                    }
                                    td.el(
                                        "div",
                                        &[Attr::Class("muted mono u-text-sm")],
                                        key_preview.as_str(),
                                    );
                                });
                                tr.el("td", &[Attr::Class("u-right")], |td: &mut HtmlBuf| {
                                    Form::post(ctx, &del_action, "", |f: &mut HtmlBuf| {
                                        f.el(
                                            "button",
                                            &[Attr::Class("btn"), Attr::Type("submit")],
                                            "Delete",
                                        );
                                    })
                                    .render_to(td);
                                });
                            });
                        }
                    }
                    if count == 0 {
                        t.el("tr", &[], |tr: &mut HtmlBuf| {
                            tr.el(
                                "td",
                                &[Attr::Colspan("2"), Attr::Class("muted")],
                                "No SSH public keys registered yet.",
                            );
                        });
                    }
                });
            })
            .render_to(out);
            Card::flush_simple("Add SSH Key", |c: &mut HtmlBuf| {
                Form::post(
                    ctx,
                    &add_action,
                    "card-body u-stack u-gap-25",
                    |f: &mut HtmlBuf| {
                        TextInput::text("username", &actor, "Username")
                            .required()
                            .render_to(f);
                        TextInput::text("title", "", "Key title (e.g. Laptop Ed25519)")
                            .required()
                            .render_to(f);
                        f.el(
                            "textarea",
                            &[
                                Attr::Class("input mono"),
                                Attr::Name("public_key"),
                                Attr::Rows("3"),
                                Attr::Placeholder("ssh-ed25519 AAAA..."),
                                Attr::Required,
                            ],
                            (),
                        );
                        f.el(
                            "button",
                            &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                            "Add SSH Key",
                        );
                    },
                )
                .render_to(c);
            })
            .render_to(out);
        },
    )
}

/// Handle `POST /settings/keys`.
pub fn handle_add_ssh_key(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let raw_title = form.get("title").map(String::as_str).unwrap_or("");
    if raw_title.contains(['\r', '\n', '\0']) {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid SSH key title",
            "SSH key title must not contain newlines or control characters.",
        );
    }
    let title = sanitize_single_line_label(raw_title);
    let raw_pubkey = form.get("public_key").map(String::as_str).unwrap_or("");
    if title.is_empty() || raw_pubkey.trim_matches([' ', '\t']).is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid SSH key",
            "Title and public key are required.",
        );
    }
    let normalized_pubkey = match validate_openssh_public_key(raw_pubkey) {
        Ok(k) => k,
        Err(msg) => {
            return render_view(
                400,
                ctx,
                ActiveTab::Settings,
                "Invalid SSH public key",
                |out: &mut HtmlBuf| {
                    out.el("div", &[Attr::Class("card")], |c: &mut HtmlBuf| {
                        c.el("div", &[Attr::Class("card-body")], msg.as_str());
                    });
                },
            );
        }
    };
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let username = resolve_actor(&store, req)
        .map(|(u, _)| u)
        .or_else(|| form.get("username").map(|s| sanitize_single_line_label(s)))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "operator".into());
    let fp = ssh_key_fingerprint(&normalized_pubkey).unwrap_or_default();
    if let Some(user) = store.users.iter_mut().find(|u| u.username == username) {
        user.ssh_keys.push(SshKeyRecord {
            title: title.clone(),
            public_key: normalized_pubkey,
            added_at: now_unix(),
            fingerprint: fp.clone(),
        });
    } else {
        store.users.push(UserAccount {
            username: username.clone(),
            password_hash: String::new(),
            role: "maintainer".into(),
            ssh_keys: vec![SshKeyRecord {
                title: title.clone(),
                public_key: normalized_pubkey,
                added_at: now_unix(),
                fingerprint: fp.clone(),
            }],
            created_at: now_unix(),
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
    }
    sync_authorized_keys(repo.common_dir(), &store);
    let _ = store.commit();
    crate::web_ui::admin_2fa::record_audit(
        repo.common_dir(),
        &username,
        "auth.ssh_key.added",
        &format!("title={title} fp={fp} {}", audit_req_meta(req)),
    );
    ctx.redirect("/settings/keys")
}

/// Handle `POST /settings/keys/{user}/{idx}/delete` removing an SSH public key and
/// atomically re-syncing `authorized_keys`.
pub fn handle_delete_ssh_key(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
    user: &str,
    idx_str: &str,
) -> HttpResponse {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    if !store.users.is_empty() {
        match resolve_actor(&store, req) {
            Some((actor, role)) if role == "admin" || actor == user => {}
            Some(_) => {
                return HttpResponse {
                    status: 403,
                    content_type: "text/plain; charset=utf-8".into(),
                    body: b"Forbidden: you may only delete your own SSH keys unless admin.\n"
                        .to_vec(),
                    www_authenticate: None,
                    extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
                };
            }
            None => {
                return HttpResponse {
                    status: 401,
                    content_type: "text/plain; charset=utf-8".into(),
                    body: b"Authentication required.\n".to_vec(),
                    www_authenticate: None,
                    extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
                };
            }
        }
    }
    let Ok(idx) = idx_str.parse::<usize>() else {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid key index",
            "Invalid SSH key index.",
        );
    };
    let Some(acct) = store.users.iter_mut().find(|u| u.username == user) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Settings,
            "Not found",
            "User not found.",
        );
    };
    if idx >= acct.ssh_keys.len() {
        return render_page(
            404,
            ctx,
            ActiveTab::Settings,
            "Not found",
            "SSH key not found.",
        );
    }
    acct.ssh_keys.remove(idx);
    sync_authorized_keys(repo.common_dir(), &store);
    let _ = store.commit();
    ctx.redirect("/settings/keys")
}

/// Render `GET /settings/tokens` — Personal Access Token management.
pub fn render_tokens(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let store = ctx.forge_store(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let actor_ctx = resolve_actor(&store, req);
    let bootstrap = store.users.is_empty();
    let actor = actor_ctx
        .as_ref()
        .map(|(u, _)| u.clone())
        .unwrap_or_else(|| "operator".into());
    let visible: Vec<&PatRecord> = store
        .pats
        .iter()
        .filter(|p| pat_access_allowed(&store, actor_ctx.as_ref(), &p.username))
        .collect();
    let create_action = ctx.path("/settings/tokens");
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Tokens — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el("div", &[Attr::Class("toolbar")], |tb: &mut HtmlBuf| {
                tb.el("strong", &[], "Personal Access Tokens (PAT)");
            });
            Card::flush_simple("Active Tokens", |c: &mut HtmlBuf| {
                c.el("table", &[Attr::Class("tree-table")], |t: &mut HtmlBuf| {
                    if visible.is_empty() {
                        t.el("tr", &[], |tr: &mut HtmlBuf| {
                            tr.el(
                                "td",
                                &[Attr::Colspan("2"), Attr::Class("muted")],
                                "No Personal Access Tokens issued yet.",
                            );
                        });
                    } else {
                        for p in &visible {
                            let user_badge = format!("@{}", p.username);
                            let prefix_lbl = format!("{}…", p.prefix);
                            let created = format_timestamp(p.created_at);
                            let revoke_action =
                                ctx.path(&format!("/settings/tokens/{}/revoke", p.id));
                            t.el("tr", &[], |tr: &mut HtmlBuf| {
                                tr.el("td", &[], |td: &mut HtmlBuf| {
                                    td.el("strong", &[], p.name.as_str());
                                    td.text(" ");
                                    Badge::new(&user_badge, BadgeTone::Neutral).render_to(td);
                                    td.text(" ");
                                    td.el("code", &[Attr::Class("muted")], prefix_lbl.as_str());
                                    td.text(" ");
                                    td.el("span", &[Attr::Class("muted")], created.as_str());
                                });
                                tr.el("td", &[Attr::Class("u-right")], |td: &mut HtmlBuf| {
                                    Form::post(ctx, &revoke_action, "", |f: &mut HtmlBuf| {
                                        f.el(
                                            "button",
                                            &[Attr::Class("btn"), Attr::Type("submit")],
                                            "Revoke",
                                        );
                                    })
                                    .render_to(td);
                                });
                            });
                        }
                    }
                });
            })
            .render_to(out);
            Card::flush_simple("Generate Token", |c: &mut HtmlBuf| {
                Form::post(
                    ctx,
                    &create_action,
                    "card-body u-flex u-gap-2 u-wrap",
                    |f: &mut HtmlBuf| {
                        if bootstrap {
                            TextInput::text("username", &actor, "Username")
                                .required()
                                .render_to(f);
                        }
                        TextInput::text("name", "", "Token label (e.g. CI bot)")
                            .with_class("u-grow-2")
                            .required()
                            .render_to(f);
                        f.el(
                            "button",
                            &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                            "Generate PAT",
                        );
                    },
                )
                .render_to(c);
            })
            .render_to(out);
        },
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
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    // Once any user exists, a PAT is always minted for the authenticated actor;
    // the form `username` field is honored only in zero-user bootstrap mode.
    let username = match resolve_actor(&store, req) {
        Some((u, _)) => u,
        None if store.users.is_empty() => form
            .get("username")
            .map(|s| sanitize_single_line_label(s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "operator".into()),
        None => return auth_required_response(),
    };
    // Parse optional comma/space-separated PAT scopes (default: repo:read, repo:write).
    let scopes: Vec<String> = match form
        .get("scopes")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let mut out = Vec::new();
            for s in raw
                .split([',', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !VALID_PAT_SCOPES.contains(&s) {
                    return render_page(
                        400,
                        ctx,
                        ActiveTab::Settings,
                        "Invalid PAT scope",
                        "Unsupported PAT scope requested.",
                    );
                }
                if !out.iter().any(|x| x == s) {
                    out.push(s.to_string());
                }
            }
            out
        }
        None => vec!["repo:read".into(), "repo:write".into()],
    };
    let now = now_unix();
    let expires_at = form
        .get("expires_days")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&d| d > 0)
        .map(|d| now + d.saturating_mul(86_400));
    let raw_tok = generate_token("arks_pat_");
    let id = store.next_pat_id.max(1);
    store.next_pat_id = id + 1;
    store.pats.push(PatRecord {
        id,
        username: username.clone(),
        name: name.to_string(),
        token_hash: sha256_hex(raw_tok.as_bytes()),
        prefix: raw_tok.chars().take(14).collect(),
        created_at: now,
        scopes,
        expires_at,
        last_used_at: None,
    });
    let _ = store.commit();
    crate::web_ui::admin_2fa::record_audit(
        repo.common_dir(),
        &username,
        "pat.created",
        &format!("{username}#{id} {}", audit_req_meta(req)),
    );
    let back_href = ctx.path("/settings/tokens");
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        "Token Created",
        |out: &mut HtmlBuf| {
            Card::flush_simple("Token Created (copy now)", |c: &mut HtmlBuf| {
                c.el("div", &[Attr::Class("card-body")], |b: &mut HtmlBuf| {
                    b.el("p", &[], "Your new Personal Access Token:");
                    b.el("pre", &[Attr::Class("mono")], raw_tok.as_str());
                    b.el(
                        "a",
                        &[Attr::Class("btn"), Attr::Href(&back_href)],
                        "Back to Tokens",
                    );
                });
            })
            .render_to(out);
        },
    )
}

/// Handle `POST /settings/tokens/<id>/revoke`.
/// Only the token owner or an admin may revoke a PAT (zero-user bootstrap mode excepted).
pub fn handle_revoke_token(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
    id_str: &str,
) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return ctx.redirect("/settings/tokens");
    };
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let actor = resolve_actor(&store, req);
    let Some(owner) = store
        .pats
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.username.clone())
    else {
        return ctx.redirect("/settings/tokens");
    };
    if !pat_access_allowed(&store, actor.as_ref(), &owner) {
        return if actor.is_none() {
            auth_required_response()
        } else {
            forbidden_text_response(
                "Forbidden: you may only revoke your own tokens unless admin.\n",
            )
        };
    }
    store.pats.retain(|p| p.id != id);
    let _ = store.commit();
    let who = actor.map(|(u, _)| u).unwrap_or_else(|| "operator".into());
    crate::web_ui::admin_2fa::record_audit(
        repo.common_dir(),
        &who,
        "pat.revoked",
        &format!("{owner}#{id} {}", audit_req_meta(req)),
    );
    ctx.redirect("/settings/tokens")
}

/// PAT visibility / revocation rule: zero-user bootstrap mode, the token owner, or an admin.
pub(crate) fn pat_access_allowed(
    store: &ForgeStore,
    actor: Option<&(String, String)>,
    pat_owner: &str,
) -> bool {
    if store.users.is_empty() {
        return true;
    }
    matches!(actor, Some((u, role)) if role == "admin" || u == pat_owner)
}

fn auth_required_response() -> HttpResponse {
    HttpResponse {
        status: 401,
        content_type: "text/plain; charset=utf-8".into(),
        body: b"Authentication required.\n".to_vec(),
        www_authenticate: None,
        extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
    }
}

fn forbidden_text_response(msg: &str) -> HttpResponse {
    HttpResponse {
        status: 403,
        content_type: "text/plain; charset=utf-8".into(),
        body: msg.as_bytes().to_vec(),
        www_authenticate: None,
        extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
    }
}

/// Self-hosted RFC 8628 `POST /login/device/code`.
pub fn handle_device_code(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_json_response();
    }
    let device_code = generate_token("arks_dev_");
    let raw_hex = sha256_hex(device_code.as_bytes()).to_ascii_uppercase();
    let user_code = format!("{}-{}", &raw_hex[..4], &raw_hex[4..8]);
    let interval = 5u64;
    store.device_codes.push(DeviceCodeRecord {
        device_code: device_code.clone(),
        user_code: user_code.clone(),
        approved_user: None,
        expires_at: now_unix() + 600,
        denied: false,
        last_polled_at: 0,
        interval,
    });
    let _ = store.commit();
    let verification_uri = format!("{}login/device", ctx.clone_url);
    json_response(
        200,
        &serde_json::json!({
            "device_code": device_code,
            "user_code": user_code,
            "verification_uri": verification_uri,
            "expires_in": 600,
            "interval": interval
        }),
    )
}

/// Render `GET /login/device` browser approval form.
pub fn render_device_approve(_repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let action = ctx.path("/login/device");
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Authorize Device — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el(
                "div",
                &[Attr::Class("card u-max-w-md u-center-box")],
                |c: &mut HtmlBuf| {
                    c.el("div", &[Attr::Class("card-header")], |h: &mut HtmlBuf| {
                        h.el("strong", &[], "Authorize CLI Device");
                    });
                    Form::post(
                        ctx,
                        &action,
                        "card-body u-stack u-gap-25",
                        |f: &mut HtmlBuf| {
                            TextInput::text("user_code", "", "XXXX-YYYY")
                                .with_class("mono")
                                .required()
                                .render_to(f);
                            TextInput::text("username", "", "Username (default: operator)")
                                .render_to(f);
                            f.el(
                                "button",
                                &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                                "Approve Device",
                            );
                        },
                    )
                    .render_to(c);
                },
            );
        },
    )
}

/// Handle `POST /login/device` marking `user_code` as approved or denied (`action=deny`).
pub fn handle_device_approve(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let code = form.get("user_code").map(|s| s.trim()).unwrap_or("");
    let deny = form.get("action").map(|s| s.trim()) == Some("deny");
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    if let Err(denied_resp) = verify_csrf_if_mutating(&store, req) {
        return denied_resp;
    }
    let user = if store.users.is_empty() {
        form.get("username")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| "operator".into())
    } else {
        match resolve_actor(&store, req) {
            Some((u, _)) => u,
            None => {
                return HttpResponse {
                    status: 401,
                    content_type: "text/plain; charset=utf-8".into(),
                    body:
                        b"Authentication required: sign in at /login before authorizing a device.\n"
                            .to_vec(),
                    www_authenticate: Some("Basic realm=\"arks\"".into()),
                    extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
                };
            }
        }
    };
    if let Some(rec) = store
        .device_codes
        .iter_mut()
        .find(|d| d.user_code.eq_ignore_ascii_case(code))
    {
        if deny {
            rec.denied = true;
            let _ = store.commit();
            return render_page(
                200,
                ctx,
                ActiveTab::Settings,
                "Device Denied",
                "<div class=\"card\"><div class=\"card-body\">Device authorization request was denied.</div></div>",
            );
        }
        rec.approved_user = Some(user);
        let _ = store.commit();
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

/// Self-hosted RFC 8628 + OAuth 2.1 `POST /login/oauth/access_token`.
pub fn handle_device_token(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    if let Some(resp) = crate::web_ui::oauth_oidc::try_handle_oauth_token_grant(repo, req) {
        return resp;
    }
    let form = parse_form_urlencoded(&req.body);
    let device_code = form.get("device_code").map(|s| s.trim()).unwrap_or("");
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_json_response();
    }
    let now = now_unix();
    let Some(idx) = store
        .device_codes
        .iter()
        .position(|d| d.device_code == device_code)
    else {
        return json_response(400, &serde_json::json!({"error": "invalid_grant"}));
    };
    if store.device_codes[idx].denied {
        store.device_codes.remove(idx);
        let _ = store.commit();
        return json_response(400, &serde_json::json!({"error": "access_denied"}));
    }
    if store.device_codes[idx].expires_at < now {
        store.device_codes.remove(idx);
        let _ = store.commit();
        return json_response(400, &serde_json::json!({"error": "expired_token"}));
    }
    let Some(approved_user) = store.device_codes[idx].approved_user.clone() else {
        let rec = &mut store.device_codes[idx];
        let min_gap = rec.interval.max(1) as i64;
        if rec.last_polled_at > 0 && now.saturating_sub(rec.last_polled_at) < min_gap {
            rec.interval = rec.interval.saturating_add(5);
            rec.last_polled_at = now;
            let next_interval = rec.interval;
            let _ = store.commit();
            return json_response(
                400,
                &serde_json::json!({"error": "slow_down", "interval": next_interval}),
            );
        }
        rec.last_polled_at = now;
        let _ = store.commit();
        return json_response(400, &serde_json::json!({"error": "authorization_pending"}));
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
        scopes: vec!["repo:read".into(), "repo:write".into()],
        expires_at: None,
        last_used_at: None,
    });
    let _ = store.commit();
    json_response(
        200,
        &serde_json::json!({
            "access_token": raw_tok,
            "token_type": "bearer",
            "scope": "repo"
        }),
    )
}
