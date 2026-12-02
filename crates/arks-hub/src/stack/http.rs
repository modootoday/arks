//! HTTP/HTTPS transport and pagination helpers for Stacked PR forge backends.

use super::{StackForgeProvider, arks_serve_kinetic_url};
use std::borrow::Cow;
use std::env;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) const MAX_FORGE_PAGES: usize = 20;
const FORGE_PER_PAGE: usize = 100;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_HTTP_RETRIES: usize = 3;
const DEFAULT_RETRY_MAX_MS: u64 = 5_000;
const RETRY_BACKOFF_MS: [u64; MAX_HTTP_RETRIES] = [50, 100, 200];
const ARKS_USER_AGENT: &str = "arks/2.0";
const GITHUB_API_ACCEPT: &str = "application/vnd.github+json";
const GITHUB_API_VERSION: &str = "2022-11-28";

pub(super) struct ForgeHttpResponse {
    pub(super) status: u16,
    headers: Vec<(String, String)>,
    pub(super) body: String,
}

struct ForgeRequest<'a> {
    provider: StackForgeProvider,
    base: &'a str,
    method: &'a str,
    path_or_url: &'a str,
    token: Option<&'a str>,
    body: Option<&'a str>,
    allow_transient_post_retry: bool,
}

fn format_auth_header(token: Option<&str>) -> Option<String> {
    let tok = token?.trim();
    if tok.is_empty() {
        None
    } else if tok.starts_with("Bearer ") || tok.starts_with("token ") {
        Some(tok.to_string())
    } else {
        Some(format!("Bearer {tok}"))
    }
}

fn accept_header_for(provider: StackForgeProvider) -> &'static str {
    match provider {
        StackForgeProvider::GitHub => GITHUB_API_ACCEPT,
        StackForgeProvider::GitLab | StackForgeProvider::ArksServe => "application/json",
    }
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

fn is_github_rate_limit_403(
    provider: StackForgeProvider,
    status: u16,
    headers: &[(String, String)],
) -> bool {
    if provider != StackForgeProvider::GitHub || status != 403 {
        return false;
    }
    header_value(headers, "retry-after").is_some()
        || header_value(headers, "x-ratelimit-remaining").is_some_and(|v| v == "0")
}

pub(super) fn should_retry_http_response(
    provider: StackForgeProvider,
    method: &str,
    allow_transient_post_retry: bool,
    status: u16,
    headers: &[(String, String)],
) -> bool {
    if status == 429 || is_github_rate_limit_403(provider, status, headers) {
        return true;
    }
    if matches!(status, 502..=504) {
        return !method.eq_ignore_ascii_case("POST") || allow_transient_post_retry;
    }
    false
}

pub(super) fn compute_retry_delay_ms(
    headers: &[(String, String)],
    retry_attempt: usize,
    now_epoch_secs: u64,
    max_ms: u64,
) -> u64 {
    let raw_ms = if let Some(secs) =
        header_value(headers, "retry-after").and_then(|v| v.parse::<u64>().ok())
    {
        secs.saturating_mul(1_000)
    } else if let Some(reset_epoch) =
        header_value(headers, "x-ratelimit-reset").and_then(|v| v.parse::<u64>().ok())
    {
        reset_epoch
            .saturating_sub(now_epoch_secs)
            .saturating_mul(1_000)
    } else {
        let idx = retry_attempt.min(RETRY_BACKOFF_MS.len().saturating_sub(1));
        RETRY_BACKOFF_MS.get(idx).copied().unwrap_or(200)
    };
    raw_ms.min(max_ms)
}

fn retry_max_ms_cap() -> u64 {
    env::var("ARKS_HUB_RETRY_MAX_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_RETRY_MAX_MS)
}

fn current_unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn stack_https_policy() -> arks_net::HttpsPolicy {
    let mut policy = arks_net::HttpsPolicy::from_environment();
    if let Ok(p) = env::var("ARKS_HUB_CA_FILE")
        && !p.trim().is_empty()
    {
        policy.add_ca_file(p.into());
    }
    policy
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Err("malformed chunked HTTP response".into());
        };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + rel_end]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk length `{size_hex}`"))?;
        pos += rel_end + 2;
        if chunk_len == 0 {
            break;
        }
        if chunk_len > MAX_HTTP_BODY_BYTES {
            return Err("HTTP response body exceeds 4MiB cap".into());
        }
        let Some(chunk_end) = pos.checked_add(chunk_len) else {
            return Err("chunk length overflow".into());
        };
        if chunk_end > raw.len() {
            return Err("truncated chunked HTTP response".into());
        }
        if out.len().saturating_add(chunk_len) > MAX_HTTP_BODY_BYTES {
            return Err("HTTP response body exceeds 4MiB cap".into());
        }
        if let Some(chunk) = raw.get(pos..chunk_end) {
            out.extend_from_slice(chunk);
        }
        pos = chunk_end;
        if pos
            .checked_add(2)
            .is_some_and(|e| raw.get(pos..e) == Some(b"\r\n"))
        {
            pos += 2;
        }
    }
    Ok(out)
}

fn has_forbidden_url_chars(url: &str) -> bool {
    url.chars()
        .any(|c| matches!(c, '\\' | '\0'..=' ' | '\x7f') || c.is_control() || c.is_whitespace())
}

fn split_http_scheme(url: &str) -> Option<(&'static str, u16, &str)> {
    if let Some(pfx) = url.get(..8)
        && pfx.eq_ignore_ascii_case("https://")
    {
        return Some(("https", 443, url.get(8..)?));
    }
    if let Some(pfx) = url.get(..7)
        && pfx.eq_ignore_ascii_case("http://")
    {
        return Some(("http", 80, url.get(7..)?));
    }
    None
}

fn has_header_ctl(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
}

fn validate_raw_http_head_inputs(
    method: &str,
    req_path: &str,
    accept: &str,
    auth: Option<&str>,
) -> Result<(), String> {
    if method.is_empty()
        || has_header_ctl(method)
        || method
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("invalid HTTP method: contains control or whitespace characters".into());
    }
    if req_path.is_empty()
        || !req_path.starts_with('/')
        || has_header_ctl(req_path)
        || req_path
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("invalid HTTP request path: contains control or whitespace characters".into());
    }
    if has_header_ctl(accept) {
        return Err("invalid HTTP Accept header: contains control characters".into());
    }
    if let Some(a) = auth
        && has_header_ctl(a)
    {
        return Err("invalid HTTP Authorization header: contains control characters".into());
    }
    Ok(())
}

fn parse_http_url_for_tcp(url: &str) -> Result<(String, u16, String), String> {
    let Some(("http", default_port, rest)) = split_http_scheme(url) else {
        return Err(format!(
            "expected http:// or https:// forge URL (got {url})"
        ));
    };
    let (hostport, path) = match rest.find(['/', '?', '#', '\\']) {
        Some(idx) if rest.as_bytes().get(idx) == Some(&b'/') => {
            (&rest[..idx], rest[idx..].to_string())
        }
        Some(idx) if rest.as_bytes().get(idx) == Some(&b'?') => {
            (&rest[..idx], format!("/{}", &rest[idx..]))
        }
        Some(idx) if rest.as_bytes().get(idx) == Some(&b'#') => (&rest[..idx], "/".to_string()),
        Some(_) => return Err(format!("invalid backslash in URL `{url}`")),
        None => (rest, "/".to_string()),
    };
    if hostport.contains('@') {
        return Err(format!("userinfo is not allowed in forge URL `{url}`"));
    }
    let (connect_host, port) = arks_net::ipv6::parse_authority_host_port(hostport)
        .map_err(|_| format!("invalid host in URL `{url}`"))?;
    Ok((connect_host, port.unwrap_or(default_port), path))
}

fn forge_http_exchange_once(
    provider: StackForgeProvider,
    url: &str,
    method: &str,
    accept: &str,
    auth: Option<&str>,
    body: Option<&str>,
) -> Result<ForgeHttpResponse, String> {
    if let Some(("https", _, rest)) = split_http_scheme(url) {
        let req_url: Cow<'_, str> = if url.starts_with("https://") {
            Cow::Borrowed(url)
        } else {
            Cow::Owned(format!("https://{rest}"))
        };
        let agent = stack_https_policy()
            .agent_config_builder(arks_net::url_host(req_url.as_ref()))?
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .timeout_per_write(Some(Duration::from_secs(30)))
            .max_redirects(0)
            .user_agent(ARKS_USER_AGENT)
            .http_status_as_error(false)
            .build()
            .new_agent();
        let mut req_builder = ureq::http::Request::builder()
            .method(method)
            .uri(req_url.as_ref())
            .header("Accept", accept)
            .header("Accept-Encoding", "identity")
            .header("User-Agent", ARKS_USER_AGENT);
        if provider == StackForgeProvider::GitHub {
            req_builder = req_builder.header("X-GitHub-Api-Version", GITHUB_API_VERSION);
        }
        if let Some(a) = auth {
            req_builder = req_builder.header("Authorization", a);
        }
        let resp = if let Some(b) = body {
            if b.len() > 1024 * 1024 {
                return Err(format!("HTTPS request body {} exceeds 1MiB cap", b.len()));
            }
            let req = req_builder
                .header("Content-Type", "application/json")
                .body(b)
                .map_err(|e| format!("HTTPS request build error: {e}"))?;
            agent
                .run(req)
                .map_err(|e| format!("HTTPS transport error: {e}"))?
        } else {
            let req = req_builder
                .body(())
                .map_err(|e| format!("HTTPS request build error: {e}"))?;
            agent
                .run(req)
                .map_err(|e| format!("HTTPS transport error: {e}"))?
        };
        let status = resp.status().as_u16();
        let mut headers = Vec::new();
        for (name, val) in resp.headers() {
            if let Ok(s) = val.to_str() {
                headers.push((name.as_str().to_string(), s.to_string()));
            }
        }
        let mut bytes = Vec::new();
        resp.into_body()
            .into_reader()
            .take((MAX_HTTP_BODY_BYTES as u64) + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("HTTPS body read failed: {e}"))?;
        if bytes.len() > MAX_HTTP_BODY_BYTES {
            return Err("HTTPS response body exceeds 4MiB cap".into());
        }
        return Ok(ForgeHttpResponse {
            status,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }

    let (host, port, req_path) = parse_http_url_for_tcp(url)?;
    validate_raw_http_head_inputs(method, &req_path, accept, auth)?;
    let mut stream = TcpStream::connect((host.as_str(), port))
        .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let host_hdr = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let body_bytes = body.map(str::as_bytes).unwrap_or(&[]);
    let mut req = format!(
        "{method} {req_path} HTTP/1.1\r\nHost: {host_hdr}\r\nUser-Agent: {ARKS_USER_AGENT}\r\nAccept: {accept}\r\nConnection: close\r\n"
    );
    if provider == StackForgeProvider::GitHub {
        req.push_str(&format!("X-GitHub-Api-Version: {GITHUB_API_VERSION}\r\n"));
    }
    if let Some(a) = auth {
        req.push_str(&format!("Authorization: {a}\r\n"));
    }
    if !body_bytes.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    } else {
        req.push_str("Content-Length: 0\r\n");
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).map_err(|e| e.to_string())?;
    }
    stream.flush().map_err(|e| e.to_string())?;

    let mut buf = Vec::new();
    stream
        .take((MAX_HTTP_BODY_BYTES as u64) + 65_536)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    let sep = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "http response missing header separator".to_string())?;
    let head = String::from_utf8_lossy(&buf[..sep]);
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut headers = Vec::new();
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
            headers.push((key, val));
        }
    }
    let raw_body = &buf[sep + 4..];
    let decoded_body = if is_chunked {
        decode_chunked_body(raw_body)?
    } else {
        if raw_body.len() > MAX_HTTP_BODY_BYTES {
            return Err("HTTP response body exceeds 4MiB cap".into());
        }
        raw_body.to_vec()
    };
    Ok(ForgeHttpResponse {
        status,
        headers,
        body: String::from_utf8_lossy(&decoded_body).into_owned(),
    })
}

fn forge_http_exchange_with_retry(req: ForgeRequest<'_>) -> Result<ForgeHttpResponse, String> {
    let url = if split_http_scheme(req.path_or_url).is_some() {
        req.path_or_url.to_string()
    } else {
        format!("{}{}", req.base.trim_end_matches('/'), req.path_or_url)
    };
    let accept = accept_header_for(req.provider);
    let auth = format_auth_header(req.token);

    let mut attempt = 0usize;
    loop {
        let resp = forge_http_exchange_once(
            req.provider,
            &url,
            req.method,
            accept,
            auth.as_deref(),
            req.body,
        )?;
        if attempt < MAX_HTTP_RETRIES
            && should_retry_http_response(
                req.provider,
                req.method,
                req.allow_transient_post_retry,
                resp.status,
                &resp.headers,
            )
        {
            let delay_ms = compute_retry_delay_ms(
                &resp.headers,
                attempt,
                current_unix_epoch_secs(),
                retry_max_ms_cap(),
            );
            if delay_ms > 0 {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            attempt += 1;
            continue;
        }
        return Ok(resp);
    }
}

pub(super) fn forge_http_exchange(
    provider: StackForgeProvider,
    base: &str,
    method: &str,
    path_or_url: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> Result<ForgeHttpResponse, String> {
    forge_http_exchange_with_retry(ForgeRequest {
        provider,
        base,
        method,
        path_or_url,
        token,
        body,
        allow_transient_post_retry: false,
    })
}

fn parse_http_origin(url: &str) -> Option<(&'static str, String, u16)> {
    if url.is_empty() || has_forbidden_url_chars(url) {
        return None;
    }
    let (scheme, default_port, rest) = split_http_scheme(url)?;
    let authority = match rest.find(['/', '?', '#', '\\']) {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = arks_net::ipv6::parse_authority_host_port(authority).ok()?;
    Some((scheme, host, port.unwrap_or(default_port)))
}

fn same_origin(base: &str, candidate: &str) -> bool {
    let (Some((scheme_a, host_a, port_a)), Some((scheme_b, host_b, port_b))) =
        (parse_http_origin(base), parse_http_origin(candidate))
    else {
        return false;
    };
    scheme_a.eq_ignore_ascii_case(scheme_b)
        && host_a.eq_ignore_ascii_case(&host_b)
        && port_a == port_b
}

fn parse_github_link_next(headers: &[(String, String)], expected_base: &str) -> Option<String> {
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("link") {
            continue;
        }
        for part in v.split(',') {
            let mut segs = part.split(';');
            let url_part = segs.next().unwrap_or("").trim();
            let has_next = segs.any(|p| {
                let t = p.trim();
                t.eq_ignore_ascii_case("rel=\"next\"") || t.eq_ignore_ascii_case("rel=next")
            });
            if !has_next {
                continue;
            }
            if let Some(inner) = url_part.strip_prefix('<').and_then(|s| s.strip_suffix('>'))
                && !inner.is_empty()
                && !has_forbidden_url_chars(inner)
                && ((inner.starts_with('/') && !inner.starts_with("//"))
                    || same_origin(expected_base, inner))
            {
                return Some(inner.to_string());
            }
        }
    }
    None
}

fn parse_gitlab_next_page(headers: &[(String, String)]) -> Option<Option<usize>> {
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("x-next-page") {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Some(None);
            }
            return Some(trimmed.parse::<usize>().ok());
        }
    }
    None
}

pub(super) fn list_github_pulls(
    base: &str,
    slug: &str,
    token: Option<&str>,
) -> Result<Vec<serde_json::Value>, String> {
    let mut all = Vec::new();
    let mut next_target = Some(format!(
        "/repos/{slug}/pulls?state=all&per_page={FORGE_PER_PAGE}&page=1"
    ));
    let mut page = 1usize;

    while let Some(target) = next_target.take() {
        if page > MAX_FORGE_PAGES {
            break;
        }
        let resp = forge_http_exchange(
            StackForgeProvider::GitHub,
            base,
            "GET",
            &target,
            token,
            None,
        )?;
        if resp.status != 200 {
            return Err(format!(
                "GitHub list pulls failed (HTTP {}): {}",
                resp.status, resp.body
            ));
        }
        let batch: Vec<serde_json::Value> = serde_json::from_str(&resp.body)
            .map_err(|e| format!("invalid GitHub pulls JSON: {e}"))?;
        let batch_len = batch.len();
        all.extend(batch);

        if page < MAX_FORGE_PAGES {
            if let Some(link_next) = parse_github_link_next(&resp.headers, base) {
                next_target = Some(link_next);
                page += 1;
            } else if batch_len >= FORGE_PER_PAGE {
                page += 1;
                next_target = Some(format!(
                    "/repos/{slug}/pulls?state=all&per_page={FORGE_PER_PAGE}&page={page}"
                ));
            }
        }
    }
    Ok(all)
}

pub(super) fn list_gitlab_mrs(
    base: &str,
    encoded_project: &str,
    token: Option<&str>,
) -> Result<Vec<serde_json::Value>, String> {
    let mut all = Vec::new();
    let mut page = 1usize;
    let mut pages_fetched = 0usize;

    while pages_fetched < MAX_FORGE_PAGES {
        pages_fetched += 1;
        let path = format!(
            "/api/v4/projects/{encoded_project}/merge_requests?state=all&per_page={FORGE_PER_PAGE}&page={page}"
        );
        let resp =
            forge_http_exchange(StackForgeProvider::GitLab, base, "GET", &path, token, None)?;
        if resp.status != 200 {
            return Err(format!(
                "GitLab list MRs failed (HTTP {}): {}",
                resp.status, resp.body
            ));
        }
        let batch: Vec<serde_json::Value> = serde_json::from_str(&resp.body)
            .map_err(|e| format!("invalid GitLab MRs JSON: {e}"))?;
        let batch_len = batch.len();
        all.extend(batch);

        match parse_gitlab_next_page(&resp.headers) {
            Some(Some(next_p)) if next_p > page => page = next_p,
            Some(_) => break,
            None if batch_len >= FORGE_PER_PAGE => page += 1,
            None => break,
        }
    }
    Ok(all)
}

pub(super) fn github_graphql_endpoint(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.ends_with("/graphql") {
        trimmed.to_string()
    } else if let Some(prefix) = trimmed.strip_suffix("/api/v3") {
        format!("{prefix}/api/graphql")
    } else {
        format!("{trimmed}/graphql")
    }
}

pub(super) fn github_graphql_exchange(
    base: &str,
    token: Option<&str>,
    query: &str,
    variables: serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    let endpoint = github_graphql_endpoint(base);
    let payload = serde_json::json!({
        "query": query,
        "variables": variables,
    });
    let body_str = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let resp = match forge_http_exchange_with_retry(ForgeRequest {
        provider: StackForgeProvider::GitHub,
        base,
        method: "POST",
        path_or_url: &endpoint,
        token,
        body: Some(&body_str),
        allow_transient_post_retry: true,
    }) {
        Ok(resp) => resp,
        Err(err) if err == "http response missing header separator" => {
            // REST-only mock endpoints that close sockets on unknown `/graphql` routes.
            return Ok(None);
        }
        Err(err) => return Err(err),
    };

    if matches!(resp.status, 404 | 405 | 501) {
        return Ok(None);
    }
    if resp.status == 401 && token.is_none_or(|t| t.trim().is_empty()) {
        return Ok(None);
    }
    if resp.status != 200 {
        return Err(format!(
            "GitHub GraphQL request failed (HTTP {}): {}",
            resp.status, resp.body
        ));
    }

    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&resp.body) else {
        return Ok(None);
    };
    let Some(obj) = parsed.as_object() else {
        return Ok(None);
    };

    if let Some(errors) = obj.get("errors").and_then(|v| v.as_array())
        && !errors.is_empty()
    {
        let mut messages = Vec::with_capacity(errors.len());
        let mut unsupported = false;
        for err in errors {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown GraphQL error");
            let lower = msg.to_ascii_lowercase();
            if lower.contains("unsupported") || lower.contains("not implemented") {
                unsupported = true;
            }
            messages.push(msg.to_string());
        }
        if unsupported {
            return Ok(None);
        }
        return Err(format!("GitHub GraphQL error: {}", messages.join("; ")));
    }

    match obj.get("data") {
        Some(data) if data.is_object() => Ok(Some(data.clone())),
        _ => Ok(None),
    }
}

fn looks_like_gitlab_mr_list(items: &[serde_json::Value]) -> bool {
    items.iter().any(|item| {
        item.get("source_branch").is_some()
            && item.get("target_branch").is_some()
            && item.get("body").is_none()
    })
}

pub(super) fn list_gitlab_mr_notes_if_supported(
    base: &str,
    project_enc: &str,
    iid: u64,
    token: Option<&str>,
) -> Result<Option<Vec<serde_json::Value>>, String> {
    if iid == 0 {
        return Ok(Some(Vec::new()));
    }
    let mut all = Vec::new();
    let mut page = 1usize;
    let mut pages_fetched = 0usize;

    while pages_fetched < MAX_FORGE_PAGES {
        pages_fetched += 1;
        let path = format!(
            "/api/v4/projects/{project_enc}/merge_requests/{iid}/notes?per_page={FORGE_PER_PAGE}&page={page}"
        );
        let resp = match forge_http_exchange(
            StackForgeProvider::GitLab,
            base,
            "GET",
            &path,
            token,
            None,
        ) {
            Ok(resp) => resp,
            Err(err) if err == "http response missing header separator" => return Ok(None),
            Err(err) => return Err(err),
        };
        if matches!(resp.status, 404 | 405 | 501) {
            return Ok(None);
        }
        if resp.status != 200 {
            return Err(format!(
                "GitLab list MR !{iid} notes failed (HTTP {}): {}",
                resp.status, resp.body
            ));
        }
        let batch: Vec<serde_json::Value> = serde_json::from_str(&resp.body)
            .map_err(|e| format!("invalid GitLab MR notes JSON: {e}"))?;
        if looks_like_gitlab_mr_list(&batch) {
            return Ok(None);
        }
        let batch_len = batch.len();
        all.extend(batch);

        match parse_gitlab_next_page(&resp.headers) {
            Some(Some(next_p)) if next_p > page => page = next_p,
            Some(_) => break,
            None if batch_len >= FORGE_PER_PAGE => page += 1,
            None => break,
        }
    }
    Ok(Some(all))
}

pub(super) fn list_gitlab_mr_notes(
    base: &str,
    project_enc: &str,
    iid: u64,
    token: Option<&str>,
) -> Result<Vec<serde_json::Value>, String> {
    Ok(list_gitlab_mr_notes_if_supported(base, project_enc, iid, token)?.unwrap_or_default())
}

pub(super) fn arks_serve_kinetic_exchange(
    base: &str,
    repo_slug: &str,
    method: &str,
    subpath: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> Result<ForgeHttpResponse, String> {
    let primary_url = arks_serve_kinetic_url(base, repo_slug, subpath);
    let fallback_url = arks_serve_kinetic_url(base, "", subpath);
    let resp = forge_http_exchange(
        StackForgeProvider::ArksServe,
        base,
        method,
        &primary_url,
        token,
        body,
    )?;
    if resp.status == 404 && primary_url != fallback_url {
        return forge_http_exchange(
            StackForgeProvider::ArksServe,
            base,
            method,
            &fallback_url,
            token,
            body,
        );
    }
    Ok(resp)
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn parse_github_link_next_rejects_authority_confusion_and_protocol_relative() {
        let base = "https://api.github.com";
        let at = '@';
        let dynamic_bad = [
            format!("<https://evil.invalid?{at}api.github.com>; rel=\"next\""),
            format!("<https://evil.invalid#{at}api.github.com>; rel=\"next\""),
            format!("<https://api.github.com\\{at}evil.invalid>; rel=\"next\""),
        ];
        for bad in dynamic_bad.iter().map(String::as_str).chain([
            "<//evil.invalid/x>; rel=\"next\"",
            "<http://api.github.com/repos/a/b/pulls?page=2>; rel=\"next\"",
            "<https://api.github.com:8443/repos/a/b/pulls?page=2>; rel=\"next\"",
            "<https://api.github.com/repos/a/b\r\nX-Inject: 1>; rel=\"next\"",
            "<https://api.github.com/repos/a/b bad>; rel=\"next\"",
            "</\\evil.invalid/x>; rel=\"next\"",
        ]) {
            let hdrs = vec![("Link".to_string(), bad.to_string())];
            assert_eq!(
                parse_github_link_next(&hdrs, base),
                None,
                "expected Link rejection for `{bad}`"
            );
        }

        // Userinfo `@` in authority must be rejected even when host and port match.
        for (origin, bad) in [
            (
                "http://127.0.0.1:8080",
                "<http://user@127.0.0.1:8080/next>; rel=\"next\"",
            ),
            (
                "http://[::1]:8080",
                "<http://user@[::1]:8080/next>; rel=\"next\"",
            ),
        ] {
            let hdrs = vec![("Link".to_string(), bad.to_string())];
            assert_eq!(parse_github_link_next(&hdrs, origin), None);
        }

        // Valid same-origin (including case-insensitive scheme/host, default port, IPv6)
        // and single-slash relative paths are accepted.
        for (origin, link, expected) in [
            (
                base,
                "<https://api.github.com/repos/acme/demo/pulls?page=2>; rel=\"next\"",
                "https://api.github.com/repos/acme/demo/pulls?page=2",
            ),
            (
                base,
                "<HTTPS://API.GITHUB.COM:443/repos/acme/demo/pulls?page=2>; rel=\"next\"",
                "HTTPS://API.GITHUB.COM:443/repos/acme/demo/pulls?page=2",
            ),
            (
                base,
                "</repos/acme/demo/pulls?page=2>; rel=\"next\"",
                "/repos/acme/demo/pulls?page=2",
            ),
            (
                "http://[::1]:8080",
                "<http://[::1]:8080/repos/acme/demo/pulls?page=2>; rel=\"next\"",
                "http://[::1]:8080/repos/acme/demo/pulls?page=2",
            ),
        ] {
            let hdrs = vec![("Link".to_string(), link.to_string())];
            assert_eq!(
                parse_github_link_next(&hdrs, origin).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn decode_chunked_body_rejects_overflow_without_panic() {
        assert!(decode_chunked_body(b"ffffffffffffffff\r\n").is_err());
        assert!(decode_chunked_body(b"7fffffffffffffff\r\n").is_err());
        assert!(decode_chunked_body(b"400001\r\n").is_err());
        assert_eq!(
            decode_chunked_body(b"5\r\nhello\r\n0\r\n\r\n").expect("valid chunked"),
            b"hello"
        );
    }

    #[test]
    fn raw_tcp_http_rejects_crlf_nul_and_whitespace_injection() {
        let gh = StackForgeProvider::GitHub;
        let ok_url = "http://127.0.0.1:9/repos/acme/demo/pulls";
        let cases = [
            (
                "http://127.0.0.1:9/repos/acme/demo\r\nX-Injected: 1",
                "GET",
                "application/json",
                None,
            ),
            (
                "http://127.0.0.1:9/repos/acme/demo HTTP/1.1",
                "GET",
                "application/json",
                None,
            ),
            (
                "http://127.0.0.1:9/repos/acme/demo\0",
                "GET",
                "application/json",
                None,
            ),
            (
                ok_url,
                "GET",
                "application/json",
                Some("Bearer tok\r\nX-Evil: 1"),
            ),
            (ok_url, "GET", "application/json", Some("Bearer tok\0")),
            (ok_url, "GET /evil", "application/json", None),
            (ok_url, "GET", "application/json\r\nX-Evil: 1", None),
        ];
        for (url, method, accept, auth) in cases {
            let err = forge_http_exchange_once(gh, url, method, accept, auth, None)
                .err()
                .expect("expected injection rejection");
            assert!(
                err.starts_with("invalid HTTP "),
                "expected pre-connect validation error for url=`{url}`, got `{err}`"
            );
        }
    }
}
