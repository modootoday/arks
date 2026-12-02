use super::dispatch::{
    ParsedRequest, dispatch_parsed_request, serve_h2_stream, write_http_response,
    write_http_response_full,
};
use super::{
    ActiveConnGuard, HTTP_REQUESTS_TOTAL, KEEP_ALIVE_IDLE_SECS, MAX_KEEP_ALIVE_REQUESTS,
    SERVER_START, ServeHttpOptions, max_http_body_bytes, max_http_body_timeout,
    max_http_header_timeout,
};
use crate::error::ServerError;
use crate::http::HttpResponse;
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

struct PrefixedStream<S> {
    prefix: Vec<u8>,
    pos: usize,
    inner: S,
}

impl<S> PrefixedStream<S> {
    fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            pos: 0,
            inner,
        }
    }
}

impl<S: Read> Read for PrefixedStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos < self.prefix.len() {
            let rem = &self.prefix[self.pos..];
            let n = rem.len().min(buf.len());
            buf[..n].copy_from_slice(&rem[..n]);
            self.pos += n;
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

impl<S: Write> Write for PrefixedStream<S> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

enum CleartextSniff {
    H2c(Vec<u8>),
    Http1(Vec<u8>, Instant),
    TimedOut,
    EmptyEof,
}

fn sniff_cleartext_protocol(
    stream: &mut TcpStream,
    header_timeout: Duration,
) -> Result<CleartextSniff, ServerError> {
    let deadline = Instant::now() + header_timeout;
    let mut prefix = Vec::with_capacity(64);
    let mut tmp = [0u8; 256];
    let h2_preface = arks_net::h2::H2_PREFACE;
    loop {
        let now = Instant::now();
        if now >= deadline {
            send_fast_408(stream);
            return Ok(CleartextSniff::TimedOut);
        }
        let rem = deadline
            .saturating_duration_since(now)
            .max(Duration::from_millis(1));
        stream.set_stream_read_timeout(rem);
        match stream.read(&mut tmp) {
            Ok(0) => {
                if prefix.is_empty() {
                    return Ok(CleartextSniff::EmptyEof);
                }
                return Ok(CleartextSniff::Http1(prefix, deadline));
            }
            Ok(n) => {
                prefix.extend_from_slice(&tmp[..n]);
                let check_len = prefix.len().min(h2_preface.len());
                if prefix[..check_len] != h2_preface[..check_len] {
                    return Ok(CleartextSniff::Http1(prefix, deadline));
                }
                if prefix.len() >= h2_preface.len() {
                    return Ok(CleartextSniff::H2c(prefix));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                send_fast_408(stream);
                return Ok(CleartextSniff::TimedOut);
            }
            Err(e) => return Err(e.into()),
        }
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
        if tls.conn.alpn_protocol() == Some(b"h2".as_slice()) {
            return serve_h2_stream(tls, peer_ip, true, git_dir, opts);
        }
        handle_connection_io_with_initial(&mut tls, Vec::new(), None, peer_ip, git_dir, opts)
    } else {
        let header_timeout = opts.header_timeout.unwrap_or_else(max_http_header_timeout);
        match sniff_cleartext_protocol(&mut stream, header_timeout)? {
            CleartextSniff::H2c(prefix) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                serve_h2_stream(
                    PrefixedStream::new(prefix, stream),
                    peer_ip,
                    false,
                    git_dir,
                    opts,
                )
            }
            CleartextSniff::Http1(prefix, deadline) => handle_connection_io_with_initial(
                &mut stream,
                prefix,
                Some(deadline),
                peer_ip,
                git_dir,
                opts,
            ),
            CleartextSniff::TimedOut | CleartextSniff::EmptyEof => Ok(()),
        }
    }
}

enum ChunkedReadOutcome {
    Complete(Vec<u8>),
    PayloadTooLarge,
    TimedOut,
}

fn read_chunked_request_body<S: HttpStream>(
    stream: &mut S,
    buf: &mut Vec<u8>,
    body_start: usize,
    tmp: &mut [u8],
    max_body: usize,
    body_timeout: Duration,
) -> Result<ChunkedReadOutcome, ServerError> {
    buf.drain(..body_start.min(buf.len()));
    let deadline = Instant::now() + body_timeout;
    let mut cursor = 0usize;
    let mut out = Vec::new();

    let read_more =
        |stream: &mut S, buf: &mut Vec<u8>, tmp: &mut [u8]| -> Result<Option<usize>, ServerError> {
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let rem = deadline
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            stream.set_stream_read_timeout(rem);
            match stream.read(tmp) {
                Ok(0) => Err(ServerError::Protocol(
                    "unexpected EOF in chunked HTTP request body".into(),
                )),
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    Ok(Some(n))
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(Some(0)),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    Ok(None)
                }
                Err(e) => Err(e.into()),
            }
        };

    loop {
        // Read chunk size line up to CRLF.
        let crlf_rel = loop {
            if let Some(pos) = buf[cursor..].windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            if buf.len() - cursor > 16 * 1024 {
                return Err(ServerError::Protocol("chunk size line too large".into()));
            }
            if read_more(stream, buf, tmp)?.is_none() {
                return Ok(ChunkedReadOutcome::TimedOut);
            }
        };
        let line = std::str::from_utf8(&buf[cursor..cursor + crlf_rel])
            .map_err(|_| ServerError::Protocol("non-UTF-8 chunk size line".into()))?;
        let hex = line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex, 16)
            .map_err(|_| ServerError::Protocol(format!("invalid HTTP chunk size: {hex:?}")))?;
        cursor += crlf_rel + 2;

        if chunk_size == 0 {
            // Consume optional trailer headers until terminating empty line.
            loop {
                let trailer_rel = loop {
                    if let Some(pos) = buf[cursor..].windows(2).position(|w| w == b"\r\n") {
                        break pos;
                    }
                    if buf.len() - cursor > 16 * 1024 {
                        return Err(ServerError::Protocol("chunk trailer line too large".into()));
                    }
                    if read_more(stream, buf, tmp)?.is_none() {
                        return Ok(ChunkedReadOutcome::TimedOut);
                    }
                };
                cursor += trailer_rel + 2;
                if trailer_rel == 0 {
                    break;
                }
            }
            buf.drain(..cursor.min(buf.len()));
            return Ok(ChunkedReadOutcome::Complete(out));
        }

        if out.len().saturating_add(chunk_size) > max_body {
            return Ok(ChunkedReadOutcome::PayloadTooLarge);
        }

        let need = chunk_size
            .checked_add(2)
            .ok_or_else(|| ServerError::Protocol("chunk size overflow".into()))?;
        while buf.len() - cursor < need {
            if read_more(stream, buf, tmp)?.is_none() {
                return Ok(ChunkedReadOutcome::TimedOut);
            }
        }
        if &buf[cursor + chunk_size..cursor + chunk_size + 2] != b"\r\n" {
            return Err(ServerError::Protocol(
                "missing CRLF after HTTP chunk payload".into(),
            ));
        }
        out.extend_from_slice(&buf[cursor..cursor + chunk_size]);
        cursor += need;
        if cursor > 8192 {
            buf.drain(..cursor);
            cursor = 0;
        }
    }
}

fn handle_connection_io_with_initial<S: HttpStream>(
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
        let mut content_length = 0usize;
        let mut is_chunked = false;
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
                content_length = v.trim().parse().unwrap_or(0);
            }
            if let Some(v) = lower.strip_prefix("transfer-encoding:") {
                if v.split(',').any(|tok| tok.trim() == "chunked") {
                    is_chunked = true;
                }
            }
            if let Some(v) = lower.strip_prefix("connection:") {
                if v.contains("close") {
                    connection_close = true;
                }
                if v.contains("keep-alive") {
                    connection_keep_alive = true;
                }
            }
            if lower.starts_with("host:") {
                if let Some((_, v)) = line.split_once(':') {
                    host = Some(v.trim().to_string());
                }
            }
            if lower.starts_with("cookie:") {
                if let Some((_, v)) = line.split_once(':') {
                    cookie = Some(v.trim().to_string());
                }
            }
            if lower.starts_with("origin:") {
                if let Some((_, v)) = line.split_once(':') {
                    origin = Some(v.trim().to_string());
                }
            }
            if lower.starts_with("sec-fetch-site:") {
                if let Some((_, v)) = line.split_once(':') {
                    sec_fetch_site = Some(v.trim().to_string());
                }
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
            if lower.starts_with("git-protocol:") {
                if let Some((_, v)) = line.split_once(':') {
                    git_protocol = Some(v.trim().to_string());
                }
            }
            if lower.starts_with("authorization:") {
                if let Some((_, v)) = line.split_once(':') {
                    authorization = Some(v.trim().to_string());
                }
            }
            // WebDAV (RFC 4918) — dumb HTTP push (git-http-push).
            if lower.starts_with("destination:") {
                if let Some((_, v)) = line.split_once(':') {
                    destination = Some(v.trim().to_string());
                }
            }
            if lower.starts_with("lock-token:") {
                if let Some((_, v)) = line.split_once(':') {
                    lock_token = Some(v.trim().to_string());
                }
            }
            if lower.starts_with("if:") && lock_token.is_none() {
                // git-http-push sends `If: (<opaquelocktoken:...>)` with the lock.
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
        let max_body = max_http_body_bytes();

        if matches!(
            path.as_str(),
            "/livez" | "/healthz" | "/readyz" | "/metrics"
        ) {
            buf.drain(..body_start.min(buf.len()));
            let (resp, is_https) = dispatch_parsed_request(
                ParsedRequest {
                    method,
                    path,
                    query,
                    body: Vec::new(),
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
                opts.tls.is_some(),
                max_body,
                git_dir,
                opts,
            );
            write_http_response_full(stream, &resp, is_https, keep_alive_rem, is_head)?;
            if keep_alive_rem.is_some() {
                continue;
            }
            return Ok(());
        }

        if !is_chunked && content_length > max_body {
            let resp = HttpResponse {
                status: 413,
                content_type: "text/plain; charset=utf-8".into(),
                body: format!("Payload Too Large (max {max_body} bytes)\n").into_bytes(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            };
            return write_http_response(stream, &resp);
        }
        if expect_continue && (content_length > 0 || is_chunked) {
            if let Some(cfg) = &opts.basic_auth {
                if !cfg.check_authorization(authorization.as_deref()) {
                    let resp = HttpResponse {
                        status: 401,
                        content_type: "text/plain; charset=utf-8".into(),
                        body: b"unauthorized\n".to_vec(),
                        www_authenticate: Some(cfg.challenge_header()),
                        extra_headers: Vec::new(),
                    };
                    return write_http_response(stream, &resp);
                }
            }
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            stream.flush()?;
        }

        let body = if is_chunked {
            match read_chunked_request_body(
                stream,
                &mut buf,
                body_start,
                &mut tmp,
                max_body,
                max_http_body_timeout(),
            )? {
                ChunkedReadOutcome::Complete(b) => b,
                ChunkedReadOutcome::PayloadTooLarge => {
                    let resp = HttpResponse {
                        status: 413,
                        content_type: "text/plain; charset=utf-8".into(),
                        body: format!("Payload Too Large (max {max_body} bytes)\n").into_bytes(),
                        www_authenticate: None,
                        extra_headers: Vec::new(),
                    };
                    return write_http_response(stream, &resp);
                }
                ChunkedReadOutcome::TimedOut => {
                    send_fast_408_with_reason(
                        stream,
                        b"Request Timeout: HTTP body deadline exceeded\n",
                    );
                    return Ok(());
                }
            }
        } else {
            let total_needed = body_start.saturating_add(content_length);
            if !read_http_body_with_deadline(
                stream,
                &mut buf,
                &mut tmp,
                total_needed,
                max_http_body_timeout(),
            )? {
                send_fast_408_with_reason(
                    stream,
                    b"Request Timeout: HTTP body deadline exceeded\n",
                );
                return Ok(());
            }
            let avail_end = total_needed.min(buf.len());
            let b = buf[body_start..avail_end].to_vec();
            buf.drain(..avail_end);
            b
        };

        let (resp, is_https) = dispatch_parsed_request(
            ParsedRequest {
                method,
                path,
                query,
                body,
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
            opts.tls.is_some(),
            max_body,
            git_dir,
            opts,
        );
        let keep_alive = if matches!(resp.status, 408 | 413 | 503) {
            None
        } else {
            keep_alive_rem
        };
        write_http_response_full(stream, &resp, is_https, keep_alive, is_head)?;
        if keep_alive.is_none() {
            return Ok(());
        }
    }
    Ok(())
}
