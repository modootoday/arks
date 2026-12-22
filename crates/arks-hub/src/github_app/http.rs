//! JSON exchange that keeps the response headers, for the rate-limit handling of the
//! GitHub App client.

use crate::http_min::{hub_https_policy, parse_http_url};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// Full HTTP response with lowercase header lookup for rate-limit handling.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// HTTP/HTTPS JSON exchange preserving headers and 4xx/5xx response bodies.
pub fn http_exchange_full(
    base: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<HttpResponse, String> {
    let base = base.trim_end_matches('/');
    let url = format!("{base}{path}");
    if url.starts_with("https://") {
        let agent = hub_https_policy()
            .agent_config_builder(arks_net::url_host(&url))?
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .timeout_per_write(Some(Duration::from_secs(30)))
            .max_redirects(4)
            .user_agent(concat!("arks-hub/", env!("CARGO_PKG_VERSION")))
            .http_status_as_error(false)
            .build()
            .new_agent();
        let mut req_builder = ureq::http::Request::builder()
            .method(method)
            .uri(&url)
            .header("Accept", "application/vnd.github+json")
            .header("Accept-Encoding", "identity");
        if let Some(t) = token {
            req_builder = req_builder.header("Authorization", &format!("Bearer {t}"));
        }
        for (k, v) in extra_headers {
            req_builder = req_builder.header(*k, *v);
        }
        let mut resp = if let Some(b) = body {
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
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("HTTPS body read failed: {e}"))?;
        return Ok(HttpResponse {
            status,
            headers,
            body: text,
        });
    }

    let (host, port, req_path) = parse_http_url(&url)?;
    let host_port = arks_net::ipv6::format_host_port(&host, port);
    let mut stream = TcpStream::connect((host.as_str(), port))
        .map_err(|e| format!("connect {host_port}: {e}"))?;
    let body_bytes = body.map(str::as_bytes).unwrap_or(&[]);
    let mut req = format!(
        "{method} {req_path} HTTP/1.1\r\nHost: {host_port}\r\nAccept: application/vnd.github+json\r\nConnection: close\r\n"
    );
    if let Some(t) = token {
        req.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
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
    stream.read_to_end(&mut buf).map_err(|e| e.to_string())?;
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
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let body = String::from_utf8_lossy(&buf[sep + 4..]).into_owned();
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}
