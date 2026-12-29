use super::dispatch::{maybe_gzip_response, write_http_response, write_http_response_full};
use super::{
    ActiveConnGuard, GIT_RECEIVE_PACK_TOTAL, GIT_UPLOAD_PACK_TOTAL, HTTP_ACTIVE_CONNECTIONS,
    HTTP_REQUESTS_TOTAL, KEEP_ALIVE_IDLE_SECS, LFS_BYTES_TOTAL, MAX_KEEP_ALIVE_REQUESTS,
    SERVER_START, ServeHttpOptions, check_cross_origin_write, check_server_readiness,
    max_http_body_bytes, max_http_body_timeout, max_http_header_timeout, metrics_authorized,
};
use crate::error::ServerError;
use crate::http::{HttpRequest, HttpResponse, handle_smart_http_auth_opts};
use arks_repo::Repository;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) fn send_fast_503(stream: &mut TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let resp = HttpResponse {
        status: 503,
        content_type: "text/plain; charset=utf-8".into(),
        body: b"Service Unavailable: max concurrent connections reached\n".to_vec(),
        www_authenticate: None,
        extra_headers: vec![("Retry-After".into(), "1".into())],
    };
    let _ = write_http_response(stream, &resp);
    let _ = stream.shutdown(std::net::Shutdown::Write);
}

fn send_fast_408_with_reason<S: HttpStream>(stream: &mut S, reason: &'static [u8]) {
    let resp = HttpResponse {
        status: 408,
        content_type: "text/plain; charset=utf-8".into(),
        body: reason.to_vec(),
        www_authenticate: None,
        extra_headers: Vec::new(),
    };
    let _ = write_http_response(stream, &resp);
    stream.shutdown_write();
}

fn send_fast_408<S: HttpStream>(stream: &mut S) {
    send_fast_408_with_reason(stream, b"Request Timeout: HTTP header deadline exceeded\n");
}

/// Read HTTP body bytes until `buf.len() >= total_needed` under a cumulative `body_timeout`
/// deadline so Slow-POST dribbles cannot hold worker threads indefinitely (`SEC-11`).
/// Returns `Ok(true)` when body reading finished (or peer closed), or `Ok(false)` on timeout.
pub(super) fn read_http_body_with_deadline<S: HttpStream>(
    stream: &mut S,
    buf: &mut Vec<u8>,
    tmp: &mut [u8],
    total_needed: usize,
    body_timeout: Duration,
) -> Result<bool, ServerError> {
    if buf.len() >= total_needed {
        return Ok(true);
    }
    let body_deadline = Instant::now() + body_timeout;
    while buf.len() < total_needed {
        let now = Instant::now();
        if now >= body_deadline {
            return Ok(false);
        }
        let rem = body_deadline
            .saturating_duration_since(now)
            .max(Duration::from_millis(1));
        stream.set_stream_read_timeout(rem);
        match stream.read(tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() < total_needed && Instant::now() >= body_deadline {
                    return Ok(false);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(false);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(true)
}

pub(super) trait HttpStream: Read + Write {
    fn set_stream_read_timeout(&mut self, timeout: Duration);
    fn shutdown_write(&mut self);
}

impl HttpStream for TcpStream {
    fn set_stream_read_timeout(&mut self, timeout: Duration) {
        let _ = self.set_read_timeout(Some(timeout));
    }
    fn shutdown_write(&mut self) {
        let _ = self.shutdown(std::net::Shutdown::Write);
    }
}

impl HttpStream for rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
    fn set_stream_read_timeout(&mut self, timeout: Duration) {
        let _ = self.sock.set_read_timeout(Some(timeout));
    }
    fn shutdown_write(&mut self) {
        let _ = self.sock.shutdown(std::net::Shutdown::Write);
    }
}

pub(super) fn handle_connection(
    mut stream: TcpStream,
    git_dir: &Path,
    opts: &ServeHttpOptions,
    _guard: ActiveConnGuard,
) -> Result<(), ServerError> {
    let _ = SERVER_START.get_or_init(Instant::now);
    // Listener is nonblocking; accepted sockets may inherit that on Windows.
    stream.set_nonblocking(false)?;
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(30)))?;
    let peer_ip = stream
        .peer_addr()
        .map(|a| a.ip())
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    if let Some(tls_cfg) = &opts.tls {
        let conn = rustls::ServerConnection::new(tls_cfg.clone())
            .map_err(|e| ServerError::Msg(format!("tls ServerConnection: {e}")))?;
        let mut tls = rustls::StreamOwned::new(conn, stream);
        // Complete handshake before HTTP parse.
        tls.conn
            .complete_io(&mut tls.sock)
            .map_err(|e| ServerError::Msg(format!("tls handshake: {e}")))?;
        handle_connection_io(&mut tls, Vec::new(), None, peer_ip, git_dir, opts)
    } else {
        handle_connection_io(&mut stream, Vec::new(), None, peer_ip, git_dir, opts)
    }
}

fn handle_connection_io<S: HttpStream>(
    stream: &mut S,
    initial_buf: Vec<u8>,
    first_deadline: Option<Instant>,
    peer_ip: std::net::IpAddr,
    git_dir: &Path,
    opts: &ServeHttpOptions,
) -> Result<(), ServerError> {
    let mut buf = if initial_buf.capacity() < 4096 {
        let mut b = Vec::with_capacity(4096);
        b.extend_from_slice(&initial_buf);
        b
    } else {
        initial_buf
    };
    let mut tmp = [0u8; 8192];
    let header_timeout = opts.header_timeout.unwrap_or_else(max_http_header_timeout);
    for req_idx in 0..MAX_KEEP_ALIVE_REQUESTS {
        let mut header_deadline = if req_idx == 0 {
            Some(first_deadline.unwrap_or_else(|| Instant::now() + header_timeout))
        } else {
            stream.set_stream_read_timeout(Duration::from_secs(KEEP_ALIVE_IDLE_SECS));
            None
        };
        let mut header_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
        // Read headers in O(N) by scanning only newly arrived bytes (plus 3-byte overlap),
        // bounded by a cumulative header deadline to defeat Slowloris dribbles.
        while header_end.is_none() {
            if let Some(dl) = header_deadline {
                let now = Instant::now();
                if now >= dl {
                    send_fast_408(stream);
                    return Ok(());
                }
                let rem = dl
                    .saturating_duration_since(now)
                    .max(Duration::from_millis(1));
                stream.set_stream_read_timeout(rem);
            }
            let prev_len = buf.len();
            match stream.read(&mut tmp) {
                Ok(0) => {
                    if req_idx > 0 && buf.is_empty() {
                        return Ok(());
                    }
                    break;
                }
                Ok(n) => {
                    if header_deadline.is_none() {
                        header_deadline = Some(Instant::now() + header_timeout);
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    let search_from = prev_len.saturating_sub(3);
                    if let Some(rel) = buf[search_from..].windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(search_from + rel);
                        break;
                    }
                    if buf.len() > 1024 * 1024 {
                        return Err(ServerError::Protocol("headers too large".into()));
                    }
                    if header_deadline.is_some_and(|dl| Instant::now() >= dl) {
                        send_fast_408(stream);
                        return Ok(());
                    }
                }
                Err(e)
                    if req_idx > 0
                        && buf.is_empty()
                        && matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::UnexpectedEof
                        ) =>
                {
                    return Ok(());
                }
                Err(e)
                    if header_deadline.is_some()
                        && matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                {
                    send_fast_408(stream);
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
        }
        let Some(header_end) = header_end else {
            if req_idx > 0 && buf.is_empty() {
                return Ok(());
            }
            return Err(ServerError::Protocol("incomplete headers".into()));
        };
        // Restore full body-streaming read timeout once HTTP headers are complete.
        stream.set_stream_read_timeout(Duration::from_secs(30));
        HTTP_REQUESTS_TOTAL.fetch_add(1, Ordering::Relaxed);
        let header_bytes = &buf[..header_end];
        let header_text = std::str::from_utf8(header_bytes)
            .map_err(|_| ServerError::Protocol("headers not utf-8".into()))?;
        let mut lines = header_text.split("\r\n");
        let request_line = lines
            .next()
            .ok_or_else(|| ServerError::Protocol("missing request line".into()))?;
        let mut parts = request_line.split_whitespace();
        let method = parts
            .next()
            .ok_or_else(|| ServerError::Protocol("bad request line".into()))?
            .to_string();
        let target = parts
            .next()
            .ok_or_else(|| ServerError::Protocol("bad request line".into()))?;
        let http_version = parts.next().unwrap_or("HTTP/1.1");
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p.to_string(), q.to_string()),
            None => (target.to_string(), String::new()),
        };
        let mut content_length_opt: Option<usize> = None;
        let mut has_transfer_encoding = false;
        let mut header_smuggle_error: Option<&'static str> = None;
        let mut expect_continue = false;
        let mut content_encoding = String::new();
        let mut connection_close = false;
        let mut connection_keep_alive = false;
        let mut git_protocol = None;
        let mut authorization = None;
        let mut destination = None;
        let mut lock_token = None;
        let mut host = None;
        let mut cookie = None;
        let mut origin = None;
        let mut forwarded_proto = None;
        let mut sec_fetch_site = None;
        let mut headers: Vec<(String, String)> = Vec::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                if !key.is_empty() && headers.len() < 128 {
                    headers.push((key.to_ascii_lowercase(), v.trim().to_string()));
                }
            }
            let lower = line.to_ascii_lowercase();
            if let Some(v) = lower.strip_prefix("content-length:") {
                match v.trim().parse::<usize>() {
                    Ok(parsed) => {
                        if let Some(prev) = content_length_opt {
                            if prev != parsed {
                                header_smuggle_error = Some("conflicting Content-Length headers");
                            }
                        } else {
                            content_length_opt = Some(parsed);
                        }
                    }
                    Err(_) => {
                        header_smuggle_error = Some("invalid Content-Length header");
                    }
                }
            }
            if lower.starts_with("transfer-encoding:") {
                has_transfer_encoding = true;
            }
            if let Some(v) = lower.strip_prefix("connection:") {
                if v.contains("close") {
                    connection_close = true;
                }
                if v.contains("keep-alive") {
                    connection_keep_alive = true;
                }
            }
            if lower.starts_with("host:")
                && let Some((_, v)) = line.split_once(':')
            {
                host = Some(v.trim().to_string());
            }
            if lower.starts_with("cookie:")
                && let Some((_, v)) = line.split_once(':')
            {
                cookie = Some(v.trim().to_string());
            }
            if lower.starts_with("origin:")
                && let Some((_, v)) = line.split_once(':')
            {
                origin = Some(v.trim().to_string());
            }
            if lower.starts_with("x-forwarded-proto:")
                && let Some((_, v)) = line.split_once(':')
            {
                forwarded_proto = Some(v.trim().to_string());
            }
            if lower.starts_with("sec-fetch-site:")
                && let Some((_, v)) = line.split_once(':')
            {
                sec_fetch_site = Some(v.trim().to_string());
            }
            if lower.starts_with("expect:") && lower.contains("100-continue") {
                // git/curl POST often waits for 100 before sending the pack body
                // (gitprotocol-http / HTTP/1.1). Without this, clients see empty replies.
                expect_continue = true;
            }
            if let Some(v) = lower.strip_prefix("content-encoding:") {
                content_encoding = v.trim().to_string();
            }
            // gitprotocol-v2: clients send `Git-Protocol: version=2`.
            if lower.starts_with("git-protocol:")
                && let Some((_, v)) = line.split_once(':')
            {
                git_protocol = Some(v.trim().to_string());
            }
            if lower.starts_with("authorization:")
                && let Some((_, v)) = line.split_once(':')
            {
                authorization = Some(v.trim().to_string());
            }
            // WebDAV (RFC 4918) — dumb HTTP push (git-http-push).
            if lower.starts_with("destination:")
                && let Some((_, v)) = line.split_once(':')
            {
                destination = Some(v.trim().to_string());
            }
            if lower.starts_with("lock-token:")
                && let Some((_, v)) = line.split_once(':')
            {
                lock_token = Some(v.trim().to_string());
            }
            if lower.starts_with("if:") && lock_token.is_none() {
                // git-http-push sends `If: (<opaquelocktoken:…>)` with the lock.
                if let Some((_, v)) = line.split_once(':') {
                    let v = v.trim();
                    if let Some(start) = v.find("opaquelocktoken:") {
                        let rest = &v[start..];
                        let end = rest
                            .find(|c: char| c == ')' || c == '>' || c.is_whitespace())
                            .unwrap_or(rest.len());
                        lock_token = Some(rest[..end].to_string());
                    }
                }
            }
        }
        if header_smuggle_error.is_none() && has_transfer_encoding && content_length_opt.is_some() {
            header_smuggle_error = Some("ambiguous Transfer-Encoding and Content-Length headers");
        }
        if let Some(reason) = header_smuggle_error {
            let resp = HttpResponse {
                status: 400,
                content_type: "text/plain; charset=utf-8".into(),
                body: format!("Bad Request: {reason}\n").into_bytes(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            };
            return write_http_response(stream, &resp);
        }
        let content_length = content_length_opt.unwrap_or(0);
        let want_keep_alive = if http_version.eq_ignore_ascii_case("HTTP/1.0") {
            connection_keep_alive && !connection_close
        } else {
            !connection_close
        };
        let keep_alive_rem = if want_keep_alive && req_idx + 1 < MAX_KEEP_ALIVE_REQUESTS {
            Some(MAX_KEEP_ALIVE_REQUESTS - req_idx - 1)
        } else {
            None
        };
        let body_start = header_end + 4;
        let is_head = method == "HEAD";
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
            buf.drain(..body_start.min(buf.len()));
            write_http_response_full(stream, &resp, opts.tls.is_some(), keep_alive_rem, is_head)?;
            if keep_alive_rem.is_some() {
                continue;
            }
            return Ok(());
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
            buf.drain(..body_start.min(buf.len()));
            write_http_response_full(stream, &resp, opts.tls.is_some(), keep_alive_rem, is_head)?;
            if keep_alive_rem.is_some() {
                continue;
            }
            return Ok(());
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
            buf.drain(..body_start.min(buf.len()));
            write_http_response_full(stream, &resp, opts.tls.is_some(), keep_alive_rem, is_head)?;
            if keep_alive_rem.is_some() {
                continue;
            }
            return Ok(());
        }
        let max_body = max_http_body_bytes();
        if content_length > max_body {
            let resp = HttpResponse {
                status: 413,
                content_type: "text/plain; charset=utf-8".into(),
                body: format!("Payload Too Large (max {max_body} bytes)\n").into_bytes(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            };
            return write_http_response(stream, &resp);
        }
        if expect_continue && content_length > 0 {
            if let Some(cfg) = &opts.basic_auth
                && !cfg.check_authorization(authorization.as_deref())
            {
                let resp = HttpResponse {
                    status: 401,
                    content_type: "text/plain; charset=utf-8".into(),
                    body: b"unauthorized\n".to_vec(),
                    www_authenticate: Some(cfg.challenge_header()),
                    extra_headers: Vec::new(),
                };
                return write_http_response(stream, &resp);
            }
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            stream.flush()?;
        }
        let total_needed = body_start.saturating_add(content_length);
        if !read_http_body_with_deadline(
            stream,
            &mut buf,
            &mut tmp,
            total_needed,
            max_http_body_timeout(),
        )? {
            send_fast_408_with_reason(stream, b"Request Timeout: HTTP body deadline exceeded\n");
            return Ok(());
        }
        let avail_end = total_needed.min(buf.len());
        let mut body = buf[body_start..avail_end].to_vec();
        buf.drain(..avail_end);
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
            decoder
                .take((max_body as u64).saturating_add(1))
                .read_to_end(&mut decoded)
                .map_err(|e| ServerError::Protocol(format!("gzip body: {e}")))?;
            if decoded.len() > max_body {
                let resp = HttpResponse {
                    status: 413,
                    content_type: "text/plain; charset=utf-8".into(),
                    body: format!(
                        "Payload Too Large (decompressed exceeds max {max_body} bytes)\n"
                    )
                    .into_bytes(),
                    www_authenticate: None,
                    extra_headers: Vec::new(),
                };
                return write_http_response(stream, &resp);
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
        let effective_proto = resolved.proto.or_else(|| {
            if opts.tls.is_some() {
                Some("https".into())
            } else {
                None
            }
        });
        let _ = forwarded_proto;

        let mut req = HttpRequest {
            method,
            path: path.clone(),
            repo_path: String::new(),
            query: query.clone(),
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
        // Enforce operator `--basic-auth` BEFORE `opts.pages` on BOTH single-repo and
        // multi-repo modes so Web UI, REST API, and Git RPC are uniformly gated
        // (`/healthz`, `/readyz`, `/metrics` were already served above).
        if req.path.contains("/git-upload-pack") {
            GIT_UPLOAD_PACK_TOTAL.fetch_add(1, Ordering::Relaxed);
        } else if req.path.contains("/git-receive-pack") {
            GIT_RECEIVE_PACK_TOTAL.fetch_add(1, Ordering::Relaxed);
        } else if is_lfs {
            LFS_BYTES_TOTAL.fetch_add(req.body.len() as u64, Ordering::Relaxed);
        }
        let resp = if let Some(gh) = &opts.github_app_webhook
            && req.path == gh.config.webhook_path
        {
            crate::github_app_webhook::handle_github_app_webhook(
                gh,
                &req.method,
                &req.headers,
                &req.body,
            )
        } else if let Some(cfg) = &opts.basic_auth
            && !cfg.check_authorization(req.authorization.as_deref())
            && !crate::lfs_ssh::has_ssh_lfs_header(&req, git_dir, opts.multi_repo_root)
        {
            HttpResponse {
                status: 401,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"unauthorized\n".to_vec(),
                www_authenticate: Some(cfg.challenge_header()),
                extra_headers: Vec::new(),
            }
        } else if let Some(forbidden) = check_cross_origin_write(opts, &req) {
            forbidden
        } else if opts.multi_repo_root {
            match opts.pages.as_ref().and_then(|p| p(&req)) {
                Some(r) => r,
                None => HttpResponse {
                    status: 404,
                    content_type: "text/plain; charset=utf-8".into(),
                    body: b"repository or path not found\n".to_vec(),
                    www_authenticate: None,
                    extra_headers: Vec::new(),
                },
            }
        } else {
            let mut repo =
                Repository::open(git_dir).map_err(|e| ServerError::Msg(e.to_string()))?;
            // dumb_only: strip service= so discovery uses dumb info/refs (smart clients fall back).
            if opts.dumb_only
                && (req.path.ends_with("info/refs") || req.path.ends_with("/info/refs"))
            {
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
                    pages(&req)
                }
                _ => None,
            };
            let scheme = if req.is_https() || opts.tls.is_some() {
                "https"
            } else {
                "http"
            };
            let is_dav_write = crate::dav::is_dav_method(&req.method)
                && !req.method.eq_ignore_ascii_case("PROPFIND");
            let is_git_write = req.path.contains("/git-receive-pack")
                || (req.path.contains("/info/refs") && req.query.contains("git-receive-pack"))
                || (req.path.contains("/info/lfs/") && req.method.eq_ignore_ascii_case("PUT"))
                || (req.path.contains("/info/lfs/locks")
                    && req.method.eq_ignore_ascii_case("POST"))
                || is_dav_write;
            let auth_denied = if page.is_none() && opts.basic_auth.is_none() {
                crate::web_ui::check_git_http_auth(git_dir, &req, is_git_write).err()
            } else {
                None
            };
            let lfs_lock_resp = if page.is_none()
                && auth_denied.is_none()
                && !opts.disable_lfs
                && req.path.contains("/info/lfs/locks")
            {
                let store = crate::web_ui::store::ForgeStore::load_shared(git_dir);
                let actor = crate::web_ui::auth_api::resolve_actor(&store, &req);
                let actor_ref = actor.as_ref().map(|(u, r)| (u.as_str(), r.as_str()));
                crate::lfs_locks::handle_lfs_locks(git_dir, &req, actor_ref)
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
                        &req,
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
                        "arks serve-http error path={path} body_len={} : {msg}",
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
        };
        let mut resp = resp;
        let trace = crate::ops::RequestTrace::from_request(&req);
        trace.attach_headers(&mut resp);
        if !is_head {
            maybe_gzip_response(&mut resp, &req);
        }
        crate::ops::maybe_emit_json_access_log(&trace, &req, resp.status, 0);
        let keep_alive = if matches!(resp.status, 408 | 413 | 503) {
            None
        } else {
            keep_alive_rem
        };
        write_http_response_full(stream, &resp, req.is_https(), keep_alive, is_head)?;
        if keep_alive.is_none() {
            return Ok(());
        }
    }
    Ok(())
}
