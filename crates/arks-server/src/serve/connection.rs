use super::dispatch::{
    ParsedRequest, dispatch_parsed_request, serve_h2_stream, write_http_response,
    write_http_response_full,
};
use super::{
    ActiveConnGuard, HTTP_REQUESTS_TOTAL, KEEP_ALIVE_IDLE_SECS, LFS_BYTES_TOTAL,
    MAX_KEEP_ALIVE_REQUESTS, SERVER_START, ServeHttpOptions, check_cross_origin_write,
    max_http_body_bytes, max_http_body_timeout, max_http_header_timeout,
};
use crate::error::ServerError;
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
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
        handle_connection_io(&mut tls, Vec::new(), None, peer_ip, git_dir, opts)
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
            CleartextSniff::Http1(prefix, deadline) => {
                handle_connection_io(&mut stream, prefix, Some(deadline), peer_ip, git_dir, opts)
            }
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

/// Strict RFC 9112 §6.3 HTTP/1.1 message-framing accumulator rejecting smuggling vectors:
/// non-numeric/overflowing `Content-Length`, conflicting duplicate `Content-Length`,
/// non-`chunked` or duplicate `Transfer-Encoding`, and simultaneous `Transfer-Encoding` +
/// `Content-Length`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Http1Framing {
    content_length: u64,
    has_content_length: bool,
    has_transfer_encoding: bool,
    is_chunked: bool,
    invalid_reason: Option<&'static str>,
}

impl Http1Framing {
    fn feed_header(&mut self, raw_name: &str, raw_value: &str) {
        if self.invalid_reason.is_some() {
            return;
        }
        let name = raw_name.trim();
        if name.eq_ignore_ascii_case("content-length") {
            if raw_name != name {
                self.invalid_reason = Some("whitespace before Content-Length colon");
                return;
            }
            let trimmed = raw_value.trim();
            if trimmed.is_empty() {
                self.invalid_reason = Some("empty Content-Length header");
                return;
            }
            for part in trimmed.split(',') {
                let p = part.trim();
                if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                    self.invalid_reason = Some("non-numeric Content-Length header");
                    return;
                }
                let Ok(parsed) = p.parse::<u64>() else {
                    self.invalid_reason = Some("overflowing Content-Length header");
                    return;
                };
                if self.has_content_length && parsed != self.content_length {
                    self.invalid_reason = Some("conflicting duplicate Content-Length headers");
                    return;
                }
                self.content_length = parsed;
                self.has_content_length = true;
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if raw_name != name {
                self.invalid_reason = Some("whitespace before Transfer-Encoding colon");
                return;
            }
            self.has_transfer_encoding = true;
            let tokens: Vec<&str> = raw_value.split(',').map(str::trim).collect();
            if tokens.len() != 1 || !tokens[0].eq_ignore_ascii_case("chunked") {
                self.invalid_reason = Some("unsupported Transfer-Encoding");
                return;
            }
            if self.is_chunked {
                self.invalid_reason = Some("duplicate chunked Transfer-Encoding");
                return;
            }
            self.is_chunked = true;
        }
    }

    fn finalize(&mut self) -> Result<(), &'static str> {
        if let Some(reason) = self.invalid_reason {
            return Err(reason);
        }
        if self.has_transfer_encoding && self.has_content_length {
            let reason = "both Transfer-Encoding and Content-Length present";
            self.invalid_reason = Some(reason);
            return Err(reason);
        }
        Ok(())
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
        let mut framing = Http1Framing::default();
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
                framing.feed_header(k, v);
                let key = k.trim();
                if !key.is_empty() && headers.len() < 128 {
                    headers.push((key.to_ascii_lowercase(), v.trim().to_string()));
                }
            }
            let lower = line.to_ascii_lowercase();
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
        let is_head = method == "HEAD";
        if let Err(reason) = framing.finalize() {
            let resp = HttpResponse {
                status: 400,
                content_type: "text/plain; charset=utf-8".into(),
                body: format!("Bad Request: {reason}\n").into_bytes(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            };
            let _ = write_http_response_full(stream, &resp, opts.tls.is_some(), None, is_head);
            stream.shutdown_write();
            return Ok(());
        }
        let content_length = framing.content_length;
        let has_content_length = framing.has_content_length;
        let is_chunked = framing.is_chunked;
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
            let probe_ka = if is_chunked || content_length > 0 {
                None
            } else {
                keep_alive_rem
            };
            write_http_response_full(stream, &resp, is_https, probe_ka, is_head)?;
            if probe_ka.is_some() {
                continue;
            }
            return Ok(());
        }

        // Direct LFS object PUT/GET/HEAD streaming bypass (<= 64 KiB buffer, up to 4 GiB).
        let stream_meta = LfsStreamMeta {
            method: &method,
            path: &path,
            query: &query,
            content_length,
            has_content_length,
            is_chunked,
            expect_continue,
            content_encoding: &content_encoding,
            authorization: authorization.as_deref(),
            host: host.as_deref(),
            cookie: cookie.as_deref(),
            origin: origin.as_deref(),
            sec_fetch_site: sec_fetch_site.as_deref(),
            headers: &headers,
            is_head,
            keep_alive_rem,
            peer_ip,
        };
        match try_handle_streaming_lfs(stream, &mut buf, body_start, &stream_meta, git_dir, opts)? {
            StreamingLfsOutcome::Handled { keep_alive: true } => continue,
            StreamingLfsOutcome::Handled { keep_alive: false } => return Ok(()),
            StreamingLfsOutcome::NotApplicable => {}
        }

        if !is_chunked && content_length > max_body as u64 {
            let resp = HttpResponse {
                status: 413,
                content_type: "text/plain; charset=utf-8".into(),
                body: format!("Payload Too Large (max {max_body} bytes)\n").into_bytes(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            };
            return write_http_response(stream, &resp);
        }
        let content_length_usize = content_length as usize;
        if expect_continue && (content_length_usize > 0 || is_chunked) {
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
            let total_needed = body_start.saturating_add(content_length_usize);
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

pub(super) enum StreamingLfsOutcome {
    NotApplicable,
    Handled { keep_alive: bool },
}

struct LfsStreamMeta<'a> {
    method: &'a str,
    path: &'a str,
    query: &'a str,
    content_length: u64,
    has_content_length: bool,
    is_chunked: bool,
    expect_continue: bool,
    content_encoding: &'a str,
    authorization: Option<&'a str>,
    host: Option<&'a str>,
    cookie: Option<&'a str>,
    origin: Option<&'a str>,
    sec_fetch_site: Option<&'a str>,
    headers: &'a [(String, String)],
    is_head: bool,
    keep_alive_rem: Option<usize>,
    peer_ip: std::net::IpAddr,
}

/// Default maximum wall-clock duration for a single streaming LFS PUT upload (30 minutes;
/// configurable via `ARKS_LFS_MAX_UPLOAD_SECS`).
const DEFAULT_LFS_MAX_UPLOAD_SECS: u64 = 1800;
/// Initial grace period before enforcing minimum sustained LFS upload throughput.
const LFS_MIN_RATE_GRACE_SECS: u64 = 30;
/// Minimum sustained LFS upload throughput (4 KiB/sec) after the grace period.
const LFS_MIN_BYTES_PER_SEC: u64 = 4096;

fn max_lfs_upload_duration() -> Duration {
    let secs = std::env::var("ARKS_LFS_MAX_UPLOAD_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_LFS_MAX_UPLOAD_SECS);
    Duration::from_secs(secs)
}

struct BoundedLfsStreamReader<'a, S> {
    prefix: Vec<u8>,
    prefix_pos: usize,
    stream: &'a mut S,
    remaining: u64,
    idle_timeout: Duration,
    started_at: Instant,
    max_duration: Duration,
    min_rate_grace: Duration,
    min_bytes_per_sec: u64,
    bytes_read: u64,
    timed_out: bool,
}

impl<S> BoundedLfsStreamReader<'_, S> {
    fn check_upload_budget(&mut self) -> std::io::Result<Duration> {
        let elapsed = self.started_at.elapsed();
        if elapsed >= self.max_duration {
            self.timed_out = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "LFS upload exceeded max wall-clock duration",
            ));
        }
        if elapsed >= self.min_rate_grace && self.min_bytes_per_sec > 0 {
            let required = elapsed
                .as_millis()
                .saturating_mul(u128::from(self.min_bytes_per_sec))
                / 1000;
            if u128::from(self.bytes_read) < required {
                self.timed_out = true;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "LFS upload throughput below minimum sustained rate",
                ));
            }
        }
        let wall_rem = self
            .max_duration
            .saturating_sub(elapsed)
            .max(Duration::from_millis(1));
        Ok(self.idle_timeout.min(wall_rem))
    }
}

impl<S: HttpStream> Read for BoundedLfsStreamReader<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let read_timeout = self.check_upload_budget()?;
        let cap = (buf.len() as u64).min(self.remaining) as usize;
        if self.prefix_pos < self.prefix.len() {
            let n = (self.prefix.len() - self.prefix_pos).min(cap);
            buf[..n].copy_from_slice(&self.prefix[self.prefix_pos..self.prefix_pos + n]);
            self.prefix_pos += n;
            self.remaining -= n as u64;
            self.bytes_read = self.bytes_read.saturating_add(n as u64);
            return Ok(n);
        }
        self.stream.set_stream_read_timeout(read_timeout);
        match self.stream.read(&mut buf[..cap]) {
            Ok(n) => {
                self.remaining -= n as u64;
                self.bytes_read = self.bytes_read.saturating_add(n as u64);
                if n > 0 && self.remaining > 0 {
                    let _ = self.check_upload_budget()?;
                }
                Ok(n)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                self.timed_out = true;
                Err(e)
            }
            Err(e) => Err(e),
        }
    }
}

/// Extract `(repo_prefix, oid)` when `path` targets a direct LFS object transfer
/// endpoint (`.../info/lfs/objects/<64-hex-oid>`).
pub(crate) fn parse_lfs_object_route(path: &str) -> Option<(&str, &str)> {
    let (prefix, oid) = path.split_once("/info/lfs/objects/")?;
    crate::lfs::is_valid_oid(oid).then_some((prefix, oid))
}

fn is_valid_repo_seg(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 80
        && !seg.starts_with('.')
        && !seg.contains("..")
        && seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn find_repo_dir_in(base: &Path, name: &str) -> Option<PathBuf> {
    let clean = name.trim_end_matches(".git");
    if !is_valid_repo_seg(clean) {
        return None;
    }
    [
        base.join(format!("{clean}.git")),
        base.join(clean).join(".git"),
        base.join(clean),
    ]
    .into_iter()
    .find(|cand| cand.join("HEAD").is_file())
}

fn resolve_lfs_stream_repo_dir(
    git_dir: &Path,
    repo_prefix: &str,
    multi_repo_root: bool,
) -> Option<PathBuf> {
    if !multi_repo_root {
        return Some(git_dir.to_path_buf());
    }
    let trimmed = repo_prefix.trim_matches('/');
    if trimmed.is_empty() || trimmed.contains('\\') {
        return None;
    }
    let segs: Vec<&str> = trimmed.split('/').collect();
    match segs.as_slice() {
        [repo] => find_repo_dir_in(git_dir, repo),
        [owner, repo] if is_valid_repo_seg(owner) => find_repo_dir_in(&git_dir.join(owner), repo),
        _ => None,
    }
}

/// Whether `req` has a header from `git-lfs-authenticate` that is good for its repository.
pub(super) fn has_ssh_lfs_header(
    req: &HttpRequest,
    git_dir: &Path,
    opts: &ServeHttpOptions,
) -> bool {
    let Some((repo_prefix, _)) = req.path.split_once("/info/lfs/") else {
        return false;
    };
    resolve_lfs_stream_repo_dir(git_dir, repo_prefix, opts.multi_repo_root)
        .is_some_and(|dir| crate::lfs::ssh_lfs_user(req, &dir).is_some())
}

fn write_streaming_lfs_200_headers<S: Write>(
    stream: &mut S,
    content_length: u64,
    is_https: bool,
    keep_alive_remaining: Option<usize>,
    trace: &crate::ops::RequestTrace,
) -> Result<(), ServerError> {
    let mut dummy = HttpResponse {
        status: 200,
        content_type: "application/octet-stream".into(),
        body: Vec::new(),
        www_authenticate: None,
        extra_headers: Vec::new(),
    };
    trace.attach_headers(&mut dummy);
    let conn = match keep_alive_remaining {
        Some(rem) => format!(
            "Connection: keep-alive\r\nKeep-Alive: timeout={KEEP_ALIVE_IDLE_SECS}, max={rem}\r\n"
        ),
        None => "Connection: close\r\n".to_string(),
    };
    let mut hdr = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {content_length}\r\n{conn}"
    );
    for (k, v) in &dummy.extra_headers {
        hdr.push_str(&format!("{k}: {v}\r\n"));
    }
    if is_https {
        hdr.push_str(&format!(
            "Strict-Transport-Security: {}\r\n",
            crate::web::core::headers::HSTS
        ));
    }
    hdr.push_str("\r\n");
    stream.write_all(hdr.as_bytes())?;
    Ok(())
}

fn finish_lfs_resp<S: Write>(
    stream: &mut S,
    mut resp: HttpResponse,
    is_https: bool,
    ka: Option<usize>,
    is_head: bool,
    ctx: (&crate::ops::RequestTrace, &HttpRequest),
) -> Result<StreamingLfsOutcome, ServerError> {
    ctx.0.attach_headers(&mut resp);
    write_http_response_full(stream, &resp, is_https, ka, is_head)?;
    crate::ops::maybe_emit_json_access_log(ctx.0, ctx.1, resp.status, 0);
    Ok(StreamingLfsOutcome::Handled {
        keep_alive: ka.is_some(),
    })
}

fn lfs_resp(status: u16, ct: &str, body: Vec<u8>, www_auth: Option<String>) -> HttpResponse {
    HttpResponse {
        status,
        content_type: ct.into(),
        body,
        www_authenticate: www_auth,
        extra_headers: Vec::new(),
    }
}

fn lfs_json_resp(status: u16, msg: &str) -> HttpResponse {
    let body = serde_json::json!({ "message": msg })
        .to_string()
        .into_bytes();
    lfs_resp(status, crate::lfs::LFS_MEDIA_TYPE, body, None)
}

fn check_lfs_stream_auth(
    repo: &Repository,
    req: &HttpRequest,
    is_put: bool,
    opts: &ServeHttpOptions,
) -> Option<HttpResponse> {
    let store = crate::web_ui::store::ForgeStore::load_shared(repo.common_dir());
    if store.corrupt {
        return Some(crate::web_ui::auth_api::corrupt_store_response());
    }
    if is_put && store.archived {
        return Some(lfs_resp(
            403,
            "text/plain; charset=utf-8",
            b"Forbidden: repository is archived (read-only).\n".to_vec(),
            None,
        ));
    }
    let auth = req.authorization.as_deref();
    if let Some(cfg) = &opts.basic_auth {
        let ok = cfg.check_authorization(auth)
            || crate::lfs::verify_ssh_lfs_bearer(auth, repo.common_dir(), is_put).is_some();
        if !ok {
            return Some(lfs_resp(
                401,
                "text/plain; charset=utf-8",
                b"unauthorized\n".to_vec(),
                Some(cfg.challenge_header()),
            ));
        }
    }
    if let Some(forbidden) = check_cross_origin_write(opts, req) {
        return Some(forbidden);
    }
    if opts.basic_auth.is_some() {
        return None;
    }
    if auth.is_some_and(crate::lfs::is_ssh_lfs_bearer_header) {
        return crate::lfs::verify_ssh_lfs_bearer(auth, repo.common_dir(), is_put)
            .is_none()
            .then(|| {
                lfs_resp(
                    401,
                    "text/plain",
                    b"unauthorized\n".to_vec(),
                    Some("Bearer realm=\"arks\"".into()),
                )
            });
    }
    if let Err(denied) = crate::web_ui::check_git_http_auth(repo.common_dir(), req, is_put) {
        return Some(denied);
    }
    if is_put
        && let Err(denied) = crate::web_ui::auth_api::enforce_pat_scope(&store, req, "repo:write")
    {
        return Some(denied);
    }
    if !is_put
        && store.is_private()
        && let Err(denied) = crate::web_ui::auth_api::enforce_read_visibility(&store, req)
    {
        return Some(denied);
    }
    None
}

fn try_handle_streaming_lfs<S: HttpStream>(
    stream: &mut S,
    buf: &mut Vec<u8>,
    body_start: usize,
    meta: &LfsStreamMeta<'_>,
    git_dir: &Path,
    opts: &ServeHttpOptions,
) -> Result<StreamingLfsOutcome, ServerError> {
    if opts.disable_lfs
        || opts
            .github_app_webhook
            .as_ref()
            .is_some_and(|gh| gh.config.webhook_path == meta.path)
    {
        return Ok(StreamingLfsOutcome::NotApplicable);
    }
    let Some((repo_prefix, oid)) = parse_lfs_object_route(meta.path) else {
        return Ok(StreamingLfsOutcome::NotApplicable);
    };
    let is_put = meta.method.eq_ignore_ascii_case("PUT");
    let is_get = meta.method.eq_ignore_ascii_case("GET") || meta.is_head;
    if (!is_put && !is_get)
        || (is_put
            && (meta.is_chunked || !meta.has_content_length || !meta.content_encoding.is_empty()))
    {
        return Ok(StreamingLfsOutcome::NotApplicable);
    }
    if is_get && (meta.is_chunked || meta.content_length > 0) {
        let bad = lfs_resp(
            400,
            "text/plain; charset=utf-8",
            b"Bad Request: GET/HEAD LFS object request must not carry a body\n".to_vec(),
            None,
        );
        write_http_response_full(stream, &bad, opts.tls.is_some(), None, meta.is_head)?;
        stream.shutdown_write();
        return Ok(StreamingLfsOutcome::Handled { keep_alive: false });
    }
    let Some(repo_dir) = resolve_lfs_stream_repo_dir(git_dir, repo_prefix, opts.multi_repo_root)
    else {
        return Ok(StreamingLfsOutcome::NotApplicable);
    };
    if opts.multi_repo_root {
        crate::web_ui::sync_global_auth_into_repo(git_dir, &repo_dir);
    }
    let Ok(repo) = Repository::open(&repo_dir) else {
        return Ok(StreamingLfsOutcome::NotApplicable);
    };

    let proxy_cfg = opts
        .trusted_proxies
        .clone()
        .unwrap_or_else(crate::proxy::TrustedProxyConfig::from_env);
    let mut req_headers = meta.headers.to_vec();
    req_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("x-arks-client-ip"));
    let resolved = crate::proxy::resolve_client(meta.peer_ip, &req_headers, &proxy_cfg);
    req_headers.push(("x-arks-client-ip".into(), resolved.ip.to_string()));
    let is_tls = opts.tls.is_some();
    let req = HttpRequest {
        method: meta.method.to_string(),
        path: meta.path.to_string(),
        query: meta.query.to_string(),
        body: Vec::new(),
        git_protocol: None,
        authorization: meta.authorization.map(String::from),
        destination: None,
        lock_token: None,
        host: resolved.host.or_else(|| meta.host.map(String::from)),
        cookie: meta.cookie.map(String::from),
        origin: meta.origin.map(String::from),
        forwarded_proto: resolved.proto.or_else(|| is_tls.then(|| "https".into())),
        sec_fetch_site: meta.sec_fetch_site.map(String::from),
        headers: req_headers,
    };
    let is_https = req.is_https() || is_tls;
    let trace = crate::ops::RequestTrace::from_request(&req);
    let ctx = (&trace, &req);

    if let Some(denied) = check_lfs_stream_auth(&repo, &req, is_put, opts) {
        return finish_lfs_resp(stream, denied, is_https, None, meta.is_head, ctx);
    }

    if is_put {
        let max_lfs = crate::lfs::lfs_max_object_bytes();
        if meta.content_length > max_lfs {
            let msg = format!("LFS object exceeds max {max_lfs} bytes");
            return finish_lfs_resp(stream, lfs_json_resp(413, &msg), is_https, None, false, ctx);
        }
        if meta.expect_continue && meta.content_length > 0 {
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            stream.flush()?;
        }
        buf.drain(..body_start.min(buf.len()));
        let prefix_len = (buf.len() as u64).min(meta.content_length) as usize;
        let prefix: Vec<u8> = buf.drain(..prefix_len).collect();
        let mut reader = BoundedLfsStreamReader {
            prefix,
            prefix_pos: 0,
            stream,
            remaining: meta.content_length,
            idle_timeout: max_http_body_timeout(),
            started_at: Instant::now(),
            max_duration: max_lfs_upload_duration(),
            min_rate_grace: Duration::from_secs(LFS_MIN_RATE_GRACE_SECS),
            min_bytes_per_sec: LFS_MIN_BYTES_PER_SEC,
            bytes_read: 0,
            timed_out: false,
        };
        let put_res = crate::lfs::stream_lfs_upload(&repo, oid, meta.content_length, &mut reader);
        let (timed_out, fully_drained) = (reader.timed_out, reader.remaining == 0);
        drop(reader);

        let (resp, ka) = match put_res {
            Ok(done) => {
                LFS_BYTES_TOTAL.fetch_add(done.bytes_written, Ordering::Relaxed);
                let ok = lfs_resp(200, "application/octet-stream", Vec::new(), None);
                (ok, meta.keep_alive_rem.filter(|_| fully_drained))
            }
            Err(_) if timed_out => {
                send_fast_408_with_reason(
                    stream,
                    b"Request Timeout: HTTP body deadline exceeded\n",
                );
                crate::ops::maybe_emit_json_access_log(&trace, &req, 408, 0);
                return Ok(StreamingLfsOutcome::Handled { keep_alive: false });
            }
            Err(ServerError::Protocol(msg)) => {
                let status = if msg.contains("exceeds limit") {
                    413
                } else {
                    422
                };
                let ka = meta
                    .keep_alive_rem
                    .filter(|_| fully_drained && status != 413);
                (lfs_json_resp(status, &msg), ka)
            }
            Err(e) => (
                lfs_resp(
                    500,
                    "text/plain; charset=utf-8",
                    e.to_string().into_bytes(),
                    None,
                ),
                None,
            ),
        };
        return finish_lfs_resp(stream, resp, is_https, ka, false, ctx);
    }

    buf.drain(..body_start.min(buf.len()));
    let Some((mut file, obj_size)) = crate::lfs::open_lfs_download(&repo, oid)? else {
        let nf = lfs_json_resp(404, "Object not found");
        return finish_lfs_resp(stream, nf, is_https, meta.keep_alive_rem, meta.is_head, ctx);
    };
    write_streaming_lfs_200_headers(stream, obj_size, is_https, meta.keep_alive_rem, &trace)?;
    if !meta.is_head {
        let sent = crate::lfs::stream_lfs_file(&mut file, obj_size, stream)?;
        LFS_BYTES_TOTAL.fetch_add(sent, Ordering::Relaxed);
    }
    stream.flush()?;
    crate::ops::maybe_emit_json_access_log(&trace, &req, 200, 0);
    Ok(StreamingLfsOutcome::Handled {
        keep_alive: meta.keep_alive_rem.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{BasicAuthConfig, basic_authorization_header};
    use crate::serve::spawn_loopback_with_opts;
    use crate::web_ui::store::{ForgeStore, PatRecord, UserAccount, active_forge_dir};
    use sha2::{Digest, Sha256};
    use std::io::Cursor;
    use std::net::SocketAddr;
    use tempfile::TempDir;

    fn seed_bare_repo(dir: &Path) -> Repository {
        std::fs::create_dir_all(dir.join("objects")).unwrap();
        std::fs::create_dir_all(dir.join("refs/heads")).unwrap();
        std::fs::write(dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        Repository::open(dir).unwrap()
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn raw_http_exchange(addr: SocketAddr, request: &str) -> String {
        let mut sock = TcpStream::connect(addr).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        sock.write_all(request.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = sock.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn http1_framing_rejects_smuggling_and_preserves_valid_requests() {
        // Valid single Content-Length.
        let mut f = Http1Framing::default();
        f.feed_header("Content-Length", "42");
        assert!(f.finalize().is_ok());
        assert_eq!(
            (f.has_content_length, f.content_length, f.is_chunked),
            (true, 42, false)
        );

        // Valid identical duplicate Content-Length.
        let mut dup_ok = Http1Framing::default();
        dup_ok.feed_header("Content-Length", "16");
        dup_ok.feed_header("content-length", "16");
        assert!(dup_ok.finalize().is_ok());
        assert_eq!(dup_ok.content_length, 16);

        // Valid Transfer-Encoding: chunked without Content-Length.
        let mut te_ok = Http1Framing::default();
        te_ok.feed_header("Transfer-Encoding", "chunked");
        assert!(te_ok.finalize().is_ok());
        assert_eq!((te_ok.has_content_length, te_ok.is_chunked), (false, true));

        // Invalid framing vectors must all fail finalize().
        let bad_cases: &[&[(&str, &str)]] = &[
            &[("Content-Length", "4"), ("Content-Length", "8")],
            &[("Content-Length", "4, 8")],
            &[("Content-Length", "abc")],
            &[("Content-Length", "+5")],
            &[("Content-Length", "")],
            &[("Content-Length", "999999999999999999999999999")],
            &[("Content-Length ", "5")],
            &[("Transfer-Encoding", "gzip")],
            &[("Transfer-Encoding", "gzip, chunked")],
            &[
                ("Transfer-Encoding", "chunked"),
                ("Transfer-Encoding", "chunked"),
            ],
            &[("Transfer-Encoding", "chunked"), ("Content-Length", "4")],
            &[("Content-Length", "0"), ("Transfer-Encoding", "chunked")],
        ];
        for case in bad_cases {
            let mut bad = Http1Framing::default();
            for (k, v) in *case {
                bad.feed_header(k, v);
            }
            assert!(
                bad.finalize().is_err(),
                "expected framing error for headers {case:?}"
            );
        }

        // Live HTTP/1.1 loopback verification: conflicting CL and TE+CL return 400 + Connection: close.
        let dir = TempDir::new().unwrap();
        let _ = seed_bare_repo(dir.path());
        let (addr, stop, handle) =
            spawn_loopback_with_opts(dir.path().to_path_buf(), ServeHttpOptions::default())
                .unwrap();

        let dup_cl_req = format!(
            "POST /livez HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 4\r\nContent-Length: 8\r\nConnection: keep-alive\r\n\r\nabcd\
             GET /livez HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        );
        let resp1 = raw_http_exchange(addr, &dup_cl_req);
        assert!(resp1.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{resp1}");
        assert!(resp1.contains("Connection: close\r\n"), "{resp1}");
        assert!(
            !resp1.contains("\"alive\""),
            "smuggled request ran: {resp1}"
        );

        let te_cl_req = format!(
            "POST /livez HTTP/1.1\r\nHost: {addr}\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\nConnection: keep-alive\r\n\r\n0\r\n\r\n"
        );
        let resp2 = raw_http_exchange(addr, &te_cl_req);
        assert!(resp2.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{resp2}");
        assert!(resp2.contains("Connection: close\r\n"), "{resp2}");

        let bad_te_req = format!(
            "POST /livez HTTP/1.1\r\nHost: {addr}\r\nTransfer-Encoding: gzip\r\nConnection: close\r\n\r\n"
        );
        let resp3 = raw_http_exchange(addr, &bad_te_req);
        assert!(resp3.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{resp3}");
        assert!(resp3.contains("Connection: close\r\n"), "{resp3}");

        let ok_dup_cl = format!(
            "GET /livez HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let resp4 = raw_http_exchange(addr, &ok_dup_cl);
        assert!(resp4.starts_with("HTTP/1.1 200 OK\r\n"), "{resp4}");

        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap().unwrap();
    }

    #[test]
    fn streaming_lfs_get_and_head_with_body_return_400_and_close() {
        let dir = TempDir::new().unwrap();
        let repo = seed_bare_repo(dir.path());
        let payload = b"streaming-lfs-body-framing-test".to_vec();
        let oid = sha256_hex(&payload);
        let mut cursor = Cursor::new(payload.as_slice());
        crate::lfs::stream_lfs_upload(&repo, &oid, payload.len() as u64, &mut cursor).unwrap();

        let (addr, stop, handle) =
            spawn_loopback_with_opts(dir.path().to_path_buf(), ServeHttpOptions::default())
                .unwrap();

        // GET with Content-Length > 0 must be rejected with 400 + Connection: close.
        let get_with_cl = format!(
            "GET /info/lfs/objects/{oid} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 5\r\nConnection: keep-alive\r\n\r\nhello\
             GET /livez HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        );
        let resp_cl = raw_http_exchange(addr, &get_with_cl);
        assert!(
            resp_cl.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "{resp_cl}"
        );
        assert!(resp_cl.contains("Connection: close\r\n"), "{resp_cl}");
        assert!(!resp_cl.contains("\"alive\""), "{resp_cl}");

        // HEAD with Content-Length > 0 must be rejected with 400 + Connection: close.
        let head_with_cl = format!(
            "HEAD /info/lfs/objects/{oid} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 4\r\nConnection: keep-alive\r\n\r\ntest"
        );
        let resp_head = raw_http_exchange(addr, &head_with_cl);
        assert!(
            resp_head.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "{resp_head}"
        );
        assert!(resp_head.contains("Connection: close\r\n"), "{resp_head}");

        // GET with Transfer-Encoding: chunked must be rejected with 400 + Connection: close.
        let get_chunked = format!(
            "GET /info/lfs/objects/{oid} HTTP/1.1\r\nHost: {addr}\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n0\r\n\r\n"
        );
        let resp_te = raw_http_exchange(addr, &get_chunked);
        assert!(
            resp_te.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "{resp_te}"
        );
        assert!(resp_te.contains("Connection: close\r\n"), "{resp_te}");

        // Valid GET with Content-Length: 0 still streams 200 OK cleanly.
        let valid_get = format!(
            "GET /info/lfs/objects/{oid} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let resp_ok = raw_http_exchange(addr, &valid_get);
        assert!(resp_ok.starts_with("HTTP/1.1 200 OK\r\n"), "{resp_ok}");
        assert!(resp_ok.contains("streaming-lfs-body-framing-test"));

        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap().unwrap();
    }

    #[test]
    fn streaming_lfs_auth_enforces_corrupt_archived_pat_scope_and_private_visibility() {
        let oid = "d".repeat(64);
        let lfs_path = format!("/info/lfs/objects/{oid}");

        // 1. Corrupt ForgeStore must fail closed with 503 across Basic, SSH-LFS Bearer, and ForgeStore modes.
        let corrupt_dir = TempDir::new().unwrap();
        let corrupt_repo = seed_bare_repo(corrupt_dir.path());
        let fdir = active_forge_dir(corrupt_repo.common_dir());
        std::fs::create_dir_all(&fdir).unwrap();
        std::fs::write(fdir.join("store.json"), b"{corrupt-not-json").unwrap();

        let basic_opts = ServeHttpOptions {
            basic_auth: Some(BasicAuthConfig::single("admin", "pw")),
            ..ServeHttpOptions::default()
        };
        let mut req_basic = HttpRequest::new("PUT", &lfs_path, "", Vec::new());
        req_basic.authorization = Some(basic_authorization_header("admin", "pw"));
        assert_eq!(
            check_lfs_stream_auth(&corrupt_repo, &req_basic, true, &basic_opts)
                .unwrap()
                .status,
            503
        );
        let ssh_tok = format!("arks_lfs_corrupt_{}", std::process::id());
        crate::lfs::register_ssh_lfs_token_for_user(
            ssh_tok.clone(),
            corrupt_repo.common_dir(),
            true,
            60,
            Some("admin"),
        );
        let mut req_ssh = HttpRequest::new("GET", &lfs_path, "", Vec::new());
        req_ssh.authorization = Some(format!("Bearer {ssh_tok}"));
        assert_eq!(
            check_lfs_stream_auth(&corrupt_repo, &req_ssh, false, &ServeHttpOptions::default())
                .unwrap()
                .status,
            503
        );

        // 2. Archived repo must reject PUT with 403 across all auth modes while permitting GET.
        let arch_dir = TempDir::new().unwrap();
        let arch_repo = seed_bare_repo(arch_dir.path());
        let mut arch_store = ForgeStore::load(arch_repo.common_dir());
        arch_store.archived = true;
        arch_store.save(arch_repo.common_dir()).unwrap();

        assert_eq!(
            check_lfs_stream_auth(&arch_repo, &req_basic, true, &basic_opts)
                .unwrap()
                .status,
            403
        );
        assert!(check_lfs_stream_auth(&arch_repo, &req_basic, false, &basic_opts).is_none());

        let arch_ssh_tok = format!("arks_lfs_arch_{}", std::process::id());
        crate::lfs::register_ssh_lfs_token_for_user(
            arch_ssh_tok.clone(),
            arch_repo.common_dir(),
            true,
            60,
            Some("admin"),
        );
        let mut req_arch_ssh = HttpRequest::new("PUT", &lfs_path, "", Vec::new());
        req_arch_ssh.authorization = Some(format!("Bearer {arch_ssh_tok}"));
        assert_eq!(
            check_lfs_stream_auth(
                &arch_repo,
                &req_arch_ssh,
                true,
                &ServeHttpOptions::default()
            )
            .unwrap()
            .status,
            403
        );

        // 3. Read-only PAT on PUT -> 403; private repo non-collaborator reader on GET -> 403.
        let priv_dir = TempDir::new().unwrap();
        let priv_repo = seed_bare_repo(priv_dir.path());
        let ro_pat = "arks_pat_admin_readonly_scope";
        let rw_pat = "arks_pat_admin_readwrite_scope";
        let outsider_pat = "arks_pat_reader_outsider";
        let collab_pat = "arks_pat_reader_collab";

        let mut store = ForgeStore::load(priv_repo.common_dir());
        store.visibility = "private".into();
        store.collaborators.push("collab".into());
        for (username, role) in [
            ("admin", "admin"),
            ("outsider", "reader"),
            ("collab", "reader"),
        ] {
            store.users.push(UserAccount {
                username: username.into(),
                password_hash: "x".into(),
                role: role.into(),
                ssh_keys: Vec::new(),
                created_at: 1,
                totp_secret_b32: None,
                recovery_codes: Vec::new(),
                external_ids: Vec::new(),
            });
        }
        for (id, username, raw_tok, scopes) in [
            (1, "admin", ro_pat, vec!["repo:read".into()]),
            (2, "admin", rw_pat, vec!["repo:write".into()]),
            (3, "outsider", outsider_pat, vec!["repo:read".into()]),
            (4, "collab", collab_pat, vec!["repo:read".into()]),
        ] {
            store.pats.push(PatRecord {
                id,
                username: username.into(),
                name: format!("tok-{id}"),
                token_hash: sha256_hex(raw_tok.as_bytes()),
                prefix: "arks_pat_t".into(),
                created_at: 1,
                scopes,
                expires_at: None,
                last_used_at: None,
            });
        }
        store.save(priv_repo.common_dir()).unwrap();
        let default_opts = ServeHttpOptions::default();

        let mut put_ro = HttpRequest::new("PUT", &lfs_path, "", Vec::new());
        put_ro.authorization = Some(format!("Bearer {ro_pat}"));
        assert_eq!(
            check_lfs_stream_auth(&priv_repo, &put_ro, true, &default_opts)
                .unwrap()
                .status,
            403
        );

        let mut put_rw = HttpRequest::new("PUT", &lfs_path, "", Vec::new());
        put_rw.authorization = Some(format!("Bearer {rw_pat}"));
        assert!(check_lfs_stream_auth(&priv_repo, &put_rw, true, &default_opts).is_none());

        let get_anon = HttpRequest::new("GET", &lfs_path, "", Vec::new());
        assert_eq!(
            check_lfs_stream_auth(&priv_repo, &get_anon, false, &default_opts)
                .unwrap()
                .status,
            401
        );

        let mut get_outsider = HttpRequest::new("GET", &lfs_path, "", Vec::new());
        get_outsider.authorization = Some(format!("Bearer {outsider_pat}"));
        assert_eq!(
            check_lfs_stream_auth(&priv_repo, &get_outsider, false, &default_opts)
                .unwrap()
                .status,
            403
        );

        let mut get_collab = HttpRequest::new("GET", &lfs_path, "", Vec::new());
        get_collab.authorization = Some(format!("Bearer {collab_pat}"));
        assert!(check_lfs_stream_auth(&priv_repo, &get_collab, false, &default_opts).is_none());
    }

    struct MockStream {
        data: Vec<u8>,
        pos: usize,
    }

    impl Read for MockStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let n = (self.data.len() - self.pos).min(buf.len());
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    impl Write for MockStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl HttpStream for MockStream {
        fn set_stream_read_timeout(&mut self, _timeout: Duration) {}
        fn shutdown_write(&mut self) {}
    }

    #[test]
    fn bounded_lfs_stream_reader_enforces_wall_clock_and_sustained_rate() {
        let mut s1 = MockStream {
            data: vec![b'a'; 64],
            pos: 0,
        };
        let mut wall_reader = BoundedLfsStreamReader {
            prefix: Vec::new(),
            prefix_pos: 0,
            stream: &mut s1,
            remaining: 64,
            idle_timeout: Duration::from_secs(5),
            started_at: Instant::now(),
            max_duration: Duration::from_millis(15),
            min_rate_grace: Duration::from_secs(30),
            min_bytes_per_sec: LFS_MIN_BYTES_PER_SEC,
            bytes_read: 0,
            timed_out: false,
        };
        std::thread::sleep(Duration::from_millis(25));
        let mut buf = [0u8; 16];
        let err = wall_reader.read(&mut buf).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(wall_reader.timed_out);

        let mut s2 = MockStream {
            data: vec![b'b'; 64],
            pos: 0,
        };
        let mut slow_reader = BoundedLfsStreamReader {
            prefix: Vec::new(),
            prefix_pos: 0,
            stream: &mut s2,
            remaining: 64,
            idle_timeout: Duration::from_secs(5),
            started_at: Instant::now(),
            max_duration: Duration::from_secs(60),
            min_rate_grace: Duration::from_millis(15),
            min_bytes_per_sec: 1_000_000,
            bytes_read: 4,
            timed_out: false,
        };
        std::thread::sleep(Duration::from_millis(25));
        let err2 = slow_reader.read(&mut buf).unwrap_err();
        assert_eq!(err2.kind(), std::io::ErrorKind::TimedOut);
        assert!(slow_reader.timed_out);

        let mut s3 = MockStream {
            data: vec![b'c'; 64],
            pos: 0,
        };
        let mut fast_reader = BoundedLfsStreamReader {
            prefix: Vec::new(),
            prefix_pos: 0,
            stream: &mut s3,
            remaining: 64,
            idle_timeout: Duration::from_secs(5),
            started_at: Instant::now(),
            max_duration: Duration::from_secs(60),
            min_rate_grace: Duration::from_millis(15),
            min_bytes_per_sec: LFS_MIN_BYTES_PER_SEC,
            bytes_read: 1_000_000,
            timed_out: false,
        };
        std::thread::sleep(Duration::from_millis(25));
        let n = fast_reader.read(&mut buf).unwrap();
        assert_eq!(n, 16);
        assert!(!fast_reader.timed_out);
    }
}
