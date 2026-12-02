//! `https://` provider transport for `arks agent`.
//!
//! Reuses the HTTPS stack of the git remote client and `arks hub`: `ureq` +
//! `rustls` configured by [`arks_net::HttpsPolicy`] (built-in web roots plus
//! `GIT_SSL_CAINFO` / `http.sslCAInfo` / `SSL_CERT_FILE`; `http.proxy` /
//! `HTTPS_PROXY` with `NO_PROXY`). Redirects are not followed and `https_only`
//! is enforced so API keys only reach the configured TLS origin.
//!
//! Cite: [[sot:root/arks-agent-llm-providers]] 3c, [[sot:root/cloud-agent-dropin]] §T.

use std::io::Read;
use std::time::Duration;

/// Hint appended to TLS failures so the operator knows which anchors apply.
pub(crate) const TLS_HINT: &str = "certificate not trusted by the built-in roots or GIT_SSL_CAINFO / http.sslCAInfo / SSL_CERT_FILE";

fn sanitize_url_for_error(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let clean_authority = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    format!("{scheme}://{clean_authority}{tail}")
}

fn agent_for(url: &str, read_timeout: Duration) -> Result<ureq::Agent, String> {
    if !url.starts_with("https://") {
        return Err(format!(
            "https: refusing non-HTTPS URL: {}",
            sanitize_url_for_error(url)
        ));
    }
    let base = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(read_timeout)
        .timeout_write(Duration::from_secs(30))
        .user_agent(concat!("arks-agent/", env!("CARGO_PKG_VERSION")));
    arks_net::HttpsPolicy::from_environment()
        .apply(base, arks_net::url_host(url))
        .map(ureq::AgentBuilder::build)
        .map_err(|e| format!("https policy: {e}"))
}

fn request(
    url: &str,
    method: &str,
    accept: &str,
    extra_headers: &[(&str, &str)],
    read_timeout: Duration,
) -> Result<ureq::Request, String> {
    let agent = agent_for(url, read_timeout)?;
    let mut req = agent
        .request(method, url)
        .set("Accept", accept)
        .set("Accept-Encoding", "identity");
    for &(name, value) in extra_headers {
        req = req.set(name, value);
    }
    Ok(req)
}

/// Turn a ureq result into a response for any HTTP status, or a transport error.
fn settle(result: Result<ureq::Response, ureq::Error>) -> Result<ureq::Response, String> {
    match result {
        Ok(resp) => Ok(resp),
        Err(ureq::Error::Status(_, resp)) => Ok(resp),
        Err(ureq::Error::Transport(t)) => {
            // ureq's transport error text already names the URL.
            let msg = format!("https: {t}");
            if is_tls_message(&msg) {
                Err(format!("{msg} (TLS: {TLS_HINT})"))
            } else {
                Err(msg)
            }
        }
    }
}

fn read_body(resp: ureq::Response, max_bytes: usize) -> Result<(u16, String), String> {
    let status = resp.status();
    let mut buf = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    resp.into_reader()
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| format!("https body read: {e}"))?;
    if buf.len() > max_bytes {
        return Err(format!("https response exceeds {max_bytes} byte limit"));
    }
    Ok((status, String::from_utf8_lossy(&buf).into_owned()))
}

/// `GET url` with `Accept: application/json` and explicit extra headers.
pub(crate) fn get_json_with_headers(
    url: &str,
    extra_headers: &[(&str, &str)],
    max_bytes: usize,
) -> Result<(u16, String), String> {
    let req = request(
        url,
        "GET",
        "application/json",
        extra_headers,
        Duration::from_secs(15),
    )?;
    read_body(settle(req.call())?, max_bytes)
}

/// `POST url` with a JSON body and explicit extra headers; returns status and bounded body text.
pub(crate) fn post_json_with_headers(
    url: &str,
    body: &str,
    extra_headers: &[(&str, &str)],
    max_bytes: usize,
) -> Result<(u16, String), String> {
    let req = request(
        url,
        "POST",
        "application/json",
        extra_headers,
        Duration::from_secs(60),
    )?
    .set("Content-Type", "application/json");
    read_body(settle(req.send_string(body))?, max_bytes)
}

/// `POST url` asking for `text/event-stream` with explicit extra headers.
pub(crate) fn post_stream_with_headers(
    url: &str,
    body: &str,
    extra_headers: &[(&str, &str)],
) -> Result<(u16, Box<dyn Read + Send + Sync>), String> {
    let req = request(
        url,
        "POST",
        "text/event-stream",
        extra_headers,
        Duration::from_secs(60),
    )?
    .set("Content-Type", "application/json");
    let resp = settle(req.send_string(body))?;
    Ok((resp.status(), resp.into_reader()))
}

/// Host and port the reachability probe should dial for `https_url`: the proxy
/// when one applies to the host, else `None` (dial the origin).
pub(crate) fn probe_proxy(https_url: &str) -> Option<(String, u16)> {
    let proxy =
        arks_net::HttpsPolicy::from_environment().proxy_for(arks_net::url_host(https_url))?;
    proxy_endpoint(&proxy)
}

/// Host and port of a proxy URL such as `http://127.0.0.1:3128`.
fn proxy_endpoint(proxy: &str) -> Option<(String, u16)> {
    let (scheme, rest) = proxy.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let default_port = if scheme.eq_ignore_ascii_case("https") {
        443
    } else {
        80
    };
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let (h, tail) = v6.split_once(']')?;
        let p = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':')?)
        };
        (h, p)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        }
    };
    if host.is_empty() {
        return None;
    }
    let port = match port {
        Some(p) => p.parse().ok()?,
        None => default_port,
    };
    Some((host.to_string(), port))
}

/// True when a transport error message describes a TLS / certificate failure.
pub(crate) fn is_tls_message(msg: &str) -> bool {
    let e = msg.to_ascii_lowercase();
    e.contains("certificate")
        || e.contains("unknownissuer")
        || e.contains("tls")
        || e.contains("handshake")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_messages_are_recognised() {
        assert!(is_tls_message(
            "Connection Failed: tls connection init failed: invalid peer certificate: UnknownIssuer"
        ));
        assert!(!is_tls_message("connect 127.0.0.1:1: Connection refused"));
    }

    #[test]
    fn proxy_endpoint_parses_host_and_port() {
        assert_eq!(
            proxy_endpoint("http://127.0.0.1:3128"),
            Some(("127.0.0.1".into(), 3128))
        );
        assert_eq!(
            // Userinfo is dropped cleanly without echoing credentials.
            proxy_endpoint(&format!("http://u:p{}127.0.0.1/", "@")),
            Some(("127.0.0.1".into(), 80))
        );
        assert_eq!(
            proxy_endpoint("http://[::1]:8080"),
            Some(("::1".into(), 8080))
        );
        assert_eq!(proxy_endpoint("http://[::1]garbage"), None);
    }
}
