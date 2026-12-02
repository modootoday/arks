//! HTTP/HTTPS transport and pagination helpers for Stacked PR forge backends.

use super::{StackForgeProvider, arks_serve_kinetic_url, parse_remote_url_parts, split_host_port};
use std::env;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const MAX_FORGE_PAGES: usize = 20;
const FORGE_PER_PAGE: usize = 100;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const ARKS_USER_AGENT: &str = "arks/2.0";
const GITHUB_API_ACCEPT: &str = "application/vnd.github+json";
const GITHUB_API_VERSION: &str = "2022-11-28";

pub(super) struct ForgeHttpResponse {
    pub(super) status: u16,
    headers: Vec<(String, String)>,
    pub(super) body: String,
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

fn stack_https_policy() -> arks_net::HttpsPolicy {
    let mut policy = arks_net::HttpsPolicy::from_environment();
    if let Ok(p) = env::var("ARKS_HUB_CA_FILE") {
        if !p.trim().is_empty() {
            policy.add_ca_file(p.into());
        }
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
        if pos + chunk_len > raw.len() {
            return Err("truncated chunked HTTP response".into());
        }
        if out.len().saturating_add(chunk_len) > MAX_HTTP_BODY_BYTES {
            return Err("HTTP response body exceeds 4MiB cap".into());
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    Ok(out)
}

fn parse_http_url_for_tcp(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("expected http:// or https:// forge URL (got {url})"))?;
    let (hostport, path) = rest
        .split_once('/')
        .map(|(h, p)| (h, format!("/{p}")))
        .unwrap_or((rest, "/".to_string()));
    let (host, port) =
        split_host_port(hostport).ok_or_else(|| format!("invalid host in URL `{url}`"))?;
    let connect_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host)
        .to_string();
    Ok((connect_host, port.unwrap_or(80), path))
}

pub(super) fn forge_http_exchange(
    provider: StackForgeProvider,
    base: &str,
    method: &str,
    path_or_url: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> Result<ForgeHttpResponse, String> {
    let url = if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
        path_or_url.to_string()
    } else {
        format!("{}{path_or_url}", base.trim_end_matches('/'))
    };
    let accept = accept_header_for(provider);
    let auth = format_auth_header(token);

    if url.starts_with("https://") {
        let agent = stack_https_policy()
            .agent_config_builder(arks_net::url_host(&url))?
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .timeout_per_write(Some(Duration::from_secs(30)))
            .max_redirects(4)
            .user_agent(ARKS_USER_AGENT)
            .http_status_as_error(false)
            .build()
            .new_agent();
        let mut req_builder = ureq::http::Request::builder()
            .method(method)
            .uri(&url)
            .header("Accept", accept)
            .header("Accept-Encoding", "identity")
            .header("User-Agent", ARKS_USER_AGENT);
        if provider == StackForgeProvider::GitHub {
            req_builder = req_builder.header("X-GitHub-Api-Version", GITHUB_API_VERSION);
        }
        if let Some(ref a) = auth {
            req_builder = req_builder.header("Authorization", a.as_str());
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

    let (host, port, req_path) = parse_http_url_for_tcp(&url)?;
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
    if let Some(ref a) = auth {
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

fn same_origin(base: &str, candidate: &str) -> bool {
    let (Some(a), Some(b)) = (
        parse_remote_url_parts(base),
        parse_remote_url_parts(candidate),
    ) else {
        return false;
    };
    let default_port = |scheme: &str| match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    };
    a.scheme == b.scheme
        && a.host.eq_ignore_ascii_case(&b.host)
        && a.port.or_else(|| default_port(a.scheme)) == b.port.or_else(|| default_port(b.scheme))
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
            if let Some(inner) = url_part
                .strip_prefix('<')
                .and_then(|s| s.strip_suffix('>'))
                .map(str::trim)
            {
                if inner.starts_with('/') || same_origin(expected_base, inner) {
                    return Some(inner.to_string());
                }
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
