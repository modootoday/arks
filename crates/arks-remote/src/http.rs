//! HTTP client for claimed smart HTTP (`http://` cleartext and `https://` via rustls).
//!
//! `ureq` is the TLS-capable client for `https://`. Cleartext `http://` uses a
//! per-request TcpStream so J-CLONE-LOCAL (loopback CGI) never pays Agent/rustls
//! init. No keep-alive: git http-backend replies `Connection: close`, and reusing
//! the socket caused `cleartext EOF before headers` on the upload-pack round-trip.
//!
//! Protocol bytes stay in this crate; the library only moves request and response bodies.
//!
//! On HTTP 401 without an Authorization header, fill credentials via helper/askpass
//! and retry once ([[sot:root/credential-helper-askpass]]).
//!
//! Pf5: defer `CredentialSource::discover` until a 401 (or explicit `with_source`) so
//! unauthenticated smart-HTTP clone/fetch skips `.gitconfig` / helper walks. The
//! exchange hot path also skips `resolve_authorization`/`fill` (and `/dev/tty` /
//! `CONIN$` probes) until userinfo or a 401 requires them — otherwise Windows CI
//! blocks forever on console read while Linux/macOS skip a missing TTY.

use crate::credential::{CredentialSource, resolve_authorization};
use crate::error::RemoteError;
use crate::of_remote::Proxies;
use crate::plain_http::{exchange_cleartext, unknown_kind};
use crate::transport::{HttpRequest, HttpResponse, Transport};
use crate::url::prepare_url_with_source;
use arks_net::proxy::{Proxy, ProxyKind};
use std::collections::HashMap;
use std::io::Read;
use std::time::Duration;

pub struct UreqTransport {
    /// Agents built lazily and cached by normalized `(host, proxy)` so distinct hosts
    /// (e.g. Git server vs external `packfile-uris` CDN) honor `no_proxy` independently.
    agents: HashMap<(String, Option<String>), ureq::Agent>,
    source: CredentialSource,
    discovered: bool,
    proxies: Proxies,
}

impl UreqTransport {
    pub fn new() -> Self {
        // Lazy discover: empty until 401 forces a fill (J-CLONE-LOCAL hot path).
        Self::with_source_lazy(CredentialSource::empty(), false)
    }

    /// Inject a pre-built credential source (tests / callers that already discovered).
    #[allow(dead_code)] // intentional API for injected CredentialSource (tests / auth)
    pub fn with_source(source: CredentialSource) -> Self {
        Self::with_source_lazy(source, true)
    }

    fn with_source_lazy(source: CredentialSource, discovered: bool) -> Self {
        Self {
            agents: HashMap::new(),
            source,
            discovered,
            proxies: Proxies::new(),
        }
    }

    fn ensure_discovered(&mut self) {
        if self.discovered {
            return;
        }
        self.source = CredentialSource::discover(&[]);
        self.discovered = true;
    }

    /// Built on first exchange per `(host, proxy)` with the shared CA + proxy policy
    /// ([[sot:root/cloud-agent-dropin]] §T).
    fn https_agent(
        &mut self,
        url: &str,
        proxy: Option<&Proxy>,
    ) -> Result<&ureq::Agent, RemoteError> {
        let host = arks_net::url_host(url).to_ascii_lowercase();
        let mut policy = arks_net::HttpsPolicy::from_environment();
        if let Some(proxy) = proxy.filter(|p| p.kind != ProxyKind::Http) {
            return Err(unknown_kind(proxy, "https"));
        }
        policy.proxy = proxy.map(Proxy::address);
        policy.no_proxy.clear();
        let key = (host.clone(), policy.proxy_for(&host));
        if !self.agents.contains_key(&key) {
            let agent = policy
                .agent_config_builder(&host)
                .map_err(RemoteError::Http)?
                .max_redirects(0)
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_per_read(Some(Duration::from_secs(120)))
                .timeout_per_write(Some(Duration::from_secs(120)))
                .user_agent("arks/2.0.0")
                .http_status_as_error(false)
                // A push to a WebDAV server needs `LOCK`, `MKCOL` and others.
                .allow_non_standard_methods(true)
                .build()
                .new_agent();
            self.agents.insert(key.clone(), agent);
        }
        self.agents
            .get(&key)
            .ok_or_else(|| RemoteError::Http("HTTPS agent not initialized".into()))
    }
}

impl Default for UreqTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for UreqTransport {
    fn exchange(&mut self, request: &HttpRequest) -> Result<HttpResponse, RemoteError> {
        // J-CLONE-LOCAL hot path: lazy empty source + no userinfo → skip
        // split_url / fill / CONIN$|/dev/tty probes that otherwise sit inside
        // every upload-pack RT (and hang Windows when a console exists).
        if !self.discovered && !url_has_userinfo(&request.url) {
            match self.exchange_once(request, &request.url, None) {
                Ok(response) => return Ok(response),
                Err(RemoteError::Http(msg)) if msg.starts_with("HTTP 401") => {
                    self.ensure_discovered();
                    let prepared = prepare_url_with_source(&request.url, &self.source)?;
                    let auth = resolve_authorization(&request.url, &self.source)?;
                    if auth.is_none() {
                        return Err(RemoteError::Http(msg));
                    }
                    return self.exchange_once(request, &prepared.url, auth.as_deref());
                }
                Err(err) => return Err(err),
            }
        }
        let prepared = prepare_url_with_source(&request.url, &self.source)?;
        match self.exchange_once(request, &prepared.url, prepared.authorization.as_deref()) {
            Ok(response) => Ok(response),
            Err(RemoteError::Http(msg))
                if msg.starts_with("HTTP 401") && prepared.authorization.is_none() =>
            {
                self.ensure_discovered();
                let auth = resolve_authorization(&request.url, &self.source)?;
                if auth.is_none() {
                    return Err(RemoteError::Http(msg));
                }
                self.exchange_once(request, &prepared.url, auth.as_deref())
            }
            Err(err) => Err(err),
        }
    }
}

/// True when the http(s) authority embeds `userinfo@` (needs strip/auth).
fn url_has_userinfo(url: &str) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let authority = rest.split_once('/').map(|(a, _)| a).unwrap_or(rest);
    authority.contains('@')
}

/// True when the operator requested HTTP/2 via `ARKS_HTTP_VERSION=2` or Git config `http.version=HTTP/2`.
fn wants_http2(url: &str) -> bool {
    if let Ok(v) = std::env::var("ARKS_HTTP_VERSION") {
        let norm = v.trim().to_ascii_lowercase();
        if matches!(norm.as_str(), "2" | "h2" | "h2c" | "http/2" | "http2") {
            return true;
        }
        if matches!(norm.as_str(), "1" | "1.1" | "http/1.1" | "http1") {
            return false;
        }
    }
    let selected = arks_net::http_version_for_url(url);
    matches!(
        selected.as_deref(),
        Some("2" | "h2" | "h2c" | "http/2" | "http2")
    )
}

enum H2ExchangeError {
    /// Peer negotiated HTTP/1.1; retry with it.
    FallbackToHttp1,
    Fatal(RemoteError),
}

impl UreqTransport {
    fn exchange_once(
        &mut self,
        request: &HttpRequest,
        url: &str,
        authorization: Option<&str>,
    ) -> Result<HttpResponse, RemoteError> {
        let extra_headers = arks_net::extra_headers_for_url(url);
        let extra_has_auth = extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        let effective_auth = if extra_has_auth { None } else { authorization };
        let proxy = self.proxies.of(url)?;
        if proxy.is_none() && wants_http2(url) {
            match exchange_http2(request, url, effective_auth, &extra_headers) {
                Ok(resp) => return Ok(resp),
                Err(H2ExchangeError::FallbackToHttp1) => {}
                Err(H2ExchangeError::Fatal(err)) => return Err(err),
            }
        }
        if url.starts_with("http://") {
            let Some(proxy) = proxy else {
                return exchange_cleartext(request, url, None, effective_auth, &extra_headers);
            };
            return self.proxies.exchange(&proxy, |login| {
                let login = login.map(|l| ("Proxy-Authorization".to_string(), l));
                let headers: Vec<_> = extra_headers.iter().cloned().chain(login).collect();
                exchange_cleartext(request, url, Some(&proxy), effective_auth, &headers)
            });
        }
        let agent = self.https_agent(url, proxy.as_ref())?;
        let mut req_builder = ureq::http::Request::builder()
            .method(request.method.as_str())
            .uri(url);
        for (name, value) in &request.headers {
            req_builder = req_builder.header(name.as_str(), value.as_str());
        }
        for (name, value) in &extra_headers {
            req_builder = req_builder.header(name.as_str(), value.as_str());
        }
        if let Some(auth) = effective_auth {
            req_builder = req_builder.header("Authorization", auth);
        }
        let resp = if matches!(request.method.as_str(), "POST" | "PUT") || !request.body.is_empty()
        {
            let req = req_builder
                .body(request.body.as_slice())
                .map_err(|e| RemoteError::Http(e.to_string()))?;
            agent
                .run(req)
                .map_err(|e| RemoteError::Http(e.to_string()))?
        } else {
            let req = req_builder
                .body(())
                .map_err(|e| RemoteError::Http(e.to_string()))?;
            agent
                .run(req)
                .map_err(|e| RemoteError::Http(e.to_string()))?
        };
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let mut snippet = String::new();
            let _ = resp
                .into_body()
                .into_reader()
                .take(512)
                .read_to_string(&mut snippet);
            return Err(RemoteError::Http(format!("HTTP {status}: {snippet}")));
        }
        read_ureq_response(resp)
    }
}

fn exchange_http2(
    request: &HttpRequest,
    url: &str,
    authorization: Option<&str>,
    extra_headers: &[(String, String)],
) -> Result<HttpResponse, H2ExchangeError> {
    let mut headers = Vec::with_capacity(request.headers.len() + extra_headers.len() + 2);
    headers.push(("user-agent".into(), "arks/2.0.0".into()));
    for (name, value) in &request.headers {
        headers.push((name.clone(), value.clone()));
    }
    for (name, value) in extra_headers {
        headers.push((name.clone(), value.clone()));
    }
    if let Some(auth) = authorization {
        headers.push(("authorization".into(), auth.to_string()));
    }
    // Without a proxy: the caller has asked the settings of the remote.
    let mut policy = arks_net::HttpsPolicy::from_environment();
    policy.proxy = None;
    let resp = match arks_net::h2::h2_request_over_tcp_or_tls(
        url,
        &policy,
        &request.method,
        &headers,
        &request.body,
    ) {
        Ok(r) => r,
        Err(err) if arks_net::h2::is_h2_fallback_error(&err) => {
            return Err(H2ExchangeError::FallbackToHttp1);
        }
        Err(err) => return Err(H2ExchangeError::Fatal(RemoteError::Http(err))),
    };
    if !(200..300).contains(&resp.status) {
        let snippet = String::from_utf8_lossy(&resp.body[..resp.body.len().min(512)]);
        return Err(H2ExchangeError::Fatal(RemoteError::Http(format!(
            "HTTP {}: {snippet}",
            resp.status
        ))));
    }
    Ok(HttpResponse {
        status: resp.status,
        headers: resp.headers,
        body: resp.body,
    })
}

/// Plain HTTP(S) GET for claimed client helpers (e.g. `--bundle-uri` download).
pub fn http_get(url: &str) -> Result<HttpResponse, RemoteError> {
    let mut transport = UreqTransport::new();
    transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: url.to_string(),
        headers: Vec::new(),
        body: Vec::new(),
    })
}

fn read_ureq_response(
    response: ureq::http::Response<ureq::Body>,
) -> Result<HttpResponse, RemoteError> {
    let status = response.status().as_u16();
    let mut headers = Vec::new();
    for key in ["content-length", "content-type", "lock-token"] {
        if let Some(val) = response.headers().get(key).and_then(|v| v.to_str().ok()) {
            headers.push((key.to_string(), val.to_string()));
        }
    }
    let mut body = Vec::new();
    response
        .into_body()
        .into_reader()
        .read_to_end(&mut body)
        .map_err(|e| RemoteError::Http(e.to_string()))?;
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_agent_caches_independently_per_host() {
        let mut tr = UreqTransport::new();
        assert!(tr.agents.is_empty());
        let _ = tr
            .https_agent("https://git.example.com/repo.git", None)
            .unwrap();
        let _ = tr
            .https_agent("https://cdn.example.net/pack.pack", None)
            .unwrap();
        let _ = tr
            .https_agent("https://GIT.EXAMPLE.COM/other.git", None)
            .unwrap();
        assert_eq!(
            tr.agents.len(),
            2,
            "distinct hosts must keep separate cached ureq::Agent entries"
        );
    }
}
