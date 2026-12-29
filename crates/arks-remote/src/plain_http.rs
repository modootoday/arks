//! One exchange over cleartext `http://`, with a connection of its own: CGI peers close after each
//! response, and nothing of the TLS client is set up for it.

use crate::error::RemoteError;
use crate::transport::{HttpRequest, HttpResponse};
use arks_net::proxy::{Proxy, ProxyKind};
use std::io::{IoSlice, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// One TCP connect per request — CGI peers close after each response. An HTTP proxy gets the whole
/// address in place of the path ([RFC 9112](https://www.rfc-editor.org/rfc/rfc9112#section-3.2.2)).
pub(crate) fn exchange_cleartext(
    request: &HttpRequest,
    url: &str,
    proxy: Option<&Proxy>,
    authorization: Option<&str>,
    extra_headers: &[(String, String)],
) -> Result<HttpResponse, RemoteError> {
    let (host, port, mut path_query) = split_http_url(url)?;
    if let Some(proxy) = proxy.filter(|p| p.kind == ProxyKind::Other) {
        return Err(unknown_kind(proxy, "http"));
    }
    let (peer, peer_port) = proxy.map_or((host.as_str(), port), |p| (p.host.as_str(), p.port));
    let mut stream = loop {
        match TcpStream::connect((peer, peer_port)) {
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
    match proxy.map(|p| (p, p.kind)) {
        None | Some((_, ProxyKind::Other)) => {}
        Some((_, ProxyKind::Http)) => path_query = with_host(url, &path_query),
        Some((proxy, ProxyKind::Socks5 { remote_names })) => {
            let to = if remote_names {
                host.clone()
            } else {
                address_of(&host, port)?
            };
            proxy
                .connect_socks5(&mut stream, &to, port)
                .map_err(RemoteError::Http)?;
        }
    }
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

/// `http://<host>[:<port>]<path>` for a proxy, without the user of `url`.
fn with_host(url: &str, path_query: &str) -> String {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    format!("http://{host}{path_query}")
}

/// The address of `host`, for a proxy that wants no names.
fn address_of(host: &str, port: u16) -> Result<String, RemoteError> {
    let unknown = |why: String| RemoteError::Http(format!("connect {host}:{port}: {why}"));
    let mut found = (host, port)
        .to_socket_addrs()
        .map_err(|e| unknown(e.to_string()))?;
    let first = found.next().ok_or_else(|| unknown("no address".into()))?;
    Ok(first.ip().to_string())
}

pub(crate) fn unknown_kind(proxy: &Proxy, scheme: &str) -> RemoteError {
    RemoteError::Http(format!(
        "a proxy of the kind '{}' is not supported for {scheme}://",
        proxy.scheme
    ))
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
    let mut left = 0;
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
        left = len - body.len();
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
        let text = String::from_utf8_lossy(&body[..body.len().min(512)]).into_owned();
        return Err(RemoteError::Status { code: status, text });
    }
    // 204 has no body, whatever length is named.
    if left > 0 && status != 204 {
        return Err(RemoteError::CutShort { left });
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
    fn a_refusal_carries_its_status() {
        let mut answer = std::io::Cursor::new(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 8\r\n\r\nHTTP 401".as_slice(),
        );
        let err = read_http_response(&mut answer).expect_err("404 is no success");
        assert_eq!(err.status(), Some(404));
        assert_eq!(err.to_string(), "http: HTTP 404: HTTP 401");
        assert_eq!(RemoteError::Http("HTTP 404".into()).status(), None);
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
        let err = read_http_response(&mut huge_cl).expect_err("the answer is cut short");
        assert!(matches!(err, RemoteError::CutShort { .. }));

        let mut huge_chunk = std::io::Cursor::new(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nhi"
                .as_slice(),
        );
        let err = read_http_response(&mut huge_chunk)
            .expect_err("truncated huge chunk must error cleanly without panic");
        assert!(matches!(err, RemoteError::Http(_)));
    }
}
