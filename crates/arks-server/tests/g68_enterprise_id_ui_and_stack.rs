//! Wave 7B (G68) Integrated Live-HTTP E2E + Strict-CSP DAST Tests:
//! 1. SAML 2.0 SP config, metadata XML, AuthnRequest redirect, signed ACS + replay defense.
//! 2. W3C WebAuthn Passkeys (ES256 registration, login, anti-clone signCount rollback, delete).
//! 3. Hierarchical Organization & Team RBAC (3-level inheritance, cycle rejection, effective role).
//! 4. Pure-Rust ISO/IEC 18004 QR SVG rendered on `GET /settings/2fa`.
//! 5. Read-only RFC 8895 SSE live event stream (`GET /api/v1/events/stream`, `Last-Event-ID`).
//! 6. 1,050-commit Canvas DAG graph API (`limit=1200`) + fingerprinted `kinetic_graph.js` asset.
//! 7. 3-way Browser Conflict Resolver (`GET /conflicts`, `GET /api/v1/kinetic/conflicts`,
//!    `POST /api/v1/kinetic/conflicts/resolve`) + Strict-CSP DAST across `/graph`, `/conflicts`,
//!    and `/settings/2fa`.

#![forbid(unsafe_code)]

use arks_kinetic::conflict::{ConflictExpr, SameChangePolicy, merge_trees_algebraic};
use arks_kinetic::envelope::{ChangeUid, Visibility};
use arks_kinetic::journal::RefState;
use arks_kinetic::resolvers::ResolverRegistry;
use arks_kinetic::store::{KineticCommitSpec, KineticStore};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_server::web_ui::store::{ForgeStore, SessionRecord, UserAccount};
use arks_server::{ServeHttpOptions, spawn_loopback_with_opts, web_ui_page_handler_with_actions};
use arks_store::ObjectStore as _;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64U};
use flate2::read::DeflateDecoder;
use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1_760_000_000, |d| d.as_secs() as i64)
}

fn init_bare_repo(root: &Path) -> Repository {
    fs::create_dir_all(root.join("objects")).unwrap();
    fs::create_dir_all(root.join("refs/heads")).unwrap();
    fs::write(root.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(root.join("config"), b"[core]\n\tbare = true\n").unwrap();
    Repository::open(root).unwrap()
}

fn write_single_file_tree(repo: &mut Repository, name: &str, bytes: &[u8]) -> Oid {
    let fmt = repo.object_format();
    let blob = repo
        .store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Blob, bytes.to_vec()))
        .unwrap();
    let tree = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: name.into(),
        oid: blob,
    }])
    .unwrap()
    .encode()
    .unwrap();
    repo.store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Tree, tree))
        .unwrap()
}

fn test_sig(ts: i64) -> Signature {
    Signature {
        name: "g68-bot".into(),
        email: "g68-bot-local".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn http_req(
    addr: SocketAddr,
    method: &str,
    path_and_query: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut head = format!(
        "{method} {path_and_query} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    if !body.is_empty() {
        stream.write_all(body).unwrap();
    }
    stream.flush().unwrap();

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).unwrap();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let mut resp_headers = Vec::new();
    let mut content_len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if kl == "content-length" {
                content_len = val.parse::<usize>().ok();
            }
            resp_headers.push((kl, val));
        }
    }
    let mut resp_body = Vec::new();
    if method == "HEAD" {
        return (status, resp_headers, resp_body);
    }
    if let Some(len) = content_len {
        resp_body.resize(len, 0);
        reader.read_exact(&mut resp_body).unwrap();
    } else {
        reader.read_to_end(&mut resp_body).unwrap();
    }
    (status, resp_headers, resp_body)
}

fn header_val<'a>(hdrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    hdrs.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn pct_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    out
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn fmt_iso(ts: i64) -> String {
    let z = ts.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = (yoe as i64) + era * 400 + i64::from(m <= 2);
    let s = ts.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        (s % 3600) / 60,
        s % 60
    )
}

fn cbor_len_bytes(out: &mut Vec<u8>, major: u8, bytes: &[u8]) {
    let p = major << 5;
    if bytes.len() < 24 {
        out.push(p | (bytes.len() as u8));
    } else {
        out.extend_from_slice(&[p | 24, bytes.len() as u8]);
    }
    out.extend_from_slice(bytes);
}

fn assert_strict_csp_html(page_name: &str, hdrs: &[(String, String)], body: &[u8]) -> String {
    let csp = header_val(hdrs, "content-security-policy")
        .unwrap_or_else(|| panic!("{page_name}: missing Content-Security-Policy header"));
    assert!(
        csp.contains("default-src 'none'") || csp.contains("script-src 'self'"),
        "{page_name}: weak CSP `{csp}`"
    );
    assert!(
        !csp.contains("unsafe-inline"),
        "{page_name}: CSP must forbid unsafe-inline: `{csp}`"
    );
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(
        !html.contains("style=\""),
        "{page_name}: inline style attribute violates strict CSP"
    );
    for seg in html.split("<script").skip(1) {
        let end = seg.find('>').unwrap_or(seg.len());
        assert!(
            seg[..end].contains("src="),
            "{page_name}: inline <script> tag violates strict CSP"
        );
    }
    html
}

fn extract_asset_src(html: &str, prefix: &str) -> String {
    let idx = html
        .find(prefix)
        .unwrap_or_else(|| panic!("asset prefix `{prefix}` not found in HTML"));
    let rest = &html[idx..];
    let end = rest.find('"').unwrap();
    rest[..end].to_string()
}

#[test]
fn g68_wave7b_live_http_saml_webauthn_org_rbac_qr_sse_canvas_and_conflicts() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("enterprise-id.git");
    let mut repo = init_bare_repo(&repo_dir);

    // 1. Seed 1,050 commits on refs/heads/main to prove 1,000+ Canvas DAG rendering.
    let fmt = repo.object_format();
    let base_tree = write_single_file_tree(&mut repo, "README.md", b"# Wave 7B Scale DAG\n");
    let mut head_oid: Option<Oid> = None;
    for i in 0..1_050i64 {
        let sig = test_sig(1_760_000_000 + i);
        let c = Commit {
            tree: base_tree,
            parents: head_oid.into_iter().collect(),
            author: sig.clone(),
            committer: sig,
            message: format!("scale commit #{i}\n"),
            gpgsig: None,
        };
        let raw = RawObject::new(ObjectKind::Commit, c.encode().unwrap());
        head_oid = Some(repo.store_mut().put(fmt, &raw).unwrap());
    }
    let main_oid = head_oid.unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &main_oid, None)
        .unwrap();

    // 2. Seed an active 3-way Kinetic conflict on refs/heads/conflict-demo.
    let expr = ConflictExpr::three_way(
        Some(write_single_file_tree(
            &mut repo,
            "shared.txt",
            b"line1\nbase-v0\n",
        )),
        Some(write_single_file_tree(
            &mut repo,
            "shared.txt",
            b"line1\nours-v1\n",
        )),
        Some(write_single_file_tree(
            &mut repo,
            "shared.txt",
            b"line1\ntheirs-v2\n",
        )),
    );
    let reg = ResolverRegistry::default();
    let merged =
        merge_trees_algebraic(repo.store_mut(), fmt, &expr, SameChangePolicy::Accept, &reg)
            .unwrap();
    let ks = KineticStore::open(repo.common_dir()).unwrap();
    let change_uid = ChangeUid::generate();
    let cspec = KineticCommitSpec {
        tree_oid: merged.git_tree_oid,
        parents: vec![main_oid],
        author: test_sig(1_760_002_000),
        committer: test_sig(1_760_002_000),
        message: "conflicted branch\n".into(),
        change_uid,
        predecessors: Vec::new(),
        conflict_manifest: merged.conflict_manifest,
        provenance: None,
        visibility: Visibility::Draft,
        emit_change_id_trailer: true,
    };
    let (conflict_oid, _) = ks.create_kinetic_commit(&mut repo, cspec).unwrap();
    repo.refs_mut()
        .update("refs/heads/conflict-demo", &conflict_oid, None)
        .unwrap();
    let (jheads, mut view) = ks.journal().current_view().unwrap();
    view.record_change_commit(&change_uid.to_base32(), &conflict_oid.to_hex(), None);
    view.refs.insert(
        "refs/heads/conflict-demo".into(),
        RefState::Resolved(conflict_oid.to_hex()),
    );
    ks.journal()
        .commit_op(jheads, &view, "g68-bot", "default", vec![], "seed conflict")
        .unwrap();

    // 3. Seed admin ("alice") and reader ("dave") users & sessions in ForgeStore.
    let now = now_unix();
    let hash_sess = |raw: &str| -> String {
        let hex: String = Sha256::digest(raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("sha256:{hex}")
    };
    let (admin_tok, admin_csrf) = (
        "arks_sess_wave7b_admin_token_001".to_string(),
        "csrf_wave7b_admin_001".to_string(),
    );
    let (reader_tok, reader_csrf) = (
        "arks_sess_wave7b_reader_token_002".to_string(),
        "csrf_wave7b_reader_002".to_string(),
    );
    ForgeStore::update(repo.common_dir(), |s| {
        for (user, role, tok, csrf) in [
            ("alice", "admin", &admin_tok, &admin_csrf),
            ("dave", "reader", &reader_tok, &reader_csrf),
        ] {
            s.users.push(UserAccount {
                username: user.into(),
                password_hash: String::new(),
                role: role.into(),
                ssh_keys: vec![],
                created_at: now,
                totp_secret_b32: None,
                recovery_codes: vec![],
                external_ids: vec![],
            });
            s.sessions.push(SessionRecord {
                token: hash_sess(tok),
                username: user.into(),
                csrf_token: csrf.clone(),
                expires_at: now + 86_400,
                last_seen_at: now,
            });
        }
    })
    .unwrap();

    // 4. Spawn live loopback HTTP server.
    let opts = ServeHttpOptions {
        pages: Some(web_ui_page_handler_with_actions(&repo_dir, false)),
        ..ServeHttpOptions::default()
    };
    let (addr, stop, handle) = spawn_loopback_with_opts(repo_dir.clone(), opts).unwrap();
    let admin_cookie = format!("arks_session={admin_tok}");
    let reader_cookie = format!("arks_session={reader_tok}");
    let admin_hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-CSRF-Token", admin_csrf.as_str()),
        ("Content-Type", "application/json"),
    ];
    let reader_hdrs = [
        ("Cookie", reader_cookie.as_str()),
        ("X-CSRF-Token", reader_csrf.as_str()),
        ("Content-Type", "application/json"),
    ];

    let with_csrf = |mut v: Value, csrf: &str| -> Vec<u8> {
        if let Some(obj) = v.as_object_mut() {
            obj.insert("_csrf".into(), json!(csrf));
        }
        serde_json::to_vec(&v).unwrap()
    };

    // -------------------------------------------------------------------------
    // A. SAML 2.0 SP Config, Metadata, Login Redirect, Signed ACS & Replay 401
    // -------------------------------------------------------------------------
    let rng = SystemRandom::new();
    let p8_saml = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let kp_saml =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, p8_saml.as_ref(), &rng).unwrap();
    let mut spki = vec![
        0x30u8, 89, 48, 19, 6, 7, 42, 134, 72, 206, 61, 2, 1, 6, 8, 42, 134, 72, 206, 61, 3, 1, 7,
        3, 66, 0,
    ];
    spki.extend_from_slice(kp_saml.public_key().as_ref());
    let saml_cfg = json!({
        "entity_id": "urn:arks:sp:live",
        "acs_url": format!("http://{addr}/auth/saml/acs"),
        "idp_sso_url": "https://idp.local/sso",
        "idp_entity_id": "urn:idp:live",
        "idp_spki_der_b64": B64.encode(&spki),
        "allow_jit_provisioning": true,
    });
    // Reader cannot configure SAML (403); SSRF URL rejected (400); admin succeeds (200).
    let (st_unauth, _, _) = http_req(
        addr,
        "POST",
        "/api/v1/auth/saml/config",
        &reader_hdrs,
        &with_csrf(saml_cfg.clone(), &reader_csrf),
    );
    assert_eq!(st_unauth, 403);
    let mut ssrf_cfg = saml_cfg.clone();
    ssrf_cfg["idp_sso_url"] = json!("https://169.254.169.254/latest");
    let (st_ssrf, _, _) = http_req(
        addr,
        "POST",
        "/api/v1/auth/saml/config",
        &admin_hdrs,
        &with_csrf(ssrf_cfg, &admin_csrf),
    );
    assert_eq!(st_ssrf, 400);
    let (st_cfg, _, _) = http_req(
        addr,
        "POST",
        "/api/v1/auth/saml/config",
        &admin_hdrs,
        &with_csrf(saml_cfg.clone(), &admin_csrf),
    );
    assert_eq!(st_cfg, 200);

    let (st_meta, _, meta_body) = http_req(addr, "GET", "/auth/saml/metadata", &[], b"");
    assert_eq!(st_meta, 200);
    assert!(String::from_utf8_lossy(&meta_body).contains("md:EntityDescriptor"));

    let (st_login, login_hdrs, _) = http_req(addr, "GET", "/auth/saml/login", &[], b"");
    assert_eq!(st_login, 302);
    let loc = header_val(&login_hdrs, "location").unwrap();
    let encoded_req = loc.split("SAMLRequest=").nth(1).unwrap();
    let b64_req = String::from_utf8(pct_decode(encoded_req)).unwrap();
    let deflated = B64.decode(b64_req.as_bytes()).unwrap();
    let mut authn_xml = String::new();
    DeflateDecoder::new(&deflated[..])
        .read_to_string(&mut authn_xml)
        .unwrap();
    let req_id_start = authn_xml.find("ID=\"").unwrap() + 4;
    let req_id_end = req_id_start + authn_xml[req_id_start..].find('"').unwrap();
    let req_id = &authn_xml[req_id_start..req_id_end];

    let (nb, na) = (fmt_iso(now - 30), fmt_iso(now + 300));
    let ns = "urn:oasis:names:tc:SAML:2.0";
    let ds = "http://www.w3.org/2000/09/xmldsig#";
    let h = format!(
        "<saml:Assertion xmlns:saml=\"{ns}:assertion\" ID=\"_live1\"><saml:Issuer>urn:idp:live</saml:Issuer>"
    );
    let t = format!(
        "<saml:Subject><saml:NameID>urn:arks:user:sso_bob</saml:NameID><saml:SubjectConfirmation><saml:SubjectConfirmationData InResponseTo=\"{req_id}\"/></saml:SubjectConfirmation></saml:Subject><saml:Conditions NotBefore=\"{nb}\" NotOnOrAfter=\"{na}\"><saml:AudienceRestriction><saml:Audience>urn:arks:sp:live</saml:Audience></saml:AudienceRestriction></saml:Conditions><saml:AttributeStatement><saml:Attribute Name=\"groups\"><saml:AttributeValue>platform</saml:AttributeValue></saml:Attribute></saml:AttributeStatement></saml:Assertion>"
    );
    let dig = B64.encode(Sha256::digest(format!("{h}{t}").as_bytes()));
    let si = format!(
        "<ds:SignedInfo xmlns:ds=\"{ds}\"><ds:SignatureMethod Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256\"/><ds:Reference URI=\"#_live1\"><ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/><ds:DigestValue>{dig}</ds:DigestValue></ds:Reference></ds:SignedInfo>"
    );
    let sig_b64 = B64.encode(kp_saml.sign(&rng, si.as_bytes()).unwrap().as_ref());
    let saml_resp_xml = format!(
        "<samlp:Response xmlns:samlp=\"{ns}:protocol\" InResponseTo=\"{req_id}\">{h}<ds:Signature xmlns:ds=\"{ds}\">{si}<ds:SignatureValue>{sig_b64}</ds:SignatureValue></ds:Signature>{t}</samlp:Response>"
    );
    let acs_form = format!(
        "SAMLResponse={}",
        pct_encode(&B64.encode(saml_resp_xml.as_bytes()))
    );
    let acs_no_cookie_hdrs = [
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("Accept", "application/json"),
    ];
    // Missing arks_saml_req cookie (Login CSRF) MUST fail closed (401).
    let (st_no_ck, _, _) = http_req(
        addr,
        "POST",
        "/auth/saml/acs",
        &acs_no_cookie_hdrs,
        acs_form.as_bytes(),
    );
    assert_eq!(st_no_ck, 401);
    let saml_cookie_pair = header_val(&login_hdrs, "set-cookie")
        .expect("GET /auth/saml/login must emit arks_saml_req cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let acs_hdrs = [
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("Accept", "application/json"),
        ("Cookie", saml_cookie_pair.as_str()),
    ];
    let (st_acs, acs_rh, acs_body) = http_req(
        addr,
        "POST",
        "/auth/saml/acs",
        &acs_hdrs,
        acs_form.as_bytes(),
    );
    assert_eq!(st_acs, 200);
    assert!(header_val(&acs_rh, "set-cookie").is_some());
    let acs_json: Value = serde_json::from_slice(&acs_body).unwrap();
    assert_eq!(acs_json["username"], "sso_bob");
    // Replay of same signed assertion MUST fail closed (401).
    let (st_replay, _, _) = http_req(
        addr,
        "POST",
        "/auth/saml/acs",
        &acs_hdrs,
        acs_form.as_bytes(),
    );
    assert_eq!(st_replay, 401);

    // -------------------------------------------------------------------------
    // B. W3C WebAuthn ES256 Register, Login, SignCount Anti-Clone, List, Delete
    // -------------------------------------------------------------------------
    let (st_rb, _, rb_body) = http_req(
        addr,
        "POST",
        "/api/v1/auth/webauthn/register/begin",
        &admin_hdrs,
        &with_csrf(json!({}), &admin_csrf),
    );
    assert_eq!(st_rb, 200);
    let rb_json: Value = serde_json::from_slice(&rb_body).unwrap();
    let reg_chal = rb_json["challenge"].as_str().unwrap();
    let rp_id = rb_json["rp"]["id"].as_str().unwrap();
    let origin = rb_json["origin"].as_str().unwrap();

    let p8_wa = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let kp_wa =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, p8_wa.as_ref(), &rng).unwrap();
    let pk_wa = kp_wa.public_key().as_ref();
    let mut cose = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21];
    cbor_len_bytes(&mut cose, 2, &pk_wa[1..33]);
    cose.push(0x22);
    cbor_len_bytes(&mut cose, 2, &pk_wa[33..65]);
    let raw_cid = b"live-passkey-1";
    let cid_b64 = B64U.encode(raw_cid);
    let mut ad = Sha256::digest(rp_id.as_bytes()).to_vec();
    ad.push(0x41); // UP | AT
    ad.extend_from_slice(&1u32.to_be_bytes());
    ad.extend_from_slice(&[0x22u8; 16]);
    ad.extend_from_slice(&(raw_cid.len() as u16).to_be_bytes());
    ad.extend_from_slice(raw_cid);
    ad.extend_from_slice(&cose);
    let mut att = vec![0xa2];
    for (m, b) in [
        (3u8, b"fmt".as_slice()),
        (3, b"none"),
        (3, b"authData"),
        (2, ad.as_slice()),
    ] {
        cbor_len_bytes(&mut att, m, b);
    }
    let cdj_reg =
        json!({"type": "webauthn.create", "challenge": reg_chal, "origin": origin}).to_string();
    let reg_finish_body = json!({
        "label": "yubi-live",
        "clientDataJSON": B64U.encode(cdj_reg.as_bytes()),
        "attestationObject": B64U.encode(&att),
    });
    let (st_rf, _, _) = http_req(
        addr,
        "POST",
        "/api/v1/auth/webauthn/register/finish",
        &admin_hdrs,
        &with_csrf(reg_finish_body, &admin_csrf),
    );
    assert_eq!(st_rf, 201);

    let do_wa_login = |sign_count: u32| -> (u16, Vec<(String, String)>) {
        let (st_lb, _, lb_body) = http_req(
            addr,
            "POST",
            "/api/v1/auth/webauthn/login/begin",
            &[("Content-Type", "application/json")],
            br#"{"username":"alice"}"#,
        );
        assert_eq!(st_lb, 200);
        let lb_j: Value = serde_json::from_slice(&lb_body).unwrap();
        let ch = lb_j["challenge"].as_str().unwrap();
        let cdj = json!({"type": "webauthn.get", "challenge": ch, "origin": origin}).to_string();
        let mut lad = Sha256::digest(rp_id.as_bytes()).to_vec();
        lad.push(0x01); // UP
        lad.extend_from_slice(&sign_count.to_be_bytes());
        let mut msg = lad.clone();
        msg.extend_from_slice(&Sha256::digest(cdj.as_bytes()));
        let sig = kp_wa.sign(&rng, &msg).unwrap();
        let body = json!({
            "credentialId": cid_b64,
            "clientDataJSON": B64U.encode(cdj.as_bytes()),
            "authenticatorData": B64U.encode(&lad),
            "signature": B64U.encode(sig.as_ref()),
        });
        let (st, hdrs, _) = http_req(
            addr,
            "POST",
            "/api/v1/auth/webauthn/login/finish",
            &[("Content-Type", "application/json")],
            &serde_json::to_vec(&body).unwrap(),
        );
        (st, hdrs)
    };
    let (st_l1, l1_hdrs) = do_wa_login(2);
    assert_eq!(st_l1, 200);
    assert!(header_val(&l1_hdrs, "set-cookie").is_some());
    // SignCount rollback (1 <= 2) MUST fail closed (401 anti-clone defense).
    let (st_clone, _) = do_wa_login(1);
    assert_eq!(st_clone, 401);

    let (st_lc, _, lc_body) = http_req(
        addr,
        "GET",
        "/api/v1/auth/webauthn/credentials",
        &[("Cookie", admin_cookie.as_str())],
        b"",
    );
    assert_eq!(st_lc, 200);
    let lc_j: Value = serde_json::from_slice(&lc_body).unwrap();
    assert_eq!(lc_j["credentials"].as_array().unwrap().len(), 1);
    let (st_dc, _, _) = http_req(
        addr,
        "DELETE",
        &format!("/api/v1/auth/webauthn/credentials/{cid_b64}"),
        &admin_hdrs,
        &with_csrf(json!({}), &admin_csrf),
    );
    assert_eq!(st_dc, 200);

    // -------------------------------------------------------------------------
    // C. Hierarchical Org & Team RBAC (3-level inheritance + cycle defense)
    // -------------------------------------------------------------------------
    let post_org = |path: &str, payload: Value| -> u16 {
        http_req(
            addr,
            "POST",
            path,
            &admin_hdrs,
            &with_csrf(payload, &admin_csrf),
        )
        .0
    };
    assert_eq!(post_org("/api/v1/orgs", json!({"slug": "acme"})), 201);
    assert_eq!(
        post_org(
            "/api/v1/orgs/acme/members",
            json!({"username": "boss", "role": "owner"})
        ),
        200
    );
    assert_eq!(
        post_org("/api/v1/orgs/acme/teams", json!({"slug": "eng"})),
        201
    );
    assert_eq!(
        post_org(
            "/api/v1/orgs/acme/teams",
            json!({"slug": "platform", "parent_team_slug": "eng"})
        ),
        201
    );
    assert_eq!(
        post_org(
            "/api/v1/orgs/acme/teams",
            json!({"slug": "storage", "parent_team_slug": "platform"})
        ),
        201
    );
    // Cycle rejection (eng -> storage -> platform -> eng)
    assert_eq!(
        post_org(
            "/api/v1/orgs/acme/teams",
            json!({"slug": "eng", "parent_team_slug": "storage"})
        ),
        400
    );
    assert_eq!(
        post_org(
            "/api/v1/orgs/acme/teams/eng/repos",
            json!({"repo": "core", "permission": "read"})
        ),
        200
    );
    assert_eq!(
        post_org(
            "/api/v1/orgs/acme/teams/platform/repos",
            json!({"repo": "core", "permission": "maintain"})
        ),
        200
    );
    assert_eq!(
        post_org(
            "/api/v1/orgs/acme/teams/storage/members",
            json!({"username": "dave"})
        ),
        200
    );
    // Anonymous GET /api/v1/orgs* must fail closed (401) when users exist.
    let (st_anon_org, _, _) = http_req(
        addr,
        "GET",
        "/api/v1/orgs/acme/effective-role?user=dave&repo=core",
        &[],
        b"",
    );
    assert_eq!(st_anon_org, 401);

    let (st_eff, _, eff_body) = http_req(
        addr,
        "GET",
        "/api/v1/orgs/acme/effective-role?user=dave&repo=core",
        &[("Cookie", admin_cookie.as_str())],
        b"",
    );
    assert_eq!(st_eff, 200);
    let eff_j: Value = serde_json::from_slice(&eff_body).unwrap();
    assert_eq!(eff_j["role"], "maintain");

    let (st_boss, _, boss_body) = http_req(
        addr,
        "GET",
        "/api/v1/orgs/acme/effective-role?user=boss&repo=core",
        &[("Cookie", admin_cookie.as_str())],
        b"",
    );
    assert_eq!(st_boss, 200);
    let boss_j: Value = serde_json::from_slice(&boss_body).unwrap();
    assert_eq!(boss_j["role"], "admin");

    // -------------------------------------------------------------------------
    // D. True ISO/IEC 18004 QR SVG on GET /settings/2fa + Strict-CSP DAST
    // -------------------------------------------------------------------------
    let (st_2fa, h_2fa, body_2fa) = http_req(
        addr,
        "GET",
        "/settings/2fa",
        &[("Cookie", admin_cookie.as_str())],
        b"",
    );
    assert_eq!(st_2fa, 200);
    let html_2fa = assert_strict_csp_html("/settings/2fa", &h_2fa, &body_2fa);
    assert!(
        html_2fa.contains("<svg") && html_2fa.contains("<path") && html_2fa.contains("viewBox="),
        "2FA page must render true ISO/IEC 18004 QR SVG"
    );

    // -------------------------------------------------------------------------
    // E. Live RFC 8895 SSE Stream (`GET /api/v1/events/stream`, `Last-Event-ID`)
    // -------------------------------------------------------------------------
    // Anonymous / non-admin cannot read `topic=audit` (401/403) and default stream omits audit.
    let (st_sse_anon_audit, _, _) =
        http_req(addr, "GET", "/api/v1/events/stream?topic=audit", &[], b"");
    assert!(matches!(st_sse_anon_audit, 401 | 403));
    let (st_sse_anon_all, _, body_sse_anon_all) =
        http_req(addr, "GET", "/api/v1/events/stream", &[], b"");
    assert_eq!(st_sse_anon_all, 200);
    assert!(!String::from_utf8_lossy(&body_sse_anon_all).contains("event: audit"));

    let (st_sse, h_sse, body_sse) = http_req(
        addr,
        "GET",
        "/api/v1/events/stream",
        &[("Cookie", admin_cookie.as_str())],
        b"",
    );
    assert_eq!(st_sse, 200);
    assert!(
        header_val(&h_sse, "content-type")
            .unwrap_or("")
            .starts_with("text/event-stream")
    );
    let sse_text = String::from_utf8(body_sse).unwrap();
    assert!(sse_text.contains("retry: 3000"));
    assert!(sse_text.contains("id: 1\nevent: audit\ndata: {"));
    assert!(sse_text.contains(": heartbeat"));

    let (st_sse2, _, body_sse2) = http_req(
        addr,
        "GET",
        "/api/v1/events/stream",
        &[("Cookie", admin_cookie.as_str()), ("Last-Event-ID", "1")],
        b"",
    );
    assert_eq!(st_sse2, 200);
    let sse2_text = String::from_utf8(body_sse2).unwrap();
    assert!(!sse2_text.contains("id: 1\n"));
    assert!(sse2_text.contains("id: 2\n"));

    // -------------------------------------------------------------------------
    // F. 1,050-Commit Canvas DAG Graph API & Fingerprinted kinetic_graph.js
    // -------------------------------------------------------------------------
    let (st_gapi, _, gapi_body) =
        http_req(addr, "GET", "/api/v1/kinetic/graph?limit=1200", &[], b"");
    assert_eq!(st_gapi, 200);
    let gapi_j: Value = serde_json::from_slice(&gapi_body).unwrap();
    let node_count = gapi_j["nodes"].as_array().unwrap().len();
    assert!(
        node_count >= 1_000,
        "expected >= 1,000 graph nodes for Canvas DAG scale proof, got {node_count}"
    );

    let (st_graph, h_graph, body_graph) = http_req(addr, "GET", "/graph", &[], b"");
    assert_eq!(st_graph, 200);
    let html_graph = assert_strict_csp_html("/graph", &h_graph, &body_graph);
    let graph_js_url = extract_asset_src(&html_graph, "/assets/kinetic_graph.js");
    let (st_gjs, h_gjs, body_gjs) = http_req(addr, "GET", &graph_js_url, &[], b"");
    assert_eq!(st_gjs, 200);
    assert!(
        header_val(&h_gjs, "content-type")
            .unwrap_or("")
            .contains("javascript")
    );
    let gjs_text = String::from_utf8(body_gjs).unwrap();
    assert!(
        gjs_text.contains("getContext(\"2d\")") && gjs_text.contains("devicePixelRatio"),
        "kinetic_graph.js must contain HiDPI HTML5 Canvas DAG renderer"
    );

    // -------------------------------------------------------------------------
    // G. 3-Way Browser Conflict Resolver + Strict-CSP DAST
    // -------------------------------------------------------------------------
    let (st_cp, h_cp, body_cp) = http_req(addr, "GET", "/conflicts", &[], b"");
    assert_eq!(st_cp, 200);
    let html_cp = assert_strict_csp_html("/conflicts", &h_cp, &body_cp);
    let conf_js_url = extract_asset_src(&html_cp, "/assets/conflict_resolver.");
    let (st_cjs, _, body_cjs) = http_req(addr, "GET", &conf_js_url, &[], b"");
    assert_eq!(st_cjs, 200);
    assert!(String::from_utf8_lossy(&body_cjs).contains("conflicts/resolve"));

    let (st_cl, _, body_cl) = http_req(addr, "GET", "/api/v1/kinetic/conflicts", &[], b"");
    assert_eq!(st_cl, 200);
    let cl_j: Value = serde_json::from_slice(&body_cl).unwrap();
    assert_eq!(cl_j["count"], 1);
    assert_eq!(cl_j["conflicts"][0]["path"], "shared.txt");
    assert_eq!(cl_j["conflicts"][0]["base"], "line1\nbase-v0\n");
    assert_eq!(cl_j["conflicts"][0]["ours"], "line1\nours-v1\n");
    assert_eq!(cl_j["conflicts"][0]["theirs"], "line1\ntheirs-v2\n");

    // Mismatched target_branch (`main` does not point to conflict_oid) MUST fail closed (409).
    let wrong_branch_req = json!({
        "commit_oid": conflict_oid.to_hex(),
        "path": "shared.txt",
        "strategy": "ours",
        "target_branch": "main",
    });
    let (st_cas_err, _, _) = http_req(
        addr,
        "POST",
        "/api/v1/kinetic/conflicts/resolve",
        &admin_hdrs,
        &with_csrf(wrong_branch_req, &admin_csrf),
    );
    assert_eq!(st_cas_err, 409);

    let resolve_req = json!({
        "commit_oid": conflict_oid.to_hex(),
        "path": "shared.txt",
        "strategy": "custom",
        "custom_content": "line1\nresolved-both\n",
        "target_branch": "conflict-demo",
    });
    let (st_res, _, body_res) = http_req(
        addr,
        "POST",
        "/api/v1/kinetic/conflicts/resolve",
        &admin_hdrs,
        &with_csrf(resolve_req, &admin_csrf),
    );
    assert_eq!(st_res, 200);
    let res_j: Value = serde_json::from_slice(&body_res).unwrap();
    assert_eq!(res_j["ok"], true);
    assert_eq!(res_j["remaining_conflicts"], 0);

    let (st_cl2, _, body_cl2) = http_req(addr, "GET", "/api/v1/kinetic/conflicts", &[], b"");
    assert_eq!(st_cl2, 200);
    let cl2_j: Value = serde_json::from_slice(&body_cl2).unwrap();
    assert_eq!(cl2_j["count"], 0);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}
