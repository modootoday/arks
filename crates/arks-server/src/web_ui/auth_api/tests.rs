use super::*;
use crate::web_ui::RepoContext;
use crate::web_ui::store::UserAccount;
use arks_repo::Repository;
use std::fs;

fn acct(name: &str, role: &str, pw: &str, totp: Option<&str>) -> UserAccount {
    UserAccount {
        username: name.into(),
        password_hash: hash_user_password(name, pw),
        role: role.into(),
        ssh_keys: Vec::new(),
        created_at: 0,
        totp_secret_b32: totp.map(str::to_string),
        recovery_codes: Vec::new(),
        external_ids: Vec::new(),
    }
}

fn basic(user: &str, secret: &str) -> HttpRequest {
    use base64::Engine as _;
    let mut r = HttpRequest::new("GET", "/info/refs", "", Vec::new());
    let b64 = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{secret}"));
    r.authorization = Some(format!("Basic {b64}"));
    r
}

#[test]
fn basic_password_is_rejected_when_totp_is_enabled() {
    let mut store = ForgeStore::default();
    store.users.push(acct(
        "alice",
        "maintainer",
        "pw-alice",
        Some("JBSWY3DPEHPK3PXP"),
    ));
    store.users.push(acct("bob", "maintainer", "pw-bob", None));
    assert!(resolve_actor(&store, &basic("alice", "pw-alice")).is_none());
    assert_eq!(
        resolve_actor(&store, &basic("bob", "pw-bob")).map(|(u, _)| u),
        Some("bob".to_string())
    );
    // A PAT still authenticates a 2FA-enabled account over Basic auth.
    store.pats.push(PatRecord {
        id: 1,
        username: "alice".into(),
        name: "ci".into(),
        token_hash: sha256_hex(b"arks_pat_secret"),
        prefix: "arks_pat_secr".into(),
        created_at: 0,
        scopes: Vec::new(),
        expires_at: None,
        last_used_at: None,
    });
    assert_eq!(
        resolve_actor(&store, &basic("alice", "arks_pat_secret")).map(|(u, _)| u),
        Some("alice".to_string())
    );
}

#[test]
fn pat_access_is_owner_or_admin_once_users_exist() {
    let mut store = ForgeStore::default();
    assert!(
        pat_access_allowed(&store, None, "anyone"),
        "bootstrap mode stays open"
    );
    store.users.push(acct("root", "admin", "x", None));
    store.users.push(acct("bob", "maintainer", "x", None));
    let bob = ("bob".to_string(), "maintainer".to_string());
    let root = ("root".to_string(), "admin".to_string());
    assert!(pat_access_allowed(&store, Some(&bob), "bob"));
    assert!(!pat_access_allowed(&store, Some(&bob), "root"));
    assert!(pat_access_allowed(&store, Some(&root), "bob"));
    assert!(!pat_access_allowed(&store, None, "bob"));
}

#[test]
fn last_admin_cannot_be_demoted() {
    use super::super::admin_2fa::would_remove_last_admin;
    let users = vec![
        acct("root", "admin", "x", None),
        acct("bob", "maintainer", "x", None),
    ];
    assert!(would_remove_last_admin(&users, "root", "maintainer"));
    assert!(!would_remove_last_admin(&users, "root", "admin"));
    assert!(!would_remove_last_admin(&users, "bob", "reader"));
    let two = vec![acct("a", "admin", "x", None), acct("b", "admin", "x", None)];
    assert!(!would_remove_last_admin(&two, "a", "reader"));
}

#[test]
fn pbkdf2_hmac_sha256_known_answer_vectors() {
    // Standard PBKDF2-HMAC-SHA256 KAT (password="password", salt="salt", c=1, dkLen=32)
    let dk1 = pbkdf2_hmac_sha256_32(b"password", b"salt", 1);
    assert_eq!(
        hex_encode(&dk1),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    // c=2
    let dk2 = pbkdf2_hmac_sha256_32(b"password", b"salt", 2);
    assert_eq!(
        hex_encode(&dk2),
        "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
    );
}

#[test]
fn password_hash_uses_pbkdf2_and_supports_legacy() {
    let h1 = hash_user_password("alice", "hunter2");
    let h2 = hash_user_password("alice", "hunter2");
    assert!(h1.starts_with("pbkdf2_sha256$600000$"));
    assert!(!password_needs_rehash(&h1));
    assert!(password_needs_rehash("pbkdf2_sha256$100000$00$00"));
    assert_ne!(h1, h2, "per-password random salt must differ");
    assert!(verify_user_password("alice", "hunter2", &h1));
    assert!(!verify_user_password("alice", "wrong", &h1));

    // Legacy arks-pw-v1 backwards compatibility
    let legacy = sha256_hex(b"arks-pw-v1:alice:oldpass");
    assert!(verify_user_password("alice", "oldpass", &legacy));
    assert!(!verify_user_password("alice", "wrong", &legacy));
}

#[test]
fn csprng_tokens_have_192_bits_and_unique() {
    let t1 = generate_token("arks_sess_");
    let t2 = generate_token("arks_sess_");
    assert_eq!(t1.len(), "arks_sess_".len() + 48);
    assert_ne!(t1, t2);
}

#[test]
fn mandatory_csrf_rejects_omitted_token_for_cookie_sessions() {
    let mut store = ForgeStore::default();
    store.users.push(UserAccount {
        username: "admin".into(),
        password_hash: hash_user_password("admin", "pw"),
        role: "admin".into(),
        ssh_keys: Vec::new(),
        created_at: 1,
        totp_secret_b32: None,
        recovery_codes: Vec::new(),
        external_ids: Vec::new(),
    });
    store.sessions.push(SessionRecord {
        token: "tok_abc".into(),
        username: "admin".into(),
        csrf_token: "csrf_xyz".into(),
        expires_at: now_unix() + 3600,
        last_seen_at: 0,
    });

    let mut req_missing = HttpRequest::new("POST", "/issues", "", b"title=hello".to_vec());
    req_missing.cookie = Some("arks_session=tok_abc".into());
    let err = enforce_write_rbac(&store, &req_missing).unwrap_err();
    assert_eq!(err.status, 403);

    let mut req_valid = HttpRequest::new(
        "POST",
        "/issues",
        "",
        b"title=hello&_csrf=csrf_xyz".to_vec(),
    );
    req_valid.cookie = Some("arks_session=tok_abc".into());
    assert_eq!(
        enforce_write_rbac(&store, &req_valid).unwrap(),
        Some("admin".into())
    );
}

#[test]
fn secure_cookie_flag_follows_https_scheme() {
    let http_req = HttpRequest::new("POST", "/login", "", Vec::new());
    assert!(!session_cookie_header("t", &http_req, false).contains("Secure"));

    let mut https_req = HttpRequest::new("POST", "/login", "", Vec::new());
    https_req.forwarded_proto = Some("https".into());
    assert!(session_cookie_header("t", &https_req, false).contains("; Secure"));
}

#[test]
fn openssh_public_key_validator_blocks_injection_and_accepts_valid_keys() {
    let valid_ed25519 = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey alice@example.invalid";
    assert_eq!(
        validate_openssh_public_key(valid_ed25519).unwrap(),
        valid_ed25519
    );

    // Reject option prefixes, newlines, CR, NUL, unknown types, and invalid base64.
    assert!(
        validate_openssh_public_key(
            "command=\"/bin/sh\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey"
        )
        .is_err()
    );
    assert!(validate_openssh_public_key(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey\nssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey"
    )
    .is_err());
    assert!(
        validate_openssh_public_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey\rcomment")
            .is_err()
    );
    assert!(validate_openssh_public_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey\0").is_err());
    assert!(validate_openssh_public_key("ssh-dss AAAAB3NzaC1kc3MAAACBTest").is_err());
    assert!(validate_openssh_public_key("ssh-ed25519 !!!not-base64!!!").is_err());
    assert!(validate_openssh_public_key("ssh-ed25519 AQID").is_err());
}

#[test]
fn add_and_delete_ssh_key_enforces_validation_rbac_and_syncs_authorized_keys() {
    let dir = tempfile::tempdir().unwrap();
    let bare = super::super::init_bare_repo(dir.path(), "demo", "Demo").unwrap();
    let repo = Repository::open(&bare).unwrap();
    {
        let mut st = ForgeStore::lock_mut(repo.common_dir());
        st.users.push(UserAccount {
            username: "alice".into(),
            password_hash: hash_user_password("alice", "pw"),
            role: "maintainer".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        st.users.push(UserAccount {
            username: "bob".into(),
            password_hash: hash_user_password("bob", "pw"),
            role: "maintainer".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        st.sessions.push(SessionRecord {
            token: "tok_alice".into(),
            username: "alice".into(),
            csrf_token: "csrf_alice".into(),
            expires_at: now_unix() + 3600,
            last_seen_at: 0,
        });
        st.sessions.push(SessionRecord {
            token: "tok_bob".into(),
            username: "bob".into(),
            csrf_token: "csrf_bob".into(),
            expires_at: now_unix() + 3600,
            last_seen_at: 0,
        });
        st.commit().unwrap();
    }
    let ctx = super::super::RepoContext {
        name: "demo".into(),
        description: String::new(),
        default_branch: "main".into(),
        clone_url: "http://127.0.0.1/".into(),
        branches: Vec::new(),
        tags: Vec::new(),
        has_lfs: false,
        mount: crate::web::core::ctx::MountPrefix::root(),
        session: None,
        csrf_override: None,
        htmx: crate::web::core::ctx::HtmxInfo::default(),
        store: None,
    };

    // Title containing newline must be rejected with 400.
    let mut bad_title_req = HttpRequest::new(
        "POST",
        "/settings/keys",
        "",
        b"title=bad%0Atitle&public_key=ssh-ed25519+AAAAC3NzaC1lZDI1NTE5AAAAITestKey&_csrf=csrf_alice"
            .to_vec(),
    );
    bad_title_req.cookie = Some("arks_session=tok_alice".into());
    assert_eq!(handle_add_ssh_key(&repo, &ctx, &bad_title_req).status, 400);

    // Valid add succeeds and writes authorized_keys.
    let mut add_req = HttpRequest::new(
        "POST",
        "/settings/keys",
        "",
        b"title=laptop&public_key=ssh-ed25519+AAAAC3NzaC1lZDI1NTE5AAAAITestKey&_csrf=csrf_alice"
            .to_vec(),
    );
    add_req.cookie = Some("arks_session=tok_alice".into());
    assert_eq!(handle_add_ssh_key(&repo, &ctx, &add_req).status, 303);
    let auth_keys_path = super::super::store::forge_dir(repo.common_dir()).join("authorized_keys");
    let auth_keys = fs::read_to_string(&auth_keys_path).unwrap();
    assert!(auth_keys.contains("AAAAC3NzaC1lZDI1NTE5AAAAITestKey"));

    // Non-admin bob cannot delete alice's key.
    let mut bob_del = HttpRequest::new(
        "POST",
        "/settings/keys/alice/0/delete",
        "",
        b"_csrf=csrf_bob".to_vec(),
    );
    bob_del.cookie = Some("arks_session=tok_bob".into());
    assert_eq!(
        handle_delete_ssh_key(&repo, &ctx, &bob_del, "alice", "0").status,
        403
    );

    // Alice can delete her own key and authorized_keys is emptied.
    let mut alice_del = HttpRequest::new(
        "POST",
        "/settings/keys/alice/0/delete",
        "",
        b"_csrf=csrf_alice".to_vec(),
    );
    alice_del.cookie = Some("arks_session=tok_alice".into());
    assert_eq!(
        handle_delete_ssh_key(&repo, &ctx, &alice_del, "alice", "0").status,
        303
    );
    let auth_keys_after = fs::read_to_string(&auth_keys_path).unwrap();
    assert!(!auth_keys_after.contains("AAAAC3NzaC1lZDI1NTE5AAAAITestKey"));
}

#[test]
fn corrupt_store_fails_closed_with_503_across_auth_and_api() {
    let dir = tempfile::tempdir().unwrap();
    let bare = super::super::init_bare_repo(dir.path(), "demo", "Demo").unwrap();
    let repo = Repository::open(&bare).unwrap();
    let forge_dir = super::super::store::forge_dir(repo.common_dir());
    fs::create_dir_all(&forge_dir).unwrap();
    fs::write(forge_dir.join("store.json"), b"{invalid json").unwrap();

    let store = ForgeStore::load_shared(repo.common_dir());
    assert!(store.corrupt);
    assert!(!can_read_repo(
        &store,
        &HttpRequest::new("GET", "/", "", Vec::new())
    ));

    let req = HttpRequest::new("GET", "/api/v1/repo", "", Vec::new());
    let ctx = super::super::RepoContext {
        name: "demo".into(),
        description: String::new(),
        default_branch: "main".into(),
        clone_url: "http://127.0.0.1/".into(),
        branches: Vec::new(),
        tags: Vec::new(),
        has_lfs: false,
        mount: crate::web::core::ctx::MountPrefix::root(),
        session: None,
        csrf_override: None,
        htmx: crate::web::core::ctx::HtmxInfo::default(),
        store: None,
    };
    let resp = handle_unified_api(&repo, &ctx, &req).unwrap();
    assert_eq!(resp.status, 503);
    let write_err =
        enforce_write_rbac(&store, &HttpRequest::new("POST", "/issues", "", Vec::new()))
            .unwrap_err();
    assert_eq!(write_err.status, 503);
}

#[test]
fn logout_csrf_and_sec_fetch_site_cross_site_rejection() {
    let mut store = ForgeStore::default();
    store.users.push(UserAccount {
        username: "admin".into(),
        password_hash: hash_user_password("admin", "pw"),
        role: "admin".into(),
        ssh_keys: Vec::new(),
        created_at: 1,
        totp_secret_b32: None,
        recovery_codes: Vec::new(),
        external_ids: Vec::new(),
    });
    store.sessions.push(SessionRecord {
        token: "tok_logout".into(),
        username: "admin".into(),
        csrf_token: "csrf_logout".into(),
        expires_at: now_unix() + 3600,
        last_seen_at: 0,
    });

    // Sec-Fetch-Site: cross-site with Cookie and no Origin must be rejected.
    let mut cross_site = HttpRequest::new("POST", "/issues", "", b"_csrf=csrf_logout".to_vec());
    cross_site.cookie = Some("arks_session=tok_logout".into());
    assert_eq!(
        verify_csrf_with_fetch_site(&store, &cross_site, Some("cross-site"))
            .unwrap_err()
            .status,
        403
    );

    // Logout with cookie and neither _csrf nor matching Origin is rejected with 403.
    let mut forged_logout = HttpRequest::new("POST", "/logout", "", Vec::new());
    forged_logout.cookie = Some("arks_session=tok_logout".into());
    assert_eq!(
        verify_logout_csrf(&store, &forged_logout, None)
            .unwrap_err()
            .status,
        403
    );

    // Logout with valid _csrf succeeds.
    let mut csrf_logout = HttpRequest::new("POST", "/logout", "", b"_csrf=csrf_logout".to_vec());
    csrf_logout.cookie = Some("arks_session=tok_logout".into());
    assert!(verify_logout_csrf(&store, &csrf_logout, None).is_ok());

    // Logout with matching same-origin Origin succeeds, mismatched Origin is rejected.
    let mut same_origin_logout = HttpRequest::new("POST", "/logout", "", Vec::new());
    same_origin_logout.cookie = Some("arks_session=tok_logout".into());
    same_origin_logout.host = Some("127.0.0.1:8080".into());
    same_origin_logout.origin = Some("http://127.0.0.1:8080".into());
    assert!(verify_logout_csrf(&store, &same_origin_logout, None).is_ok());

    let mut evil_origin_logout = same_origin_logout.clone();
    evil_origin_logout.origin = Some("https://evil.example.invalid".into());
    assert_eq!(
        verify_logout_csrf(&store, &evil_origin_logout, None)
            .unwrap_err()
            .status,
        403
    );
}

#[test]
fn bogus_authorization_header_does_not_fall_back_to_cookie_session() {
    let mut store = ForgeStore::default();
    store.users.push(UserAccount {
        username: "admin".into(),
        password_hash: hash_user_password("admin", "pw"),
        role: "admin".into(),
        ssh_keys: Vec::new(),
        created_at: 1,
        totp_secret_b32: None,
        recovery_codes: Vec::new(),
        external_ids: Vec::new(),
    });
    store.sessions.push(SessionRecord {
        token: "tok_cookie_valid".into(),
        username: "admin".into(),
        csrf_token: "csrf_cookie_valid".into(),
        expires_at: now_unix() + 3600,
        last_seen_at: 0,
    });

    // Bogus Basic header + valid session cookie MUST NOT authenticate or bypass CSRF.
    let mut req_basic_bogus =
        HttpRequest::new("POST", "/issues", "", b"title=csrf_attempt".to_vec());
    req_basic_bogus.authorization = Some("Basic bogus".into());
    req_basic_bogus.cookie = Some("arks_session=tok_cookie_valid".into());
    assert_eq!(resolve_actor(&store, &req_basic_bogus), None);
    assert_eq!(
        enforce_write_rbac(&store, &req_basic_bogus)
            .unwrap_err()
            .status,
        401
    );
    assert_eq!(
        enforce_admin_rbac(&store, &req_basic_bogus)
            .unwrap_err()
            .status,
        401
    );

    // Bogus Bearer header + valid session cookie MUST ALSO return None and fail with 401.
    let mut req_bearer_bogus =
        HttpRequest::new("POST", "/issues", "", b"title=csrf_attempt".to_vec());
    req_bearer_bogus.authorization = Some("Bearer invalid_pat_token".into());
    req_bearer_bogus.cookie = Some("arks_session=tok_cookie_valid".into());
    assert_eq!(resolve_actor(&store, &req_bearer_bogus), None);
    assert_eq!(
        enforce_write_rbac(&store, &req_bearer_bogus)
            .unwrap_err()
            .status,
        401
    );

    // Without Authorization header, cookie session still resolves and enforces CSRF.
    let mut req_cookie_only = HttpRequest::new("POST", "/issues", "", b"title=no_csrf".to_vec());
    req_cookie_only.cookie = Some("arks_session=tok_cookie_valid".into());
    assert_eq!(
        resolve_actor(&store, &req_cookie_only),
        Some(("admin".into(), "admin".into()))
    );
    assert_eq!(
        enforce_write_rbac(&store, &req_cookie_only)
            .unwrap_err()
            .status,
        403
    );
}

#[test]
fn server_leases_api_reads_and_deletes_both_canonical_and_legacy_v1_leases() {
    let dir = tempfile::tempdir().unwrap();
    let bare = super::super::init_bare_repo(dir.path(), "leases-demo", "Demo").unwrap();
    let repo = Repository::open(&bare).unwrap();
    let ctx = super::super::RepoContext {
        name: "leases-demo".into(),
        description: String::new(),
        default_branch: "main".into(),
        clone_url: "http://127.0.0.1/".into(),
        branches: Vec::new(),
        tags: Vec::new(),
        has_lfs: false,
        mount: crate::web::core::ctx::MountPrefix::root(),
        session: None,
        csrf_override: None,
        htmx: crate::web::core::ctx::HtmxInfo::default(),
        store: None,
    };

    let canon_dir = super::super::store::server_leases_dir(repo.common_dir());
    let legacy_dir = super::super::store::legacy_server_leases_dir(repo.common_dir());
    fs::create_dir_all(&canon_dir).unwrap();
    fs::create_dir_all(&legacy_dir).unwrap();
    fs::write(canon_dir.join("canonical.lease"), b"canon").unwrap();
    fs::write(legacy_dir.join("legacy.lease"), b"old").unwrap();
    // Shared name present in both dirs must not be duplicated in listing.
    fs::write(canon_dir.join("shared.lease"), b"new-body").unwrap();
    fs::write(legacy_dir.join("shared.lease"), b"old-body").unwrap();

    let list_req = HttpRequest::new("GET", "/api/v1/leases", "", Vec::new());
    let list_resp = handle_unified_api(&repo, &ctx, &list_req).unwrap();
    assert_eq!(list_resp.status, 200);
    let list: Vec<serde_json::Value> = serde_json::from_slice(&list_resp.body).unwrap();
    let mut names: Vec<String> = list
        .iter()
        .filter_map(|v| v.get("name").and_then(|s| s.as_str()).map(String::from))
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "canonical.lease".to_string(),
            "legacy.lease".to_string(),
            "shared.lease".to_string(),
        ]
    );

    // DELETE removes legacy lease cleanly.
    let del_legacy = HttpRequest::new("DELETE", "/api/v1/leases/legacy.lease", "", Vec::new());
    assert_eq!(
        handle_unified_api(&repo, &ctx, &del_legacy).unwrap().status,
        200
    );
    assert!(!legacy_dir.join("legacy.lease").exists());

    // DELETE removes canonical lease cleanly.
    let del_canon = HttpRequest::new("DELETE", "/api/v1/leases/canonical.lease", "", Vec::new());
    assert_eq!(
        handle_unified_api(&repo, &ctx, &del_canon).unwrap().status,
        200
    );
    assert!(!canon_dir.join("canonical.lease").exists());
}

#[test]
fn every_serve_route_in_api_routes_returns_non_404_and_unknown_returns_json_404() {
    let dir = tempfile::TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("objects")).unwrap();
    fs::create_dir_all(dir.path().join("refs/heads")).unwrap();
    fs::write(dir.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(dir.path().join("arks-leases")).unwrap();
    fs::write(dir.path().join("arks-leases/demo"), b"{}").unwrap();
    ForgeStore::update(dir.path(), |s| {
        s.create_issue(
            "Seed".into(),
            "body".into(),
            "alice".into(),
            Vec::new(),
            None,
        );
    })
    .unwrap();

    let repo = Repository::open(dir.path()).unwrap();
    let req_ctx = HttpRequest::new("GET", "/api/v1", "", Vec::new());
    let shared = ForgeStore::load_shared(repo.common_dir());
    let ctx = RepoContext::from_request(
        &repo,
        &req_ctx,
        crate::web::core::ctx::MountPrefix::root(),
        shared,
        None,
    );

    for route in crate::web::api::API_ROUTES {
        if route.surface != crate::web::api::ApiSurface::Serve
            || route.line != crate::web::api::ReleaseLine::Both
            || route.pattern.starts_with("/info/lfs")
        {
            continue;
        }
        let path = route
            .pattern
            .replace("{owner}", "acme")
            .replace("{repo}", "demo")
            .replace("{number}", "1")
            .replace("{name}", "demo");
        let body = if matches!(route.method, "POST" | "PATCH") {
            b"{\"title\":\"T\",\"body\":\"B\",\"head\":\"feat\",\"base\":\"main\",\"tag_name\":\"v1\"}".to_vec()
        } else {
            Vec::new()
        };
        let req = HttpRequest::new(route.method, &path, "", body)
            .with_header("Content-Type", "application/json");
        let resp = handle_unified_api(&repo, &ctx, &req)
            .unwrap_or_else(|| panic!("serve route {} {} returned None", route.method, path));
        assert_ne!(
            resp.status, 404,
            "documented serve route {} {} returned 404",
            route.method, path
        );
    }

    // Runtime /api/v1/openapi.json matches generated spec byte-for-byte.
    let oas_req = HttpRequest::new("GET", "/api/v1/openapi.json", "", Vec::new());
    let oas_resp = handle_unified_api(&repo, &ctx, &oas_req).unwrap();
    assert_eq!(oas_resp.status, 200);
    assert_eq!(
        String::from_utf8(oas_resp.body).unwrap(),
        crate::web::api::openapi_json_pretty(true)
    );

    // Unknown /api/v1/* and /repos/* return RFC 9457 application/problem+json 404 (never HTML).
    for unknown in ["/api/v1/does-not-exist", "/repos/acme/demo/does-not-exist"] {
        let req = HttpRequest::new("GET", unknown, "", Vec::new());
        let resp = handle_unified_api(&repo, &ctx, &req).expect("must return JSON 404");
        assert_eq!(resp.status, 404);
        assert_eq!(
            resp.content_type,
            crate::web::api::problem::PROBLEM_JSON_CONTENT_TYPE
        );
    }
}

#[test]
fn e3b1_pat_scopes_expiry_and_rfc6750_errors() {
    let mut store = ForgeStore::default();
    store.users.push(UserAccount {
        username: "alice".into(),
        password_hash: "x".into(),
        role: "admin".into(),
        ssh_keys: Vec::new(),
        created_at: 1,
        totp_secret_b32: None,
        recovery_codes: Vec::new(),
        external_ids: Vec::new(),
    });
    let now = now_unix();
    store.pats.push(PatRecord {
        id: 1,
        username: "alice".into(),
        name: "ro".into(),
        token_hash: sha256_hex(b"arks_pat_ro"),
        prefix: "arks_pat_ro".into(),
        created_at: now,
        scopes: vec!["repo:read".into()],
        expires_at: Some(now + 3600),
        last_used_at: None,
    });
    store.pats.push(PatRecord {
        id: 2,
        username: "alice".into(),
        name: "expired".into(),
        token_hash: sha256_hex(b"arks_pat_exp"),
        prefix: "arks_pat_exp".into(),
        created_at: now - 7200,
        scopes: vec!["repo:write".into()],
        expires_at: Some(now - 10),
        last_used_at: None,
    });

    let mut ro_req = HttpRequest::new("POST", "/api/v1/issues", "", Vec::new());
    ro_req.authorization = Some("Bearer arks_pat_ro".into());
    let err = enforce_write_rbac(&store, &ro_req).unwrap_err();
    assert_eq!(err.status, 403);
    assert!(
        err.www_authenticate
            .as_deref()
            .unwrap_or("")
            .contains("error=\"insufficient_scope\"")
    );

    let mut exp_req = HttpRequest::new("POST", "/api/v1/issues", "", Vec::new());
    exp_req.authorization = Some("Bearer arks_pat_exp".into());
    let err2 = enforce_write_rbac(&store, &exp_req).unwrap_err();
    assert_eq!(err2.status, 401);
    assert!(
        err2.www_authenticate
            .as_deref()
            .unwrap_or("")
            .contains("error=\"invalid_token\"")
    );
}

#[test]
fn e3b1_session_hardening_host_cookie_hashed_store_and_idle_expiry() {
    let mut https_req = HttpRequest::new("POST", "/login", "", Vec::new());
    https_req.forwarded_proto = Some("https".into());
    let hdr = session_cookie_header("tok123", &https_req, false);
    assert!(hdr.starts_with("__Host-arks_session=tok123;"));
    assert!(hdr.contains("; Secure"));

    let now = now_unix();
    let mut store = ForgeStore::default();
    store.users.push(UserAccount {
        username: "alice".into(),
        password_hash: "x".into(),
        role: "admin".into(),
        ssh_keys: Vec::new(),
        created_at: 1,
        totp_secret_b32: None,
        recovery_codes: Vec::new(),
        external_ids: Vec::new(),
    });
    store.sessions.push(SessionRecord {
        token: hash_session_token("raw_active"),
        username: "alice".into(),
        csrf_token: "csrf1".into(),
        expires_at: now + SESSION_ABS_SECS,
        last_seen_at: now - 60,
    });
    store.sessions.push(SessionRecord {
        token: hash_session_token("raw_idle"),
        username: "alice".into(),
        csrf_token: "csrf2".into(),
        expires_at: now + SESSION_ABS_SECS,
        last_seen_at: now - SESSION_IDLE_SECS - 10,
    });

    let mut active_req = HttpRequest::new("GET", "/", "", Vec::new());
    active_req.cookie = Some("__Host-arks_session=raw_active".into());
    assert_eq!(
        resolve_actor(&store, &active_req),
        Some(("alice".into(), "admin".into()))
    );

    let mut idle_req = HttpRequest::new("GET", "/", "", Vec::new());
    idle_req.cookie = Some("__Host-arks_session=raw_idle".into());
    assert_eq!(resolve_actor(&store, &idle_req), None);
}

#[test]
fn e3b1_ssh_key_parity_fingerprint_and_rfc8628_device_flow() {
    let ed = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey alice@example.invalid";
    assert!(validate_openssh_public_key(ed).is_ok());
    let fp = ssh_key_fingerprint(ed).unwrap();
    assert!(fp.starts_with("SHA256:"));
    // Non-ed25519 keys are rejected for exact parity with ssh_serve.
    assert!(validate_openssh_public_key("ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQTest").is_err());

    let dir = tempfile::TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("objects")).unwrap();
    fs::create_dir_all(dir.path().join("refs/heads")).unwrap();
    fs::write(dir.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let repo = Repository::open(dir.path()).unwrap();
    let ctx = RepoContext::from_request(
        &repo,
        &HttpRequest::new("POST", "/login/device/code", "", Vec::new()),
        crate::web::core::ctx::MountPrefix::root(),
        ForgeStore::load_shared(repo.common_dir()),
        None,
    );
    let dc_resp = handle_device_code(&repo, &ctx);
    assert_eq!(dc_resp.status, 200);
    let dc: serde_json::Value = serde_json::from_slice(&dc_resp.body).unwrap();
    let code = dc["device_code"].as_str().unwrap();
    let user_code = dc["user_code"].as_str().unwrap();
    assert_eq!(dc["interval"], 5);

    // First poll -> 400 authorization_pending; immediate second poll -> 400 slow_down.
    let poll_req = HttpRequest::new(
        "POST",
        "/login/oauth/access_token",
        "",
        format!("device_code={code}").into_bytes(),
    );
    let p1 = handle_device_token(&repo, &poll_req);
    assert_eq!(p1.status, 400);
    assert!(String::from_utf8_lossy(&p1.body).contains("authorization_pending"));
    let p2 = handle_device_token(&repo, &poll_req);
    assert_eq!(p2.status, 400);
    assert!(String::from_utf8_lossy(&p2.body).contains("slow_down"));

    // Deny -> 400 access_denied.
    let deny_req = HttpRequest::new(
        "POST",
        "/login/device",
        "",
        format!("user_code={user_code}&action=deny").into_bytes(),
    );
    let deny_resp = handle_device_approve(&repo, &ctx, &deny_req);
    assert_eq!(deny_resp.status, 200);
    let p3 = handle_device_token(&repo, &poll_req);
    assert_eq!(p3.status, 400);
    assert!(String::from_utf8_lossy(&p3.body).contains("access_denied"));
}
