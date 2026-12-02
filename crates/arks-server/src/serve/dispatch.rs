use super::{
    GIT_RECEIVE_PACK_TOTAL, GIT_UPLOAD_PACK_TOTAL, HTTP_ACTIVE_CONNECTIONS, HTTP_REQUESTS_TOTAL,
    KEEP_ALIVE_IDLE_SECS, LFS_BYTES_TOTAL, SERVER_START, ServeHttpOptions,
    check_cross_origin_write, check_server_readiness, max_http_body_bytes, metrics_authorized,
};
use crate::error::ServerError;
use crate::http::{HttpRequest, HttpResponse, handle_smart_http_auth_opts};
use arks_repo::Repository;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Instant;

pub(super) struct ParsedRequest {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) query: String,
    pub(super) body: Vec<u8>,
    pub(super) content_encoding: String,
    pub(super) git_protocol: Option<String>,
    pub(super) authorization: Option<String>,
    pub(super) destination: Option<String>,
    pub(super) lock_token: Option<String>,
    pub(super) host: Option<String>,
    pub(super) cookie: Option<String>,
    pub(super) origin: Option<String>,
    pub(super) sec_fetch_site: Option<String>,
    pub(super) headers: Vec<(String, String)>,
    pub(super) is_head: bool,
}

pub(super) fn dispatch_parsed_request(
    parsed: ParsedRequest,
    peer_ip: std::net::IpAddr,
    is_tls: bool,
    max_body: usize,
    git_dir: &Path,
    opts: &ServeHttpOptions,
) -> (HttpResponse, bool) {
    let ParsedRequest {
        method,
        path,
        query,
        mut body,
        content_encoding,
        git_protocol,
        authorization,
        destination,
        lock_token,
        host,
        cookie,
        origin,
        sec_fetch_site,
        mut headers,
        is_head,
    } = parsed;

    if path == "/livez" {
        let resp = if method == "OPTIONS" {
            HttpResponse {
                status: 204,
                content_type: "text/plain; charset=utf-8".into(),
                body: Vec::new(),
                www_authenticate: None,
                extra_headers: vec![
                    ("Allow".into(), "GET, HEAD, OPTIONS".into()),
                    ("Cache-Control".into(), "no-store".into()),
                ],
            }
        } else {
            HttpResponse {
                status: 200,
                content_type: "application/json; charset=utf-8".into(),
                body: b"{\"status\":\"alive\"}\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![("Cache-Control".into(), "no-store".into())],
            }
        };
        return (resp, is_tls);
    }
    if path == "/healthz" || path == "/readyz" {
        let resp = if method == "OPTIONS" {
            HttpResponse {
                status: 204,
                content_type: "text/plain; charset=utf-8".into(),
                body: Vec::new(),
                www_authenticate: None,
                extra_headers: vec![
                    ("Allow".into(), "GET, HEAD, OPTIONS".into()),
                    ("Cache-Control".into(), "no-store".into()),
                ],
            }
        } else {
            match check_server_readiness(git_dir, opts) {
                Ok(()) => HttpResponse {
                    status: 200,
                    content_type: "application/json; charset=utf-8".into(),
                    body: b"{\"status\":\"ok\"}\n".to_vec(),
                    www_authenticate: None,
                    extra_headers: vec![("Cache-Control".into(), "no-store".into())],
                },
                Err(reason) => HttpResponse {
                    status: 503,
                    content_type: "application/json; charset=utf-8".into(),
                    body: format!("{{\"status\":\"not_ready\",\"reason\":\"{reason}\"}}\n")
                        .into_bytes(),
                    www_authenticate: None,
                    extra_headers: vec![("Cache-Control".into(), "no-store".into())],
                },
            }
        };
        return (resp, is_tls);
    }
    if path == "/metrics" {
        let resp = if !metrics_authorized(peer_ip, authorization.as_deref(), opts) {
            HttpResponse {
                status: 404,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"not found\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![("Cache-Control".into(), "no-store".into())],
            }
        } else if method == "OPTIONS" {
            HttpResponse {
                status: 204,
                content_type: "text/plain; charset=utf-8".into(),
                body: Vec::new(),
                www_authenticate: None,
                extra_headers: vec![
                    ("Allow".into(), "GET, HEAD, OPTIONS".into()),
                    ("Cache-Control".into(), "no-store".into()),
                ],
            }
        } else {
            let total = HTTP_REQUESTS_TOTAL.load(Ordering::Relaxed);
            let active = HTTP_ACTIVE_CONNECTIONS.load(Ordering::Relaxed);
            let upload = GIT_UPLOAD_PACK_TOTAL.load(Ordering::Relaxed);
            let receive = GIT_RECEIVE_PACK_TOTAL.load(Ordering::Relaxed);
            let lfs_bytes = LFS_BYTES_TOTAL.load(Ordering::Relaxed);
            let uptime = SERVER_START.get_or_init(Instant::now).elapsed().as_secs();
            let ver = env!("CARGO_PKG_VERSION");
            let metrics = format!(
                "# HELP arks_http_requests_total Total HTTP requests handled by arks serve.\n\
                 # TYPE arks_http_requests_total counter\n\
                 arks_http_requests_total {total}\n\
                 # HELP arks_http_active_connections Currently active HTTP worker connections.\n\
                 # TYPE arks_http_active_connections gauge\n\
                 arks_http_active_connections {active}\n\
                 # HELP arks_uptime_seconds Server process uptime in seconds.\n\
                 # TYPE arks_uptime_seconds gauge\n\
                 arks_uptime_seconds {uptime}\n\
                 # HELP arks_git_upload_pack_total Total Git upload-pack RPC requests.\n\
                 # TYPE arks_git_upload_pack_total counter\n\
                 arks_git_upload_pack_total {upload}\n\
                 # HELP arks_git_receive_pack_total Total Git receive-pack RPC requests.\n\
                 # TYPE arks_git_receive_pack_total counter\n\
                 arks_git_receive_pack_total {receive}\n\
                 # HELP arks_lfs_bytes_total Total Git LFS bytes transferred.\n\
                 # TYPE arks_lfs_bytes_total counter\n\
                 arks_lfs_bytes_total {lfs_bytes}\n\
                 # HELP arks_build_info Build version information.\n\
                 # TYPE arks_build_info gauge\n\
                 arks_build_info{{version=\"{ver}\"}} 1\n"
            );
            HttpResponse {
                status: 200,
                content_type: "text/plain; version=0.0.4; charset=utf-8".into(),
                body: metrics.into_bytes(),
                www_authenticate: None,
                extra_headers: vec![("Cache-Control".into(), "no-store".into())],
            }
        };
        return (resp, is_tls);
    }

    // Stock git/curl may gzip the upload-pack / receive-pack POST once the prior
    // advertisement is large (observed ~32+ refs). Accept Content-Encoding: gzip
    // and gzip magic even if the header is omitted — except for raw binary LFS PUTs!
    let is_lfs = crate::lfs::is_lfs_path(&path);
    let gzip_magic = !is_lfs && body.len() >= 2 && body[0] == 0x1f && body[1] == 0x8b;
    if content_encoding.contains("gzip") || gzip_magic {
        use flate2::read::GzDecoder;
        use std::io::Read as _;
        let decoder = GzDecoder::new(body.as_slice());
        let mut decoded = Vec::new();
        if let Err(e) = decoder
            .take((max_body as u64).saturating_add(1))
            .read_to_end(&mut decoded)
        {
            return (
                HttpResponse {
                    status: 400,
                    content_type: "text/plain; charset=utf-8".into(),
                    body: format!("Bad Request: invalid gzip body: {e}\n").into_bytes(),
                    www_authenticate: None,
                    extra_headers: Vec::new(),
                },
                is_tls,
            );
        }
        if decoded.len() > max_body {
            return (
                HttpResponse {
                    status: 413,
                    content_type: "text/plain; charset=utf-8".into(),
                    body: format!(
                        "Payload Too Large (decompressed exceeds max {max_body} bytes)\n"
                    )
                    .into_bytes(),
                    www_authenticate: None,
                    extra_headers: Vec::new(),
                },
                is_tls,
            );
        }
        body = decoded;
    }

    let proxy_cfg = opts
        .trusted_proxies
        .clone()
        .unwrap_or_else(crate::proxy::TrustedProxyConfig::from_env);
    // Strip any client-supplied internal header before injecting resolved client IP.
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case("x-arks-client-ip"));
    let resolved = crate::proxy::resolve_client(peer_ip, &headers, &proxy_cfg);
    headers.push(("x-arks-client-ip".into(), resolved.ip.to_string()));
    let effective_host = resolved.host.or(host);
    let effective_proto = resolved
        .proto
        .or_else(|| if is_tls { Some("https".into()) } else { None });

    let mut req = HttpRequest {
        method,
        path: path.clone(),
        query,
        body,
        git_protocol,
        authorization,
        destination,
        lock_token,
        host: effective_host,
        cookie,
        origin,
        forwarded_proto: effective_proto,
        sec_fetch_site,
        headers,
    };

    if req.path.contains("/git-upload-pack") {
        GIT_UPLOAD_PACK_TOTAL.fetch_add(1, Ordering::Relaxed);
    } else if req.path.contains("/git-receive-pack") {
        GIT_RECEIVE_PACK_TOTAL.fetch_add(1, Ordering::Relaxed);
    } else if is_lfs {
        LFS_BYTES_TOTAL.fetch_add(req.body.len() as u64, Ordering::Relaxed);
    }

    let resp = if let Some(gh) = &opts.github_app_webhook {
        if req.path == gh.config.webhook_path {
            crate::github_app_webhook::handle_github_app_webhook(
                gh,
                &req.method,
                &req.headers,
                &req.body,
            )
        } else {
            dispatch_authenticated_request(&mut req, is_lfs, is_tls, git_dir, opts)
        }
    } else {
        dispatch_authenticated_request(&mut req, is_lfs, is_tls, git_dir, opts)
    };

    let mut resp = resp;
    let trace = crate::ops::RequestTrace::from_request(&req);
    trace.attach_headers(&mut resp);
    if !is_head {
        maybe_gzip_response(&mut resp, &req);
    }
    crate::ops::maybe_emit_json_access_log(&trace, &req, resp.status, 0);
    let is_https = req.is_https();
    (resp, is_https)
}

fn dispatch_authenticated_request(
    req: &mut HttpRequest,
    is_lfs: bool,
    is_tls: bool,
    git_dir: &Path,
    opts: &ServeHttpOptions,
) -> HttpResponse {
    if let Some(cfg) = &opts.basic_auth {
        if !cfg.check_authorization(req.authorization.as_deref()) {
            return HttpResponse {
                status: 401,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"unauthorized\n".to_vec(),
                www_authenticate: Some(cfg.challenge_header()),
                extra_headers: Vec::new(),
            };
        }
    }
    if let Some(forbidden) = check_cross_origin_write(opts, req) {
        return forbidden;
    }
    if opts.multi_repo_root {
        return match opts.pages.as_ref().and_then(|p| p(req)) {
            Some(r) => r,
            None => HttpResponse {
                status: 404,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"repository or path not found\n".to_vec(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            },
        };
    }

    let mut repo = match Repository::open(git_dir) {
        Ok(r) => r,
        Err(e) => {
            return HttpResponse {
                status: 500,
                content_type: "text/plain".into(),
                body: e.to_string().into_bytes(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            };
        }
    };
    // dumb_only: strip service= so discovery uses dumb info/refs (smart clients fall back).
    if opts.dumb_only && (req.path.ends_with("info/refs") || req.path.ends_with("/info/refs")) {
        req.query = String::new();
    }
    let is_git_rpc = req.path.contains("/git-upload-pack")
        || req.path.contains("/git-receive-pack")
        || req.path.contains("/info/refs");
    let page = match &opts.pages {
        Some(pages)
            if matches!(
                req.method.as_str(),
                "GET" | "HEAD" | "OPTIONS" | "POST" | "PATCH" | "DELETE"
            ) && !is_lfs
                && !is_git_rpc =>
        {
            pages(req)
        }
        _ => None,
    };
    let scheme = if req.is_https() || is_tls {
        "https"
    } else {
        "http"
    };
    let is_dav_write =
        crate::dav::is_dav_method(&req.method) && !req.method.eq_ignore_ascii_case("PROPFIND");
    let is_git_write = req.path.contains("/git-receive-pack")
        || (req.path.contains("/info/refs") && req.query.contains("git-receive-pack"))
        || (req.path.contains("/info/lfs/") && req.method.eq_ignore_ascii_case("PUT"))
        || (req.path.contains("/info/lfs/locks") && req.method.eq_ignore_ascii_case("POST"))
        || is_dav_write;
    let auth_denied = if page.is_none() && opts.basic_auth.is_none() {
        crate::web_ui::check_git_http_auth(git_dir, req, is_git_write).err()
    } else {
        None
    };
    let lfs_lock_resp = if page.is_none()
        && auth_denied.is_none()
        && !opts.disable_lfs
        && req.path.contains("/info/lfs/locks")
    {
        let store = crate::web_ui::store::ForgeStore::load_shared(git_dir);
        let actor = crate::web_ui::auth_api::resolve_actor(&store, req);
        let actor_ref = actor.as_ref().map(|(u, r)| (u.as_str(), r.as_str()));
        crate::lfs_locks::handle_lfs_locks(git_dir, req, actor_ref)
    } else {
        None
    };
    match page
        .or(auth_denied)
        .or(lfs_lock_resp)
        .map(Ok)
        .unwrap_or_else(|| {
            handle_smart_http_auth_opts(
                &mut repo,
                req,
                opts.basic_auth.as_ref(),
                !opts.disable_lfs,
                scheme,
            )
        }) {
        Ok(r) => r,
        Err(e) => {
            // Fail closed with an HTTP error body (never silent empty close).
            // Never log raw request body bytes or hex dumps (`SEC-12`).
            let msg = e.to_string();
            eprintln!(
                "arks serve-http error path={} body_len={} : {msg}",
                req.path,
                req.body.len()
            );
            HttpResponse {
                status: 500,
                content_type: "text/plain".into(),
                body: msg.into_bytes(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            }
        }
    }
}

pub(super) fn serve_h2_stream<S: Read + Write>(
    stream: S,
    peer_ip: std::net::IpAddr,
    is_tls: bool,
    git_dir: &Path,
    opts: &ServeHttpOptions,
) -> Result<(), ServerError> {
    let max_body = max_http_body_bytes();
    arks_net::h2::serve_h2_connection(stream, max_body, |h2_req| {
        HTTP_REQUESTS_TOTAL.fetch_add(1, Ordering::Relaxed);
        let (path, query) = match h2_req.path.split_once('?') {
            Some((p, q)) => (p.to_string(), q.to_string()),
            None => (h2_req.path.clone(), String::new()),
        };
        let is_head = h2_req.method.eq_ignore_ascii_case("HEAD");
        let mut content_encoding = String::new();
        let mut git_protocol = None;
        let mut authorization = None;
        let mut destination = None;
        let mut lock_token = None;
        let mut host = if h2_req.authority.is_empty() {
            None
        } else {
            Some(h2_req.authority.clone())
        };
        let mut cookie: Option<String> = None;
        let mut origin = None;
        let mut sec_fetch_site = None;
        let mut headers = Vec::with_capacity(h2_req.headers.len());
        for (k, v) in &h2_req.headers {
            let lower = k.to_ascii_lowercase();
            if headers.len() < 128 {
                headers.push((lower.clone(), v.clone()));
            }
            match lower.as_str() {
                "host" if host.is_none() => host = Some(v.clone()),
                "cookie" => {
                    if let Some(existing) = &mut cookie {
                        existing.push_str("; ");
                        existing.push_str(v);
                    } else {
                        cookie = Some(v.clone());
                    }
                }
                "origin" => origin = Some(v.clone()),
                "sec-fetch-site" => sec_fetch_site = Some(v.clone()),
                "content-encoding" => content_encoding = v.to_ascii_lowercase(),
                "git-protocol" => git_protocol = Some(v.clone()),
                "authorization" => authorization = Some(v.clone()),
                "destination" => destination = Some(v.clone()),
                "lock-token" => lock_token = Some(v.clone()),
                "if" if lock_token.is_none() => {
                    if let Some(start) = v.find("opaquelocktoken:") {
                        let rest = &v[start..];
                        let end = rest
                            .find(|c: char| c == ')' || c == '>' || c.is_whitespace())
                            .unwrap_or(rest.len());
                        lock_token = Some(rest[..end].to_string());
                    }
                }
                _ => {}
            }
        }
        let (resp, is_https) = dispatch_parsed_request(
            ParsedRequest {
                method: h2_req.method,
                path,
                query,
                body: h2_req.body,
                content_encoding,
                git_protocol,
                authorization,
                destination,
                lock_token,
                host,
                cookie,
                origin,
                sec_fetch_site,
                headers,
                is_head,
            },
            peer_ip,
            is_tls,
            max_body,
            git_dir,
            opts,
        );
        http_response_to_h2(&resp, is_https, is_head)
    })
    .map_err(ServerError::Protocol)
}

fn is_compressible_content_type(ct: &str) -> bool {
    let mime = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/problem+json"
        || mime == "application/javascript"
        || mime == "application/manifest+json"
        || mime == "application/linkset+json"
        || mime == "application/atom+xml"
        || mime == "image/svg+xml"
}

pub(super) fn maybe_gzip_response(resp: &mut HttpResponse, req: &HttpRequest) {
    if resp.body.len() < 1024
        || matches!(resp.status, 204 | 304)
        || crate::web::core::headers::is_git_wire_path(&req.path)
        || crate::dav::is_dav_method(&req.method)
        || !is_compressible_content_type(&resp.content_type)
    {
        return;
    }
    let accepts_gzip = req
        .header("accept-encoding")
        .is_some_and(|ae| ae.to_ascii_lowercase().contains("gzip"));
    if !accepts_gzip {
        return;
    }
    if resp
        .extra_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
    {
        return;
    }
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    if enc.write_all(&resp.body).is_ok() {
        if let Ok(compressed) = enc.finish() {
            if compressed.len() < resp.body.len() {
                resp.body = compressed;
                resp.extra_headers
                    .push(("Content-Encoding".into(), "gzip".into()));
                if let Some((_, v)) = resp
                    .extra_headers
                    .iter_mut()
                    .find(|(k, _)| k.eq_ignore_ascii_case("vary"))
                {
                    if !v.to_ascii_lowercase().contains("accept-encoding") {
                        v.push_str(", Accept-Encoding");
                    }
                } else {
                    resp.extra_headers
                        .push(("Vary".into(), "Accept-Encoding".into()));
                }
            }
        }
    }
}

fn collect_security_and_extra_headers(
    resp: &HttpResponse,
    is_https: bool,
) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(resp.extra_headers.len() + 8);
    let mut has_csp = false;
    let mut has_pp = false;
    let mut has_coop = false;
    let mut has_corp = false;
    let mut has_xcto = false;
    let mut has_xfo = false;
    let mut has_rp = false;
    let mut has_hsts = false;
    let is_html = resp.content_type.starts_with("text/html");
    for (k, v) in &resp.extra_headers {
        if k.eq_ignore_ascii_case("content-security-policy") {
            has_csp = true;
            if is_html && is_https && !v.contains("upgrade-insecure-requests") {
                out.push((k.clone(), format!("{v}; upgrade-insecure-requests")));
                continue;
            }
        } else if k.eq_ignore_ascii_case("permissions-policy") {
            has_pp = true;
        } else if k.eq_ignore_ascii_case("cross-origin-opener-policy") {
            has_coop = true;
        } else if k.eq_ignore_ascii_case("cross-origin-resource-policy") {
            has_corp = true;
        } else if k.eq_ignore_ascii_case("x-content-type-options") {
            has_xcto = true;
        } else if k.eq_ignore_ascii_case("x-frame-options") {
            has_xfo = true;
        } else if k.eq_ignore_ascii_case("referrer-policy") {
            has_rp = true;
        } else if k.eq_ignore_ascii_case("strict-transport-security") {
            has_hsts = true;
        }
        out.push((k.clone(), v.clone()));
    }
    if is_html {
        if !has_csp {
            let csp = if is_https {
                crate::web::core::headers::WEB_UI_CSP_HTTPS
            } else {
                crate::web::core::headers::WEB_UI_CSP
            };
            out.push(("Content-Security-Policy".into(), csp.into()));
        }
        if !has_pp {
            out.push((
                "Permissions-Policy".into(),
                crate::web::core::headers::PERMISSIONS_POLICY.into(),
            ));
        }
        if !has_coop {
            out.push((
                "Cross-Origin-Opener-Policy".into(),
                crate::web::core::headers::COOP.into(),
            ));
        }
        if !has_corp {
            out.push((
                "Cross-Origin-Resource-Policy".into(),
                crate::web::core::headers::CORP.into(),
            ));
        }
        if !has_xcto {
            out.push((
                "X-Content-Type-Options".into(),
                crate::web::core::headers::X_CONTENT_TYPE_OPTIONS.into(),
            ));
        }
        if !has_xfo {
            out.push((
                "X-Frame-Options".into(),
                crate::web::core::headers::X_FRAME_OPTIONS.into(),
            ));
        }
        if !has_rp {
            out.push((
                "Referrer-Policy".into(),
                crate::web::core::headers::REFERRER_POLICY.into(),
            ));
        }
    }
    if is_https && !has_hsts {
        out.push((
            "Strict-Transport-Security".into(),
            crate::web::core::headers::HSTS.into(),
        ));
    }
    out
}

fn http_response_to_h2(
    resp: &HttpResponse,
    is_https: bool,
    is_head: bool,
) -> arks_net::h2::H2Response {
    let mut headers = Vec::with_capacity(resp.extra_headers.len() + 10);
    headers.push(("content-type".into(), resp.content_type.clone()));
    headers.push(("content-length".into(), resp.body.len().to_string()));
    if let Some(ref wa) = resp.www_authenticate {
        headers.push(("www-authenticate".into(), wa.clone()));
    }
    for (k, v) in collect_security_and_extra_headers(resp, is_https) {
        let lower = k.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "connection" | "keep-alive" | "transfer-encoding" | "upgrade" | "proxy-connection"
        ) {
            continue;
        }
        headers.push((lower, v));
    }
    let body = if is_head || resp.status == 204 || resp.status == 304 {
        Vec::new()
    } else {
        resp.body.clone()
    };
    arks_net::h2::H2Response {
        status: resp.status,
        headers,
        body,
    }
}

pub(super) fn write_http_response<S: Write>(
    stream: &mut S,
    resp: &HttpResponse,
) -> Result<(), ServerError> {
    write_http_response_full(stream, resp, false, None, false)
}

#[cfg(test)]
pub(super) fn write_http_response_with_options<S: Write>(
    stream: &mut S,
    resp: &HttpResponse,
    is_https: bool,
    keep_alive_remaining: Option<usize>,
) -> Result<(), ServerError> {
    write_http_response_full(stream, resp, is_https, keep_alive_remaining, false)
}

pub(super) fn write_http_response_full<S: Write>(
    stream: &mut S,
    resp: &HttpResponse,
    is_https: bool,
    keep_alive_remaining: Option<usize>,
    is_head: bool,
) -> Result<(), ServerError> {
    let status_text = match resp.status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        207 => "Multi-Status",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Entity",
        423 => "Locked",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        507 => "Insufficient Storage",
        _ => "Error",
    };
    let conn_header = match keep_alive_remaining {
        Some(rem) => format!(
            "Connection: keep-alive\r\nKeep-Alive: timeout={KEEP_ALIVE_IDLE_SECS}, max={rem}\r\n"
        ),
        None => "Connection: close\r\n".to_string(),
    };
    let mut header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{}",
        resp.status,
        status_text,
        resp.content_type,
        resp.body.len(),
        conn_header
    );
    if let Some(ref wa) = resp.www_authenticate {
        header.push_str(&format!("WWW-Authenticate: {wa}\r\n"));
    }
    for (k, v) in collect_security_and_extra_headers(resp, is_https) {
        header.push_str(&format!("{k}: {v}\r\n"));
    }
    header.push_str("\r\n");
    if is_head || resp.status == 204 || resp.status == 304 {
        stream.write_all(header.as_bytes())?;
    } else if resp.body.len() <= 64 * 1024 {
        let mut combined = Vec::with_capacity(header.len() + resp.body.len());
        combined.extend_from_slice(header.as_bytes());
        combined.extend_from_slice(&resp.body);
        stream.write_all(&combined)?;
    } else {
        stream.write_all(header.as_bytes())?;
        stream.write_all(&resp.body)?;
    }
    stream.flush()?;
    Ok(())
}
