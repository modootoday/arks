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
use crate::transport::{HttpRequest, HttpResponse, Transport};
use crate::url::prepare_url_with_source;
use std::collections::HashMap;
use std::io::{IoSlice, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub struct UreqTransport {
    /// Agents built lazily and cached by normalized `(host, proxy)` so distinct hosts
    /// (e.g. Git server vs external `packfile-uris` CDN) honor `no_proxy` independently.
    agents: HashMap<(String, Option<String>), ureq::Agent>,
    source: CredentialSource,
    discovered: bool,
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
    fn https_agent(&mut self, url: &str) -> Result<&ureq::Agent, RemoteError> {
        let host = arks_net::url_host(url).to_ascii_lowercase();
        let policy = arks_net::HttpsPolicy::from_environment();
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
    /// Peer negotiated HTTP/1.1 or an HTTP proxy is configured; retry via `ureq` HTTP/1.1.
    FallbackToHttp1 {
        force_ureq: bool,
    },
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
        let mut force_ureq = false;
        if wants_http2(url) {
            match exchange_http2(request, url, effective_auth, &extra_headers) {
                Ok(resp) => return Ok(resp),
                Err(H2ExchangeError::FallbackToHttp1 { force_ureq: u }) => {
                    force_ureq = u;
                }
                Err(H2ExchangeError::Fatal(err)) => return Err(err),
            }
        }
        if url.starts_with("http://") && !force_ureq {
            return exchange_cleartext(request, url, effective_auth, &extra_headers);
        }
        let agent = self.https_agent(url)?;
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
    let policy = arks_net::HttpsPolicy::from_environment();
    let resp = match arks_net::h2::h2_request_over_tcp_or_tls(
        url,
        &policy,
        &request.method,
        &headers,
        &request.body,
    ) {
        Ok(r) => r,
        Err(err) if arks_net::h2::is_h2_fallback_error(&err) => {
            let force_ureq = err.starts_with(arks_net::h2::H2_FALLBACK_PROXY_PREFIX)
                || url.starts_with("https://");
            return Err(H2ExchangeError::FallbackToHttp1 { force_ureq });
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

/// One TCP connect per request — CGI peers close after each response.
fn exchange_cleartext(
    request: &HttpRequest,
    url: &str,
    authorization: Option<&str>,
    extra_headers: &[(String, String)],
) -> Result<HttpResponse, RemoteError> {
    let (host, port, path_query) = split_http_url(url)?;
    let mut stream = loop {
        match TcpStream::connect((host.as_str(), port)) {
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            res => {
                break res.map_err(|e| {
                    RemoteError::Http(format!(
                        "connect {}: {e}",
                        arks_net::ipv6::format_host_port(&host, port)
                    ))
                })?;
            }
        }
    };
    stream
        .set_nodelay(true)
        .map_err(|e| RemoteError::Http(e.to_string()))?;
    tune_cleartext_socket(&stream);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
    write_http_request(
        &mut stream,
        request,
        &path_query,
        &host,
        port,
        authorization,
        extra_headers,
    )?;
    read_http_response(&mut stream)
}

/// Loopback CGI (Linux clean-room): larger RCVBUF absorbs upload-pack in fewer
/// reads; QUICKACK cuts delayed-ACK stalls on info/refs → upload-pack RTs.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)] // setsockopt for SOL_SOCKET / TCP_QUICKACK only.
fn tune_cleartext_socket(stream: &TcpStream) {
    use std::os::fd::AsRawFd;
    let fd = stream.as_raw_fd();
    let buf: libc::c_int = 512 * 1024;
    let on: libc::c_int = 1;
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&buf as *const libc::c_int).cast(),
            std::mem::size_of_val(&buf) as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&buf as *const libc::c_int).cast(),
            std::mem::size_of_val(&buf) as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_QUICKACK,
            (&on as *const libc::c_int).cast(),
            std::mem::size_of_val(&on) as libc::socklen_t,
        );
    }
}

#[cfg(not(target_os = "linux"))]
fn tune_cleartext_socket(_stream: &TcpStream) {}

fn split_http_url(url: &str) -> Result<(String, u16, String), RemoteError> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| RemoteError::Http(format!("not http:// URL: {url}")))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    let (host, port_opt) = arks_net::ipv6::parse_authority_host_port(host_port)
        .map_err(|e| RemoteError::Http(format!("{e} in {url}")))?;
    let port = port_opt.unwrap_or(80);
    let path_query = if path.is_empty() {
        "/".to_string()
    } else {
        path.to_string()
    };
    Ok((host, port, path_query))
}

fn write_http_request(
    stream: &mut TcpStream,
    request: &HttpRequest,
    path_query: &str,
    host: &str,
    port: u16,
    authorization: Option<&str>,
    extra_headers: &[(String, String)],
) -> Result<(), RemoteError> {
    // Headers only — do not copy the POST body into the header buffer.
    let mut hdr = Vec::with_capacity(256);
    hdr.extend_from_slice(request.method.as_bytes());
    hdr.push(b' ');
    hdr.extend_from_slice(path_query.as_bytes());
    hdr.extend_from_slice(b" HTTP/1.1\r\nHost: ");
    let host_header = arks_net::ipv6::format_http_host_header(host, Some(port), 80);
    hdr.extend_from_slice(host_header.as_bytes());
    // Explicit close: matches git http-backend CGI; avoids half-closed reuse.
    hdr.extend_from_slice(b"\r\nUser-Agent: arks/0.0.0\r\nConnection: close\r\n");
    for (name, value) in &request.headers {
        hdr.extend_from_slice(name.as_bytes());
        hdr.extend_from_slice(b": ");
        hdr.extend_from_slice(value.as_bytes());
        hdr.extend_from_slice(b"\r\n");
    }
    for (name, value) in extra_headers {
        hdr.extend_from_slice(name.as_bytes());
        hdr.extend_from_slice(b": ");
        hdr.extend_from_slice(value.as_bytes());
        hdr.extend_from_slice(b"\r\n");
    }
    if let Some(auth) = authorization {
        hdr.extend_from_slice(b"Authorization: ");
        hdr.extend_from_slice(auth.as_bytes());
        hdr.extend_from_slice(b"\r\n");
    }
    if request.method == "POST" || !request.body.is_empty() {
        hdr.extend_from_slice(b"Content-Length: ");
        let mut len_buf = [0u8; 20];
        hdr.extend_from_slice(write_decimal_usize(request.body.len(), &mut len_buf));
        hdr.extend_from_slice(b"\r\n");
    }
    hdr.extend_from_slice(b"\r\n");
    if request.body.is_empty() {
        stream
            .write_all(&hdr)
            .map_err(|e| RemoteError::Http(e.to_string()))?;
        return Ok(());
    }
    // One syscall for headers+POST body when the kernel accepts both (loopback).
    let bufs = [IoSlice::new(&hdr), IoSlice::new(&request.body)];
    match write_vectored_retry_eintr(stream, &bufs) {
        Ok(n) if n == hdr.len() + request.body.len() => Ok(()),
        Ok(n) if n >= hdr.len() => stream
            .write_all(&request.body[n - hdr.len()..])
            .map_err(|e| RemoteError::Http(e.to_string())),
        Ok(n) => {
            stream
                .write_all(&hdr[n..])
                .map_err(|e| RemoteError::Http(e.to_string()))?;
            stream
                .write_all(&request.body)
                .map_err(|e| RemoteError::Http(e.to_string()))
        }
        Err(e) => Err(RemoteError::Http(e.to_string())),
    }
}

fn read_retry_eintr<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    loop {
        match reader.read(buf) {
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

fn write_vectored_retry_eintr<W: Write>(
    writer: &mut W,
    bufs: &[IoSlice<'_>],
) -> std::io::Result<usize> {
    loop {
        match writer.write_vectored(bufs) {
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

fn write_decimal_usize(mut n: usize, buf: &mut [u8; 20]) -> &[u8] {
    if n == 0 {
        buf[19] = b'0';
        return &buf[19..];
    }
    let mut i = 20;
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    &buf[i..]
}

fn read_http_response<R: Read>(stream: &mut R) -> Result<HttpResponse, RemoteError> {
    // Headers: 8KiB stack (info/refs stays cheap). Large Content-Length bodies
    // (upload-pack PACK) switch to one 64KiB heap scratch — fewer syscalls
    // without zero-taxing the small advertisement round-trip.
    let mut tmp = [0u8; 8192];
    let mut buf = Vec::with_capacity(8192);
    let header_end;
    loop {
        let n = read_retry_eintr(stream, &mut tmp).map_err(|e| RemoteError::Http(e.to_string()))?;
        if n == 0 {
            return Err(RemoteError::Http("cleartext EOF before headers".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_header_end(&buf) {
            header_end = pos;
            break;
        }
        if buf.len() > 1024 * 1024 {
            return Err(RemoteError::Http("cleartext headers too large".into()));
        }
    }
    let (status, content_length, is_chunked, content_type, lock_token) =
        parse_cleartext_headers(&buf[..header_end])?;
    // Build the body Vec directly — Vec::split_off allocates+copies the whole
    // upload-pack PACK (multi-MB on J-CLONE-LOCAL).
    let body = if is_chunked {
        read_chunked_body(stream, &buf[header_end..])?
    } else if let Some(len) = content_length {
        let mut body = Vec::with_capacity(len.min(64 * 1024));
        let already = &buf[header_end..];
        let take = already.len().min(len);
        body.extend_from_slice(&already[..take]);
        if len > 16 * 1024 {
            let mut big = vec![0u8; 64 * 1024];
            while body.len() < len {
                let n = read_retry_eintr(stream, &mut big)
                    .map_err(|e| RemoteError::Http(e.to_string()))?;
                if n == 0 {
                    break;
                }
                let room = len - body.len();
                body.extend_from_slice(&big[..n.min(room)]);
            }
        } else {
            while body.len() < len {
                let n = read_retry_eintr(stream, &mut tmp)
                    .map_err(|e| RemoteError::Http(e.to_string()))?;
                if n == 0 {
                    break;
                }
                let room = len - body.len();
                body.extend_from_slice(&tmp[..n.min(room)]);
            }
        }
        body.truncate(len);
        body
    } else {
        let mut body = buf.split_off(header_end);
        loop {
            let n =
                read_retry_eintr(stream, &mut tmp).map_err(|e| RemoteError::Http(e.to_string()))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body
    };
    if !(200..300).contains(&status) {
        let snippet = String::from_utf8_lossy(&body[..body.len().min(512)]);
        return Err(RemoteError::Http(format!("HTTP {status}: {snippet}")));
    }
    let mut headers = Vec::new();
    if let Some(len) = content_length {
        headers.push(("content-length".into(), len.to_string()));
    }
    if let Some(ct) = content_type {
        headers.push(("content-type".into(), ct));
    }
    if let Some(tok) = lock_token {
        headers.push(("lock-token".into(), tok));
    }
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn read_crlf_line<R: Read>(
    stream: &mut R,
    pending: &mut Vec<u8>,
    cursor: &mut usize,
    scratch: &mut [u8],
) -> Result<Vec<u8>, RemoteError> {
    loop {
        if let Some(rel) = pending[*cursor..].windows(2).position(|w| w == b"\r\n") {
            let line = pending[*cursor..*cursor + rel].to_vec();
            *cursor += rel + 2;
            if *cursor > 4096 && *cursor == pending.len() {
                pending.clear();
                *cursor = 0;
            }
            return Ok(line);
        }
        if pending.len() - *cursor > 16 * 1024 {
            return Err(RemoteError::Http("chunked header line too large".into()));
        }
        if *cursor > 4096 {
            pending.drain(..*cursor);
            *cursor = 0;
        }
        let n = read_retry_eintr(stream, scratch).map_err(|e| RemoteError::Http(e.to_string()))?;
        if n == 0 {
            return Err(RemoteError::Http(
                "unexpected EOF in chunked HTTP response".into(),
            ));
        }
        pending.extend_from_slice(&scratch[..n]);
    }
}

fn read_chunked_body<R: Read>(stream: &mut R, initial: &[u8]) -> Result<Vec<u8>, RemoteError> {
    let mut pending = initial.to_vec();
    let mut cursor = 0usize;
    let mut out = Vec::new();
    let mut scratch = [0u8; 8192];
    let mut big_scratch: Option<Vec<u8>> = None;

    loop {
        let line_bytes = read_crlf_line(stream, &mut pending, &mut cursor, &mut scratch)?;
        let line = std::str::from_utf8(&line_bytes)
            .map_err(|_| RemoteError::Http("non-UTF-8 chunk size line".into()))?;
        let size_hex = line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| RemoteError::Http(format!("invalid chunk size: {size_hex:?}")))?;
        if chunk_size == 0 {
            loop {
                let trailer = read_crlf_line(stream, &mut pending, &mut cursor, &mut scratch)?;
                if trailer.is_empty() {
                    break;
                }
            }
            return Ok(out);
        }

        out.reserve(chunk_size.min(64 * 1024));
        let avail = pending.len() - cursor;
        let take = avail.min(chunk_size);
        out.extend_from_slice(&pending[cursor..cursor + take]);
        cursor += take;
        let mut remaining = chunk_size - take;
        if remaining > 0 {
            pending.clear();
            cursor = 0;
            let buf: &mut [u8] = if remaining > 16 * 1024 {
                big_scratch
                    .get_or_insert_with(|| vec![0u8; 64 * 1024])
                    .as_mut_slice()
            } else {
                &mut scratch[..]
            };
            while remaining > 0 {
                let n =
                    read_retry_eintr(stream, buf).map_err(|e| RemoteError::Http(e.to_string()))?;
                if n == 0 {
                    return Err(RemoteError::Http(
                        "unexpected EOF while reading chunk data".into(),
                    ));
                }
                let copy = n.min(remaining);
                out.extend_from_slice(&buf[..copy]);
                remaining -= copy;
                if copy < n {
                    pending.extend_from_slice(&buf[copy..n]);
                }
            }
        }

        while pending.len() - cursor < 2 {
            let n = read_retry_eintr(stream, &mut scratch)
                .map_err(|e| RemoteError::Http(e.to_string()))?;
            if n == 0 {
                return Err(RemoteError::Http(
                    "unexpected EOF before chunk CRLF terminator".into(),
                ));
            }
            pending.extend_from_slice(&scratch[..n]);
        }
        if &pending[cursor..cursor + 2] != b"\r\n" {
            return Err(RemoteError::Http(
                "missing CRLF terminator after HTTP chunk".into(),
            ));
        }
        cursor += 2;
        if cursor > 4096 && cursor == pending.len() {
            pending.clear();
            cursor = 0;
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

type CleartextHeaders = (u16, Option<usize>, bool, Option<String>, Option<String>);

fn parse_cleartext_headers(header_bytes: &[u8]) -> Result<CleartextHeaders, RemoteError> {
    let header_text = String::from_utf8_lossy(header_bytes);
    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let mut content_length = None;
    let mut is_chunked = false;
    let mut content_type = None;
    let mut lock_token = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = match line.split_once(':') {
            Some(pair) => pair,
            None => continue,
        };
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if value
                .split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
            {
                is_chunked = true;
            }
        } else if name.eq_ignore_ascii_case("content-type") {
            content_type = Some(value.trim().to_string());
        } else if name.eq_ignore_ascii_case("lock-token") {
            lock_token = Some(value.trim().to_string());
        }
    }
    Ok((status, content_length, is_chunked, content_type, lock_token))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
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
mod eintr_tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    struct FlakyReader<'a> {
        chunks: Vec<&'a [u8]>,
        idx: usize,
        interrupt_next: bool,
    }

    impl Read for FlakyReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.interrupt_next {
                self.interrupt_next = false;
                return Err(Error::new(ErrorKind::Interrupted, "EINTR"));
            }
            if self.idx >= self.chunks.len() {
                return Ok(0);
            }
            self.interrupt_next = true;
            let src = self.chunks[self.idx];
            self.idx += 1;
            let n = src.len().min(buf.len());
            buf[..n].copy_from_slice(&src[..n]);
            Ok(n)
        }
    }

    struct FlakyWriter {
        interrupts_left: usize,
        written: Vec<u8>,
    }

    impl Write for FlakyWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> std::io::Result<usize> {
            if self.interrupts_left > 0 {
                self.interrupts_left -= 1;
                return Err(Error::new(ErrorKind::Interrupted, "EINTR"));
            }
            let mut total = 0;
            for b in bufs {
                self.written.extend_from_slice(b);
                total += b.len();
            }
            Ok(total)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn cleartext_http_read_and_write_vectored_retry_on_eintr() {
        let mut reader = FlakyReader {
            chunks: vec![
                b"HTTP/1.1 200 OK\r\nContent-Length: ",
                b"5\r\nContent-Type: text/plain\r\n\r\n",
                b"he",
                b"llo",
            ],
            idx: 0,
            interrupt_next: true,
        };
        let resp = read_http_response(&mut reader).expect("must recover from EINTR");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"hello");

        let mut writer = FlakyWriter {
            interrupts_left: 2,
            written: Vec::new(),
        };
        let bufs = [IoSlice::new(b"HDR\r\n\r\n"), IoSlice::new(b"BODY")];
        let n = write_vectored_retry_eintr(&mut writer, &bufs).expect("retry write_vectored");
        assert_eq!(n, 11);
        assert_eq!(writer.written, b"HDR\r\n\r\nBODY");
    }

    #[test]
    fn cleartext_http_chunked_response_streams_across_eintr_splits() {
        let mut reader = FlakyReader {
            chunks: vec![
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: application/x-git-upload-pack-result\r\n\r\n",
                b"5;ext=1\r\nhe",
                b"llo\r\n",
                b"6\r\n world\r\n",
                b"0\r\nX-Trailer: ok\r\n\r\n",
            ],
            idx: 0,
            interrupt_next: true,
        };
        let resp = read_http_response(&mut reader).expect("chunked response must decode");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"hello world");
    }

    #[test]
    fn split_http_url_accepts_ipv6_literals() {
        let (host, port, path) = split_http_url("http://[::1]:8080/repo.git/info/refs").unwrap();
        assert_eq!(host, "::1");
        assert_eq!(port, 8080);
        assert_eq!(path, "/repo.git/info/refs");

        let (host2, port2, path2) = split_http_url("http://[2001:db8::1]/r.git").unwrap();
        assert_eq!(host2, "2001:db8::1");
        assert_eq!(port2, 80);
        assert_eq!(path2, "/r.git");
    }

    #[test]
    fn untrusted_content_length_and_chunk_size_do_not_panic_on_overflow() {
        let mut huge_cl = std::io::Cursor::new(
            b"HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551615\r\n\r\nhi".as_slice(),
        );
        let resp = read_http_response(&mut huge_cl).expect("capped Content-Length must not panic");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"hi");

        let mut huge_chunk = std::io::Cursor::new(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nhi"
                .as_slice(),
        );
        let err = read_http_response(&mut huge_chunk)
            .expect_err("truncated huge chunk must error cleanly without panic");
        assert!(matches!(err, RemoteError::Http(_)));
    }

    #[test]
    fn https_agent_caches_independently_per_host() {
        let mut tr = UreqTransport::new();
        assert!(tr.agents.is_empty());
        let _ = tr.https_agent("https://git.example.com/repo.git").unwrap();
        let _ = tr.https_agent("https://cdn.example.net/pack.pack").unwrap();
        let _ = tr.https_agent("https://GIT.EXAMPLE.COM/other.git").unwrap();
        assert_eq!(
            tr.agents.len(),
            2,
            "distinct hosts must keep separate cached ureq::Agent entries"
        );
    }
}
