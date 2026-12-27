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
use std::io::Read;
use std::time::Duration;

pub struct UreqTransport {
    /// Built lazily on first `https://` exchange only.
    agent: Option<ureq::Agent>,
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
            agent: None,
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

    /// Built on first `https://` exchange with the shared CA + proxy policy
    /// ([[sot:root/cloud-agent-dropin]] §T).
    fn https_agent(
        &mut self,
        url: &str,
        proxy: Option<&Proxy>,
    ) -> Result<&ureq::Agent, RemoteError> {
        if self.agent.is_none() {
            let base = ureq::AgentBuilder::new()
                .redirects(0)
                .timeout_connect(Duration::from_secs(15))
                .timeout_read(Duration::from_secs(120))
                .timeout_write(Duration::from_secs(120))
                .user_agent("arks/0.0.0");
            let mut policy = arks_net::HttpsPolicy::from_environment();
            if let Some(proxy) = proxy.filter(|p| p.kind != ProxyKind::Http) {
                return Err(unknown_kind(proxy, "https"));
            }
            policy.proxy = proxy.map(Proxy::address);
            policy.no_proxy.clear();
            let builder = policy
                .apply(base, arks_net::url_host(url))
                .map_err(RemoteError::Http)?;
            self.agent = Some(builder.build());
        }
        Ok(self.agent.as_ref().expect("agent built above"))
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
        // Any method: a push to a WebDAV server also needs `LOCK`, `MKCOL` and others.
        let mut call = agent.request(&request.method, url);
        for (name, value) in &request.headers {
            call = call.set(name, value);
        }
        for (name, value) in &extra_headers {
            call = call.set(name, value);
        }
        if let Some(auth) = effective_auth {
            call = call.set("Authorization", auth);
        }
        let result =
            if matches!(request.method.as_str(), "POST" | "PUT") || !request.body.is_empty() {
                call.send_bytes(&request.body)
            } else {
                call.call()
            };
        match result {
            Ok(response) => read_ureq_response(response),
            Err(ureq::Error::Status(code, response)) => {
                let mut snippet = String::new();
                let _ = response
                    .into_reader()
                    .take(512)
                    .read_to_string(&mut snippet);
                Err(RemoteError::Http(format!("HTTP {code}: {snippet}")))
            }
            Err(err) => Err(RemoteError::Http(err.to_string())),
        }
    }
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

fn read_ureq_response(response: ureq::Response) -> Result<HttpResponse, RemoteError> {
    let status = response.status();
    let mut headers = Vec::new();
    if let Some(cl) = response.header("content-length") {
        headers.push(("content-length".into(), cl.to_string()));
    }
    if let Some(ct) = response.header("content-type") {
        headers.push(("content-type".into(), ct.to_string()));
    }
    if let Some(tok) = response.header("lock-token") {
        headers.push(("lock-token".into(), tok.to_string()));
    }
    let mut body = Vec::new();
    response
        .into_reader()
        .read_to_end(&mut body)
        .map_err(|e| RemoteError::Http(e.to_string()))?;
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}
