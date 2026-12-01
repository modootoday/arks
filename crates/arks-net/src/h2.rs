//! Pure-Rust synchronous RFC 9113 HTTP/2 + RFC 7541 HPACK client and server framing.
//!
//! Zero async runtime, zero `unsafe`, zero external HTTP/2 dependencies.
//! Supports both TLS ALPN `h2` (`https://`) and cleartext prior-knowledge `h2c` (`http://`)
//! over IPv4 and IPv6 (`[::1]`), with full RFC 7541 static table, dynamic table,
//! canonical Appendix B Huffman decoding, and RFC 9113 connection/stream flow control.
//!
//! Primary references:
//! - RFC 9113 (HTTP/2): <https://www.rfc-editor.org/rfc/rfc9113>
//! - RFC 7541 (HPACK): <https://www.rfc-editor.org/rfc/rfc7541>

use crate::HttpsPolicy;
use crate::ipv6::{format_host_port, format_http_host_header, parse_authority_host_port};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::time::Duration;

/// RFC 9113 §3.4 HTTP/2 client connection preface (24 octets).
pub const H2_PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// HTTP/2 frame type identifiers (RFC 9113 §6).
pub const FRAME_DATA: u8 = 0x00;
pub const FRAME_HEADERS: u8 = 0x01;
pub const FRAME_PRIORITY: u8 = 0x02;
pub const FRAME_RST_STREAM: u8 = 0x03;
pub const FRAME_SETTINGS: u8 = 0x04;
pub const FRAME_PUSH_PROMISE: u8 = 0x05;
pub const FRAME_PING: u8 = 0x06;
pub const FRAME_GOAWAY: u8 = 0x07;
pub const FRAME_WINDOW_UPDATE: u8 = 0x08;
pub const FRAME_CONTINUATION: u8 = 0x09;

/// HTTP/2 frame flags.
pub const FLAG_END_STREAM: u8 = 0x01;
pub const FLAG_ACK: u8 = 0x01;
pub const FLAG_END_HEADERS: u8 = 0x04;
pub const FLAG_PADDED: u8 = 0x08;
pub const FLAG_PRIORITY: u8 = 0x20;

/// HTTP/2 SETTINGS parameter identifiers (RFC 9113 §6.5.2).
pub const SETTINGS_HEADER_TABLE_SIZE: u16 = 0x01;
pub const SETTINGS_ENABLE_PUSH: u16 = 0x02;
pub const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 0x03;
pub const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 0x04;
pub const SETTINGS_MAX_FRAME_SIZE: u16 = 0x05;
pub const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 0x06;

/// HTTP/2 error codes (RFC 9113 §7).
pub const ERR_NO_ERROR: u32 = 0x0;
pub const ERR_PROTOCOL_ERROR: u32 = 0x1;
pub const ERR_FLOW_CONTROL_ERROR: u32 = 0x3;
pub const ERR_FRAME_SIZE_ERROR: u32 = 0x6;
pub const ERR_REFUSED_STREAM: u32 = 0x7;
pub const ERR_ENHANCE_YOUR_CALM: u32 = 0xb;

/// Default RFC 9113 `SETTINGS_MAX_FRAME_SIZE`.
pub const DEFAULT_MAX_FRAME_SIZE: usize = 16_384;
/// Upper bound allowed by RFC 9113 §6.5.2 for `SETTINGS_MAX_FRAME_SIZE`.
pub const MAX_ALLOWED_FRAME_SIZE: usize = 16_777_215;
/// Default RFC 9113 flow-control initial window size (65,535 bytes).
pub const DEFAULT_INITIAL_WINDOW_SIZE: i64 = 65_535;
/// RFC 9113 §6.9.1 maximum legal flow-control window size (`2^31 - 1`).
pub const MAX_FLOW_CONTROL_WINDOW: i64 = 0x7fff_ffff;
/// Maximum concurrent client streams advertised and enforced by the server.
const MAX_CONCURRENT_STREAMS: usize = 128;
/// Bounded cap on non-progress frames read while waiting for flow-control window.
const MAX_FLOW_CONTROL_WAIT_FRAMES: usize = 4096;
/// Advertised stream/connection receive window (1 MiB) so large Git packs flow cleanly.
const TARGET_RECV_WINDOW_SIZE: u32 = 1_048_576;
/// Hard cap on accumulated header block bytes per stream (256 KiB).
const MAX_HEADER_BLOCK_BYTES: usize = 256 * 1024;
/// Hard cap on HPACK dynamic table size (64 KiB).
const MAX_HPACK_TABLE_SIZE: usize = 64 * 1024;
/// Maximum HTTP/2 client response body cap (256 MiB).
const MAX_CLIENT_RESPONSE_BYTES: usize = 256 * 1024 * 1024;

/// Error prefix returned when TLS ALPN does not select `h2` (caller may fall back to HTTP/1.1).
pub const H2_FALLBACK_ALPN_ERR: &str = "HTTP/2 TLS peer did not negotiate ALPN `h2`";
/// Error prefix returned when an HTTP proxy is configured for the target host (caller should use HTTP/1.1 proxy path).
pub const H2_FALLBACK_PROXY_PREFIX: &str = "HTTP/2 direct transport skipped: proxy configured";

/// Returns `true` when an error from [`h2_request_over_tcp_or_tls`] indicates the caller
/// should fall back cleanly to HTTP/1.1 (peer negotiated non-`h2` ALPN or a proxy is active).
pub fn is_h2_fallback_error(err: &str) -> bool {
    err.starts_with(H2_FALLBACK_ALPN_ERR) || err.starts_with(H2_FALLBACK_PROXY_PREFIX)
}

/// Decoded HTTP/2 frame (9-byte header + payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H2Frame {
    pub frame_type: u8,
    pub flags: u8,
    pub stream_id: u32,
    pub payload: Vec<u8>,
}

/// Decoded HTTP/2 request assembled from `HEADERS` (+ `CONTINUATION`) and `DATA` frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H2Request {
    pub method: String,
    pub path: String,
    pub scheme: String,
    pub authority: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// HTTP/2 response returned by server handlers or received by HTTP/2 clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H2Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl H2Response {
    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Read one HTTP/2 frame from `reader`, returning `Ok(None)` on clean EOF before the header.
pub fn read_frame<R: Read>(
    reader: &mut R,
    max_frame_size: usize,
) -> Result<Option<H2Frame>, String> {
    let mut hdr = [0u8; 9];
    let mut got = 0usize;
    while got < 9 {
        match reader.read(&mut hdr[got..]) {
            Ok(0) => {
                if got == 0 {
                    return Ok(None);
                }
                return Err("truncated HTTP/2 frame header".into());
            }
            Ok(n) => got += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("HTTP/2 read frame header: {e}")),
        }
    }
    let len = ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | (hdr[2] as usize);
    if len > max_frame_size {
        return Err(format!(
            "HTTP/2 frame payload length {len} exceeds max frame size {max_frame_size}"
        ));
    }
    let frame_type = hdr[3];
    let flags = hdr[4];
    let stream_id = u32::from_be_bytes([hdr[5] & 0x7f, hdr[6], hdr[7], hdr[8]]);
    let mut payload = vec![0u8; len];
    if len > 0 {
        read_exact_retry(reader, &mut payload)
            .map_err(|e| format!("HTTP/2 read frame payload: {e}"))?;
    }
    Ok(Some(H2Frame {
        frame_type,
        flags,
        stream_id,
        payload,
    }))
}

/// Write one HTTP/2 frame (9-byte header + payload) to `writer`.
pub fn write_frame<W: Write>(
    writer: &mut W,
    frame_type: u8,
    flags: u8,
    stream_id: u32,
    payload: &[u8],
) -> Result<(), String> {
    let len = payload.len();
    if len > MAX_ALLOWED_FRAME_SIZE {
        return Err(format!(
            "HTTP/2 payload length {len} exceeds 24-bit frame maximum"
        ));
    }
    let sid = stream_id & 0x7fff_ffff;
    let hdr = [
        ((len >> 16) & 0xff) as u8,
        ((len >> 8) & 0xff) as u8,
        (len & 0xff) as u8,
        frame_type,
        flags,
        ((sid >> 24) & 0xff) as u8,
        ((sid >> 16) & 0xff) as u8,
        ((sid >> 8) & 0xff) as u8,
        (sid & 0xff) as u8,
    ];
    write_all_retry(writer, &hdr).map_err(|e| format!("HTTP/2 write frame header: {e}"))?;
    if !payload.is_empty() {
        write_all_retry(writer, payload).map_err(|e| format!("HTTP/2 write frame payload: {e}"))?;
    }
    Ok(())
}

fn read_exact_retry<R: Read>(reader: &mut R, mut buf: &mut [u8]) -> std::io::Result<()> {
    while !buf.is_empty() {
        match reader.read(buf) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "unexpected EOF",
                ));
            }
            Ok(n) => buf = &mut buf[n..],
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn write_all_retry<W: Write>(writer: &mut W, mut buf: &[u8]) -> std::io::Result<()> {
    while !buf.is_empty() {
        match writer.write(buf) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "write zero",
                ));
            }
            Ok(n) => buf = &buf[n..],
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn write_settings<W: Write>(writer: &mut W, pairs: &[(u16, u32)]) -> Result<(), String> {
    let mut payload = Vec::with_capacity(pairs.len() * 6);
    for &(id, val) in pairs {
        payload.extend_from_slice(&id.to_be_bytes());
        payload.extend_from_slice(&val.to_be_bytes());
    }
    write_frame(writer, FRAME_SETTINGS, 0, 0, &payload)
}

fn write_window_update<W: Write>(
    writer: &mut W,
    stream_id: u32,
    increment: u32,
) -> Result<(), String> {
    if increment == 0 {
        return Ok(());
    }
    let val = increment & 0x7fff_ffff;
    write_frame(
        writer,
        FRAME_WINDOW_UPDATE,
        0,
        stream_id,
        &val.to_be_bytes(),
    )
}

fn write_goaway<W: Write>(
    writer: &mut W,
    last_stream_id: u32,
    error_code: u32,
) -> Result<(), String> {
    let mut payload = [0u8; 8];
    payload[..4].copy_from_slice(&(last_stream_id & 0x7fff_ffff).to_be_bytes());
    payload[4..8].copy_from_slice(&error_code.to_be_bytes());
    write_frame(writer, FRAME_GOAWAY, 0, 0, &payload)
}

fn write_rst_stream<W: Write>(
    writer: &mut W,
    stream_id: u32,
    error_code: u32,
) -> Result<(), String> {
    write_frame(
        writer,
        FRAME_RST_STREAM,
        0,
        stream_id,
        &error_code.to_be_bytes(),
    )
}

fn strip_padding(payload: &[u8], flags: u8) -> Result<&[u8], String> {
    if flags & FLAG_PADDED == 0 {
        return Ok(payload);
    }
    if payload.is_empty() {
        return Err("padded HTTP/2 frame missing pad length".into());
    }
    let pad_len = usize::from(payload[0]);
    if 1 + pad_len > payload.len() {
        return Err("HTTP/2 frame padding exceeds payload length".into());
    }
    Ok(&payload[1..payload.len() - pad_len])
}

fn strip_headers_framing(payload: &[u8], flags: u8) -> Result<&[u8], String> {
    let unpadded = strip_padding(payload, flags)?;
    if flags & FLAG_PRIORITY != 0 {
        if unpadded.len() < 5 {
            return Err("HEADERS frame with PRIORITY flag shorter than 5 bytes".into());
        }
        Ok(&unpadded[5..])
    } else {
        Ok(unpadded)
    }
}

fn write_header_block<W: Write>(
    writer: &mut W,
    stream_id: u32,
    block: &[u8],
    end_stream: bool,
    max_frame_size: usize,
) -> Result<(), String> {
    let chunk_limit = max_frame_size.clamp(DEFAULT_MAX_FRAME_SIZE, MAX_ALLOWED_FRAME_SIZE);
    if block.len() <= chunk_limit {
        let mut flags = FLAG_END_HEADERS;
        if end_stream {
            flags |= FLAG_END_STREAM;
        }
        return write_frame(writer, FRAME_HEADERS, flags, stream_id, block);
    }
    let first_end = chunk_limit.min(block.len());
    let first_flags = if end_stream { FLAG_END_STREAM } else { 0 };
    write_frame(
        writer,
        FRAME_HEADERS,
        first_flags,
        stream_id,
        &block[..first_end],
    )?;
    let mut offset = first_end;
    while offset < block.len() {
        let next_end = (offset + chunk_limit).min(block.len());
        let cont_flags = if next_end == block.len() {
            FLAG_END_HEADERS
        } else {
            0
        };
        write_frame(
            writer,
            FRAME_CONTINUATION,
            cont_flags,
            stream_id,
            &block[offset..next_end],
        )?;
        offset = next_end;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// RFC 7541 HPACK Static Table (Appendix A, 61 entries)
// ---------------------------------------------------------------------------

const HPACK_STATIC_TABLE: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

// ---------------------------------------------------------------------------
// RFC 7541 Appendix B Canonical Huffman Code Table (symbols 0..=255 + EOS 256)
// ---------------------------------------------------------------------------

const HUFFMAN_TABLE: [(u32, u8); 257] = [
    (0x1ff8, 13),
    (0x7fffd8, 23),
    (0xfffffe2, 28),
    (0xfffffe3, 28),
    (0xfffffe4, 28),
    (0xfffffe5, 28),
    (0xfffffe6, 28),
    (0xfffffe7, 28),
    (0xfffffe8, 28),
    (0xffffea, 24),
    (0x3ffffffc, 30),
    (0xfffffe9, 28),
    (0xfffffea, 28),
    (0x3ffffffd, 30),
    (0xfffffeb, 28),
    (0xfffffec, 28),
    (0xfffffed, 28),
    (0xfffffee, 28),
    (0xfffffef, 28),
    (0xffffff0, 28),
    (0xffffff1, 28),
    (0xffffff2, 28),
    (0x3ffffffe, 30),
    (0xffffff3, 28),
    (0xffffff4, 28),
    (0xffffff5, 28),
    (0xffffff6, 28),
    (0xffffff7, 28),
    (0xffffff8, 28),
    (0xffffff9, 28),
    (0xffffffa, 28),
    (0xffffffb, 28),
    (0x14, 6),
    (0x3f8, 10),
    (0x3f9, 10),
    (0xffa, 12),
    (0x1ff9, 13),
    (0x15, 6),
    (0xf8, 8),
    (0x7fa, 11),
    (0x3fa, 10),
    (0x3fb, 10),
    (0xf9, 8),
    (0x7fb, 11),
    (0xfa, 8),
    (0x16, 6),
    (0x17, 6),
    (0x18, 6),
    (0x0, 5),
    (0x1, 5),
    (0x2, 5),
    (0x19, 6),
    (0x1a, 6),
    (0x1b, 6),
    (0x1c, 6),
    (0x1d, 6),
    (0x1e, 6),
    (0x1f, 6),
    (0x5c, 7),
    (0xfb, 8),
    (0x7ffc, 15),
    (0x20, 6),
    (0xffb, 12),
    (0x3fc, 10),
    (0x1ffa, 13),
    (0x21, 6),
    (0x5d, 7),
    (0x5e, 7),
    (0x5f, 7),
    (0x60, 7),
    (0x61, 7),
    (0x62, 7),
    (0x63, 7),
    (0x64, 7),
    (0x65, 7),
    (0x66, 7),
    (0x67, 7),
    (0x68, 7),
    (0x69, 7),
    (0x6a, 7),
    (0x6b, 7),
    (0x6c, 7),
    (0x6d, 7),
    (0x6e, 7),
    (0x6f, 7),
    (0x70, 7),
    (0x71, 7),
    (0x72, 7),
    (0xfc, 8),
    (0x73, 7),
    (0xfd, 8),
    (0x1ffb, 13),
    (0x7fff0, 19),
    (0x1ffc, 13),
    (0x3ffc, 14),
    (0x22, 6),
    (0x7ffd, 15),
    (0x3, 5),
    (0x23, 6),
    (0x4, 5),
    (0x24, 6),
    (0x5, 5),
    (0x25, 6),
    (0x26, 6),
    (0x27, 6),
    (0x6, 5),
    (0x74, 7),
    (0x75, 7),
    (0x28, 6),
    (0x29, 6),
    (0x2a, 6),
    (0x7, 5),
    (0x2b, 6),
    (0x76, 7),
    (0x2c, 6),
    (0x8, 5),
    (0x9, 5),
    (0x2d, 6),
    (0x77, 7),
    (0x78, 7),
    (0x79, 7),
    (0x7a, 7),
    (0x7b, 7),
    (0x7ffe, 15),
    (0x7fc, 11),
    (0x3ffd, 14),
    (0x1ffd, 13),
    (0xffffffc, 28),
    (0xfffe6, 20),
    (0x3fffd2, 22),
    (0xfffe7, 20),
    (0xfffe8, 20),
    (0x3fffd3, 22),
    (0x3fffd4, 22),
    (0x3fffd5, 22),
    (0x7fffd9, 23),
    (0x3fffd6, 22),
    (0x7fffda, 23),
    (0x7fffdb, 23),
    (0x7fffdc, 23),
    (0x7fffdd, 23),
    (0x7fffde, 23),
    (0xffffeb, 24),
    (0x7fffdf, 23),
    (0xffffec, 24),
    (0xffffed, 24),
    (0x3fffd7, 22),
    (0x7fffe0, 23),
    (0xffffee, 24),
    (0x7fffe1, 23),
    (0x7fffe2, 23),
    (0x7fffe3, 23),
    (0x7fffe4, 23),
    (0x1fffdc, 21),
    (0x3fffd8, 22),
    (0x7fffe5, 23),
    (0x3fffd9, 22),
    (0x7fffe6, 23),
    (0x7fffe7, 23),
    (0xffffef, 24),
    (0x3fffda, 22),
    (0x1fffdd, 21),
    (0xfffe9, 20),
    (0x3fffdb, 22),
    (0x3fffdc, 22),
    (0x7fffe8, 23),
    (0x7fffe9, 23),
    (0x1fffde, 21),
    (0x7fffea, 23),
    (0x3fffdd, 22),
    (0x3fffde, 22),
    (0xfffff0, 24),
    (0x1fffdf, 21),
    (0x3fffdf, 22),
    (0x7fffeb, 23),
    (0x7fffec, 23),
    (0x1fffe0, 21),
    (0x1fffe1, 21),
    (0x3fffe0, 22),
    (0x1fffe2, 21),
    (0x7fffed, 23),
    (0x3fffe1, 22),
    (0x7fffee, 23),
    (0x7fffef, 23),
    (0xfffea, 20),
    (0x3fffe2, 22),
    (0x3fffe3, 22),
    (0x3fffe4, 22),
    (0x7ffff0, 23),
    (0x3fffe5, 22),
    (0x3fffe6, 22),
    (0x7ffff1, 23),
    (0x3ffffe0, 26),
    (0x3ffffe1, 26),
    (0xfffeb, 20),
    (0x7fff1, 19),
    (0x3fffe7, 22),
    (0x7ffff2, 23),
    (0x3fffe8, 22),
    (0x1ffffec, 25),
    (0x3ffffe2, 26),
    (0x3ffffe3, 26),
    (0x3ffffe4, 26),
    (0x7ffffde, 27),
    (0x7ffffdf, 27),
    (0x3ffffe5, 26),
    (0xfffff1, 24),
    (0x1ffffed, 25),
    (0x7fff2, 19),
    (0x1fffe3, 21),
    (0x3ffffe6, 26),
    (0x7ffffe0, 27),
    (0x7ffffe1, 27),
    (0x3ffffe7, 26),
    (0x7ffffe2, 27),
    (0xfffff2, 24),
    (0x1fffe4, 21),
    (0x1fffe5, 21),
    (0x3ffffe8, 26),
    (0x3ffffe9, 26),
    (0xffffffd, 28),
    (0x7ffffe3, 27),
    (0x7ffffe4, 27),
    (0x7ffffe5, 27),
    (0xfffec, 20),
    (0xfffff3, 24),
    (0xfffed, 20),
    (0x1fffe6, 21),
    (0x3fffe9, 22),
    (0x1fffe7, 21),
    (0x1fffe8, 21),
    (0x7ffff3, 23),
    (0x3fffea, 22),
    (0x3fffeb, 22),
    (0x1ffffee, 25),
    (0x1ffffef, 25),
    (0xfffff4, 24),
    (0xfffff5, 24),
    (0x3ffffea, 26),
    (0x7ffff4, 23),
    (0x3ffffeb, 26),
    (0x7ffffe6, 27),
    (0x3ffffec, 26),
    (0x3ffffed, 26),
    (0x7ffffe7, 27),
    (0x7ffffe8, 27),
    (0x7ffffe9, 27),
    (0x7ffffea, 27),
    (0x7ffffeb, 27),
    (0xffffffe, 28),
    (0x7ffffec, 27),
    (0x7ffffed, 27),
    (0x7ffffee, 27),
    (0x7ffffef, 27),
    (0x7fffff0, 27),
    (0x3ffffee, 26),
    (0x3fffffff, 30), // EOS (256)
];

#[derive(Clone, Copy)]
struct HuffmanNode {
    children: [u16; 2],
    symbol: u16, // 0..=255 for byte, 256 for EOS, u16::MAX for internal node
}

fn huffman_trie() -> &'static [HuffmanNode] {
    static TRIE: OnceLock<Vec<HuffmanNode>> = OnceLock::new();
    TRIE.get_or_init(|| {
        let mut nodes = vec![HuffmanNode {
            children: [0, 0],
            symbol: u16::MAX,
        }];
        for (sym, &(code, len)) in HUFFMAN_TABLE.iter().enumerate() {
            let mut cur = 0usize;
            for bit_pos in (0..len).rev() {
                let bit = ((code >> bit_pos) & 1) as usize;
                let mut next = usize::from(nodes[cur].children[bit]);
                if next == 0 {
                    next = nodes.len();
                    nodes.push(HuffmanNode {
                        children: [0, 0],
                        symbol: u16::MAX,
                    });
                    nodes[cur].children[bit] = next as u16;
                }
                cur = next;
            }
            nodes[cur].symbol = sym as u16;
        }
        nodes
    })
}

/// Decode an RFC 7541 Appendix B Huffman-encoded byte slice.
pub fn huffman_decode(encoded: &[u8]) -> Result<Vec<u8>, String> {
    let trie = huffman_trie();
    let mut out = Vec::with_capacity(encoded.len() * 2);
    let mut node_idx = 0usize;
    let mut pending_bits = 0u8;
    let mut pending_all_ones = true;

    for &byte in encoded {
        for shift in (0..8).rev() {
            let bit = ((byte >> shift) & 1) as usize;
            let next = usize::from(trie[node_idx].children[bit]);
            if next == 0 {
                return Err("invalid HPACK Huffman code sequence".into());
            }
            node_idx = next;
            pending_bits = pending_bits.saturating_add(1);
            if bit == 0 {
                pending_all_ones = false;
            }
            let sym = trie[node_idx].symbol;
            if sym != u16::MAX {
                if sym == 256 {
                    return Err("HPACK Huffman string contains EOS symbol".into());
                }
                out.push(sym as u8);
                node_idx = 0;
                pending_bits = 0;
                pending_all_ones = true;
            }
        }
    }
    if pending_bits > 0 && (!pending_all_ones || pending_bits > 7) {
        return Err("invalid HPACK Huffman padding".into());
    }
    Ok(out)
}

/// Encode bytes with the RFC 7541 Appendix B canonical Huffman table (padded with 1-bits).
pub fn huffman_encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut acc: u64 = 0;
    let mut nbits: u8 = 0;
    for &b in input {
        let (code, len) = HUFFMAN_TABLE[usize::from(b)];
        acc = (acc << len) | u64::from(code);
        nbits += len;
        while nbits >= 8 {
            nbits -= 8;
            out.push(((acc >> nbits) & 0xff) as u8);
        }
    }
    if nbits > 0 {
        let pad = 8 - nbits;
        let last = ((acc << pad) | ((1u64 << pad) - 1)) & 0xff;
        out.push(last as u8);
    }
    out
}

/// Encode an HPACK integer with an `N`-bit prefix (RFC 7541 §5.1).
pub fn hpack_encode_int(out: &mut Vec<u8>, prefix_bits: u8, prefix_flags: u8, value: usize) {
    let max_prefix = (1usize << prefix_bits) - 1;
    if value < max_prefix {
        out.push(prefix_flags | (value as u8));
        return;
    }
    out.push(prefix_flags | (max_prefix as u8));
    let mut rem = value - max_prefix;
    while rem >= 128 {
        out.push(((rem & 0x7f) as u8) | 0x80);
        rem >>= 7;
    }
    out.push(rem as u8);
}

/// Decode an HPACK integer with an `N`-bit prefix (RFC 7541 §5.1).
pub fn hpack_decode_int(input: &[u8], pos: &mut usize, prefix_bits: u8) -> Result<usize, String> {
    if *pos >= input.len() {
        return Err("truncated HPACK integer".into());
    }
    let max_prefix = (1usize << prefix_bits) - 1;
    let first = usize::from(input[*pos]) & max_prefix;
    *pos += 1;
    if first < max_prefix {
        return Ok(first);
    }
    let mut value = first;
    let mut shift = 0u32;
    loop {
        if *pos >= input.len() {
            return Err("truncated HPACK multi-byte integer".into());
        }
        let b = input[*pos];
        *pos += 1;
        if shift >= 28 {
            return Err("HPACK integer overflow".into());
        }
        let add = usize::from(b & 0x7f) << shift;
        value = value
            .checked_add(add)
            .ok_or_else(|| "HPACK integer overflow".to_string())?;
        if b & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
}

fn hpack_decode_string(input: &[u8], pos: &mut usize) -> Result<String, String> {
    if *pos >= input.len() {
        return Err("truncated HPACK string length".into());
    }
    let huffman = (input[*pos] & 0x80) != 0;
    let len = hpack_decode_int(input, pos, 7)?;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| "HPACK string length overflow".to_string())?;
    if end > input.len() {
        return Err("truncated HPACK string bytes".into());
    }
    let raw = &input[*pos..end];
    *pos = end;
    let bytes = if huffman {
        huffman_decode(raw)?
    } else {
        raw.to_vec()
    };
    String::from_utf8(bytes).map_err(|_| "HPACK header string is not valid UTF-8".into())
}

fn hpack_encode_string(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    hpack_encode_int(out, 7, 0x00, bytes.len());
    out.extend_from_slice(bytes);
}

/// Stateful RFC 7541 HPACK header block decoder with dynamic table support.
#[derive(Debug, Clone)]
pub struct HpackDecoder {
    dynamic: VecDeque<(String, String)>,
    size: usize,
    max_size: usize,
    protocol_max_size: usize,
}

impl HpackDecoder {
    pub fn new(max_size: usize) -> Self {
        let cap = max_size.min(MAX_HPACK_TABLE_SIZE);
        Self {
            dynamic: VecDeque::new(),
            size: 0,
            max_size: cap,
            protocol_max_size: cap,
        }
    }

    pub fn set_protocol_max_size(&mut self, max_size: usize) {
        let cap = max_size.min(MAX_HPACK_TABLE_SIZE);
        self.protocol_max_size = cap;
        if self.max_size > cap {
            self.max_size = cap;
            self.evict();
        }
    }

    fn lookup(&self, index: usize) -> Result<(String, String), String> {
        if index == 0 {
            return Err("HPACK index 0 is invalid".into());
        }
        if index <= HPACK_STATIC_TABLE.len() {
            let (k, v) = HPACK_STATIC_TABLE[index - 1];
            return Ok((k.to_string(), v.to_string()));
        }
        let dyn_idx = index - HPACK_STATIC_TABLE.len() - 1;
        self.dynamic
            .get(dyn_idx)
            .cloned()
            .ok_or_else(|| format!("HPACK index {index} out of range"))
    }

    fn insert(&mut self, name: String, value: String) {
        let entry_size = name.len() + value.len() + 32;
        if entry_size > self.max_size {
            self.dynamic.clear();
            self.size = 0;
            return;
        }
        self.dynamic.push_front((name, value));
        self.size += entry_size;
        self.evict();
    }

    fn evict(&mut self) {
        while self.size > self.max_size {
            let Some((k, v)) = self.dynamic.pop_back() else {
                self.size = 0;
                break;
            };
            self.size = self.size.saturating_sub(k.len() + v.len() + 32);
        }
    }

    /// Decode an HPACK header block fragment into `(name, value)` pairs.
    pub fn decode_block(&mut self, block: &[u8]) -> Result<Vec<(String, String)>, String> {
        let mut headers = Vec::new();
        let mut pos = 0usize;
        let mut saw_header = false;
        while pos < block.len() {
            let first = block[pos];
            if first & 0x80 != 0 {
                // Indexed Header Field Representation (RFC 7541 §6.1).
                let idx = hpack_decode_int(block, &mut pos, 7)?;
                let (k, v) = self.lookup(idx)?;
                headers.push((k, v));
                saw_header = true;
            } else if first & 0xc0 == 0x40 {
                // Literal Header Field with Incremental Indexing (RFC 7541 §6.2.1).
                let idx = hpack_decode_int(block, &mut pos, 6)?;
                let name = if idx == 0 {
                    hpack_decode_string(block, &mut pos)?
                } else {
                    self.lookup(idx)?.0
                };
                let value = hpack_decode_string(block, &mut pos)?;
                self.insert(name.clone(), value.clone());
                headers.push((name, value));
                saw_header = true;
            } else if first & 0xe0 == 0x20 {
                // Dynamic Table Size Update (RFC 7541 §6.3).
                if saw_header {
                    return Err("HPACK dynamic table size update after header field".into());
                }
                let new_max = hpack_decode_int(block, &mut pos, 5)?;
                if new_max > self.protocol_max_size {
                    return Err(format!(
                        "HPACK dynamic table size {new_max} exceeds limit {}",
                        self.protocol_max_size
                    ));
                }
                self.max_size = new_max;
                self.evict();
            } else {
                // Literal Header Field without Indexing (§6.2.2) or Never Indexed (§6.2.3).
                let idx = hpack_decode_int(block, &mut pos, 4)?;
                let name = if idx == 0 {
                    hpack_decode_string(block, &mut pos)?
                } else {
                    self.lookup(idx)?.0
                };
                let value = hpack_decode_string(block, &mut pos)?;
                headers.push((name, value));
                saw_header = true;
            }
            if headers.len() > 512 {
                return Err("HTTP/2 header list exceeds 512 entries".into());
            }
        }
        Ok(headers)
    }
}

/// Stateless RFC 7541 HPACK encoder using static-table exact/name indexing + literal fields.
#[derive(Debug, Default, Clone)]
pub struct HpackEncoder;

impl HpackEncoder {
    pub fn new() -> Self {
        Self
    }

    /// Encode header `(name, value)` pairs into an RFC 7541 header block.
    pub fn encode_block(&self, headers: &[(String, String)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(headers.len() * 24);
        for (name, value) in headers {
            let lower = name.to_ascii_lowercase();
            // Exact static match -> Indexed Header Field (1xxxxxxx).
            if let Some(pos) = HPACK_STATIC_TABLE
                .iter()
                .position(|&(k, v)| k == lower && v == value.as_str())
            {
                hpack_encode_int(&mut out, 7, 0x80, pos + 1);
                continue;
            }
            let never_index = matches!(
                lower.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
            );
            let prefix_flag = if never_index { 0x10 } else { 0x00 };
            if let Some(pos) = HPACK_STATIC_TABLE.iter().position(|&(k, _)| k == lower) {
                hpack_encode_int(&mut out, 4, prefix_flag, pos + 1);
                hpack_encode_string(&mut out, value);
            } else {
                out.push(prefix_flag);
                hpack_encode_string(&mut out, &lower);
                hpack_encode_string(&mut out, value);
            }
        }
        out
    }
}

fn is_forbidden_h2_header(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade"
    )
}

// ---------------------------------------------------------------------------
// HTTP/2 Server Loop (RFC 9113)
// ---------------------------------------------------------------------------

struct ServerStreamState {
    header_block: Vec<u8>,
    headers_complete: bool,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    end_stream: bool,
    peer_window: i64,
    too_large: bool,
}

fn enforce_server_continuation<S: Write>(
    stream: &mut S,
    frame: &H2Frame,
    pending_continuation: Option<u32>,
    last_stream_id: u32,
) -> Result<(), String> {
    if let Some(expected_sid) = pending_continuation {
        if frame.frame_type != FRAME_CONTINUATION || frame.stream_id != expected_sid {
            let _ = write_goaway(stream, last_stream_id, ERR_PROTOCOL_ERROR);
            let _ = stream.flush();
            return Err("HTTP/2 expected CONTINUATION frame".into());
        }
    } else if frame.frame_type == FRAME_CONTINUATION {
        let _ = write_goaway(stream, last_stream_id, ERR_PROTOCOL_ERROR);
        let _ = stream.flush();
        return Err("HTTP/2 unexpected CONTINUATION frame".into());
    }
    Ok(())
}

/// Serve HTTP/2 requests synchronously on `stream` (`h2` over TLS or `h2c` over TCP).
///
/// Reads the 24-byte client connection preface, exchanges `SETTINGS` / `SETTINGS ACK`,
/// responds to `PING`, handles `WINDOW_UPDATE`, `PRIORITY`, `RST_STREAM`, `GOAWAY`,
/// reassembles `HEADERS` + `CONTINUATION` + `DATA` per stream (continuously issuing
/// connection and stream `WINDOW_UPDATE` frames so large bodies never stall), invokes
/// `handler(H2Request) -> H2Response`, and streams flow-controlled response frames.
pub fn serve_h2_connection<S, F>(
    mut stream: S,
    max_body_bytes: usize,
    mut handler: F,
) -> Result<(), String>
where
    S: Read + Write,
    F: FnMut(H2Request) -> H2Response,
{
    let mut preface = [0u8; 24];
    read_exact_retry(&mut stream, &mut preface)
        .map_err(|e| format!("HTTP/2 client preface read failed: {e}"))?;
    if &preface != H2_PREFACE {
        return Err("invalid HTTP/2 client connection preface".into());
    }

    // Server connection preface: SETTINGS + connection-level WINDOW_UPDATE.
    write_settings(
        &mut stream,
        &[
            (
                SETTINGS_MAX_CONCURRENT_STREAMS,
                MAX_CONCURRENT_STREAMS as u32,
            ),
            (SETTINGS_INITIAL_WINDOW_SIZE, TARGET_RECV_WINDOW_SIZE),
            (SETTINGS_MAX_FRAME_SIZE, DEFAULT_MAX_FRAME_SIZE as u32),
        ],
    )?;
    let conn_win_bump = TARGET_RECV_WINDOW_SIZE.saturating_sub(DEFAULT_INITIAL_WINDOW_SIZE as u32);
    write_window_update(&mut stream, 0, conn_win_bump)?;
    stream
        .flush()
        .map_err(|e| format!("HTTP/2 flush server preface: {e}"))?;

    let mut hpack_dec = HpackDecoder::new(4096);
    let hpack_enc = HpackEncoder::new();
    let mut peer_max_frame_size = DEFAULT_MAX_FRAME_SIZE;
    let mut peer_conn_window = DEFAULT_INITIAL_WINDOW_SIZE;
    let mut peer_initial_stream_window = DEFAULT_INITIAL_WINDOW_SIZE;
    let mut streams: BTreeMap<u32, ServerStreamState> = BTreeMap::new();
    let mut ready_queue: VecDeque<u32> = VecDeque::new();
    let mut pending_continuation: Option<u32> = None;
    let mut last_stream_id: u32 = 0;

    'conn: while let Some(frame) = read_frame(&mut stream, DEFAULT_MAX_FRAME_SIZE)? {
        enforce_server_continuation(&mut stream, &frame, pending_continuation, last_stream_id)?;
        let stop = process_server_frame(
            &mut stream,
            frame,
            max_body_bytes,
            &mut hpack_dec,
            &mut peer_max_frame_size,
            &mut peer_conn_window,
            &mut peer_initial_stream_window,
            &mut streams,
            &mut pending_continuation,
            &mut last_stream_id,
            &mut ready_queue,
        )?;
        if stop {
            break;
        }
        while let Some(sid) = ready_queue.pop_front() {
            let Some(st) = streams.remove(&sid) else {
                continue;
            };
            let resp = if st.too_large {
                H2Response {
                    status: 413,
                    headers: vec![("content-type".into(), "text/plain; charset=utf-8".into())],
                    body: format!("Payload Too Large (max {max_body_bytes} bytes)\n").into_bytes(),
                }
            } else {
                match build_h2_request(&st.headers, st.body) {
                    Ok(req) => handler(req),
                    Err(msg) => H2Response {
                        status: 400,
                        headers: vec![("content-type".into(), "text/plain; charset=utf-8".into())],
                        body: format!("Bad Request: {msg}\n").into_bytes(),
                    },
                }
            };
            let is_head = st
                .headers
                .iter()
                .any(|(k, v)| k == ":method" && v.eq_ignore_ascii_case("HEAD"));
            let goaway = send_server_response(
                &mut stream,
                sid,
                &resp,
                is_head,
                &hpack_enc,
                st.peer_window,
                &mut peer_max_frame_size,
                &mut peer_conn_window,
                &mut peer_initial_stream_window,
                max_body_bytes,
                &mut hpack_dec,
                &mut streams,
                &mut pending_continuation,
                &mut last_stream_id,
                &mut ready_queue,
            )?;
            if goaway {
                break 'conn;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn process_server_frame<S: Read + Write>(
    stream: &mut S,
    frame: H2Frame,
    max_body_bytes: usize,
    hpack_dec: &mut HpackDecoder,
    peer_max_frame_size: &mut usize,
    peer_conn_window: &mut i64,
    peer_initial_stream_window: &mut i64,
    streams: &mut BTreeMap<u32, ServerStreamState>,
    pending_continuation: &mut Option<u32>,
    last_stream_id: &mut u32,
    ready_queue: &mut VecDeque<u32>,
) -> Result<bool, String> {
    match frame.frame_type {
        FRAME_SETTINGS => {
            if frame.stream_id != 0 {
                let _ = write_goaway(stream, *last_stream_id, ERR_PROTOCOL_ERROR);
                let _ = stream.flush();
                return Err("SETTINGS frame on non-zero stream".into());
            }
            if frame.flags & FLAG_ACK != 0 {
                if !frame.payload.is_empty() {
                    let _ = write_goaway(stream, *last_stream_id, ERR_FRAME_SIZE_ERROR);
                    let _ = stream.flush();
                    return Err("SETTINGS ACK with non-empty payload".into());
                }
                return Ok(false);
            }
            if frame.payload.len() % 6 != 0 {
                let _ = write_goaway(stream, *last_stream_id, ERR_FRAME_SIZE_ERROR);
                let _ = stream.flush();
                return Err("SETTINGS payload length not a multiple of 6".into());
            }
            for chunk in frame.payload.chunks_exact(6) {
                let id = u16::from_be_bytes([chunk[0], chunk[1]]);
                let val = u32::from_be_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]);
                match id {
                    SETTINGS_INITIAL_WINDOW_SIZE => {
                        if val > MAX_FLOW_CONTROL_WINDOW as u32 {
                            let _ = write_goaway(stream, *last_stream_id, ERR_FLOW_CONTROL_ERROR);
                            let _ = stream.flush();
                            return Err("SETTINGS_INITIAL_WINDOW_SIZE exceeds 2^31-1".into());
                        }
                        let delta = i64::from(val) - *peer_initial_stream_window;
                        *peer_initial_stream_window = i64::from(val);
                        for st in streams.values_mut() {
                            st.peer_window += delta;
                            if st.peer_window > MAX_FLOW_CONTROL_WINDOW {
                                let _ =
                                    write_goaway(stream, *last_stream_id, ERR_FLOW_CONTROL_ERROR);
                                let _ = stream.flush();
                                return Err(
                                    "HTTP/2 stream flow-control window exceeded 2^31-1".into()
                                );
                            }
                        }
                    }
                    SETTINGS_MAX_FRAME_SIZE => {
                        let sz = val as usize;
                        if !(DEFAULT_MAX_FRAME_SIZE..=MAX_ALLOWED_FRAME_SIZE).contains(&sz) {
                            let _ = write_goaway(stream, *last_stream_id, ERR_PROTOCOL_ERROR);
                            let _ = stream.flush();
                            return Err("invalid SETTINGS_MAX_FRAME_SIZE".into());
                        }
                        *peer_max_frame_size = sz;
                    }
                    SETTINGS_HEADER_TABLE_SIZE => {
                        // Peer's decoder table size; our encoder uses static table only.
                    }
                    _ => {}
                }
            }
            write_frame(stream, FRAME_SETTINGS, FLAG_ACK, 0, &[])?;
            stream.flush().map_err(|e| format!("HTTP/2 flush: {e}"))?;
        }
        FRAME_PING => {
            if frame.stream_id != 0 || frame.payload.len() != 8 {
                let _ = write_goaway(stream, *last_stream_id, ERR_FRAME_SIZE_ERROR);
                let _ = stream.flush();
                return Err("invalid PING frame".into());
            }
            if frame.flags & FLAG_ACK == 0 {
                write_frame(stream, FRAME_PING, FLAG_ACK, 0, &frame.payload)?;
                stream.flush().map_err(|e| format!("HTTP/2 flush: {e}"))?;
            }
        }
        FRAME_WINDOW_UPDATE => {
            if frame.payload.len() != 4 {
                let _ = write_goaway(stream, *last_stream_id, ERR_FRAME_SIZE_ERROR);
                let _ = stream.flush();
                return Err("invalid WINDOW_UPDATE frame size".into());
            }
            let inc = u32::from_be_bytes([
                frame.payload[0] & 0x7f,
                frame.payload[1],
                frame.payload[2],
                frame.payload[3],
            ]);
            if inc == 0 {
                if frame.stream_id == 0 {
                    let _ = write_goaway(stream, *last_stream_id, ERR_PROTOCOL_ERROR);
                    let _ = stream.flush();
                    return Err("zero WINDOW_UPDATE increment".into());
                }
                let _ = write_rst_stream(stream, frame.stream_id, ERR_PROTOCOL_ERROR);
                let _ = stream.flush();
                streams.remove(&frame.stream_id);
                ready_queue.retain(|&id| id != frame.stream_id);
                return Ok(false);
            }
            if frame.stream_id == 0 {
                let next = *peer_conn_window + i64::from(inc);
                if next > MAX_FLOW_CONTROL_WINDOW {
                    let _ = write_goaway(stream, *last_stream_id, ERR_FLOW_CONTROL_ERROR);
                    let _ = stream.flush();
                    return Err("HTTP/2 connection flow-control window exceeded 2^31-1".into());
                }
                *peer_conn_window = next;
            } else if let Some(st) = streams.get_mut(&frame.stream_id) {
                let next = st.peer_window + i64::from(inc);
                if next > MAX_FLOW_CONTROL_WINDOW {
                    let _ = write_rst_stream(stream, frame.stream_id, ERR_FLOW_CONTROL_ERROR);
                    let _ = stream.flush();
                    streams.remove(&frame.stream_id);
                    ready_queue.retain(|&id| id != frame.stream_id);
                    return Ok(false);
                }
                st.peer_window = next;
            }
        }
        FRAME_PRIORITY => {
            // Priority hints are advisory (deprecated in RFC 9113 §5.3).
        }
        FRAME_RST_STREAM => {
            streams.remove(&frame.stream_id);
            ready_queue.retain(|&id| id != frame.stream_id);
        }
        FRAME_GOAWAY => {
            return Ok(true);
        }
        FRAME_HEADERS => {
            if frame.stream_id == 0 || frame.stream_id % 2 == 0 {
                let _ = write_goaway(stream, *last_stream_id, ERR_PROTOCOL_ERROR);
                let _ = stream.flush();
                return Err("invalid client stream ID on HEADERS".into());
            }
            let is_new_stream = !streams.contains_key(&frame.stream_id);
            if is_new_stream {
                // RFC 9113 §5.1.1: newly established client stream IDs MUST increase monotonically.
                if frame.stream_id <= *last_stream_id {
                    let _ = write_goaway(stream, *last_stream_id, ERR_PROTOCOL_ERROR);
                    let _ = stream.flush();
                    return Err("HTTP/2 non-monotonic client stream ID".into());
                }
                if streams.len() >= MAX_CONCURRENT_STREAMS {
                    let frag = strip_headers_framing(&frame.payload, frame.flags)?;
                    *last_stream_id = frame.stream_id;
                    write_rst_stream(stream, frame.stream_id, ERR_REFUSED_STREAM)?;
                    stream.flush().map_err(|e| format!("HTTP/2 flush: {e}"))?;
                    if frame.flags & FLAG_END_HEADERS != 0 {
                        if frag.len() <= MAX_HEADER_BLOCK_BYTES {
                            let _ = hpack_dec.decode_block(frag)?;
                        }
                        return Ok(false);
                    }
                    let _ = write_goaway(stream, *last_stream_id, ERR_ENHANCE_YOUR_CALM);
                    let _ = stream.flush();
                    return Ok(true);
                }
            }
            let frag = strip_headers_framing(&frame.payload, frame.flags)?;
            if frag.len() > MAX_HEADER_BLOCK_BYTES {
                let _ = write_goaway(stream, *last_stream_id, ERR_ENHANCE_YOUR_CALM);
                let _ = stream.flush();
                return Err("HTTP/2 header block exceeds cap".into());
            }
            *last_stream_id = (*last_stream_id).max(frame.stream_id);
            let end_stream = frame.flags & FLAG_END_STREAM != 0;
            let end_headers = frame.flags & FLAG_END_HEADERS != 0;
            let entry = streams
                .entry(frame.stream_id)
                .or_insert_with(|| ServerStreamState {
                    header_block: Vec::new(),
                    headers_complete: false,
                    headers: Vec::new(),
                    body: Vec::new(),
                    end_stream: false,
                    peer_window: *peer_initial_stream_window,
                    too_large: false,
                });
            if entry.header_block.len().saturating_add(frag.len()) > MAX_HEADER_BLOCK_BYTES {
                let _ = write_goaway(stream, *last_stream_id, ERR_ENHANCE_YOUR_CALM);
                let _ = stream.flush();
                return Err("HTTP/2 header block exceeds cap".into());
            }
            entry.header_block.extend_from_slice(frag);
            if end_stream {
                entry.end_stream = true;
            }
            if end_headers {
                let decoded = hpack_dec.decode_block(&entry.header_block)?;
                entry.header_block.clear();
                // Trailing HEADERS do not overwrite initial request pseudo-headers.
                if !entry.headers_complete {
                    entry.headers = decoded;
                    entry.headers_complete = true;
                }
                if entry.end_stream && !ready_queue.contains(&frame.stream_id) {
                    ready_queue.push_back(frame.stream_id);
                }
            } else {
                *pending_continuation = Some(frame.stream_id);
            }
        }
        FRAME_CONTINUATION => {
            let sid = frame.stream_id;
            let Some(entry) = streams.get_mut(&sid) else {
                let _ = write_goaway(stream, *last_stream_id, ERR_PROTOCOL_ERROR);
                let _ = stream.flush();
                return Err("unexpected CONTINUATION frame".into());
            };
            if entry.header_block.len().saturating_add(frame.payload.len()) > MAX_HEADER_BLOCK_BYTES
            {
                let _ = write_goaway(stream, *last_stream_id, ERR_ENHANCE_YOUR_CALM);
                let _ = stream.flush();
                return Err("HTTP/2 header block exceeds cap".into());
            }
            entry.header_block.extend_from_slice(&frame.payload);
            if frame.flags & FLAG_END_HEADERS != 0 {
                *pending_continuation = None;
                let decoded = hpack_dec.decode_block(&entry.header_block)?;
                entry.header_block.clear();
                if !entry.headers_complete {
                    entry.headers = decoded;
                    entry.headers_complete = true;
                }
                if entry.end_stream && !ready_queue.contains(&sid) {
                    ready_queue.push_back(sid);
                }
            }
        }
        FRAME_DATA => {
            if frame.stream_id == 0 {
                let _ = write_goaway(stream, *last_stream_id, ERR_PROTOCOL_ERROR);
                let _ = stream.flush();
                return Err("DATA frame on stream 0".into());
            }
            let flow_len = frame.payload.len() as u32;
            let data = strip_padding(&frame.payload, frame.flags)?;
            let end_stream = frame.flags & FLAG_END_STREAM != 0;
            let known_stream = streams.contains_key(&frame.stream_id);
            if flow_len > 0 {
                write_window_update(stream, 0, flow_len)?;
                // Never issue stream-level WINDOW_UPDATE for closed/unknown streams.
                if known_stream && !end_stream {
                    write_window_update(stream, frame.stream_id, flow_len)?;
                }
                stream.flush().map_err(|e| format!("HTTP/2 flush: {e}"))?;
            }
            if let Some(entry) = streams.get_mut(&frame.stream_id) {
                if !entry.too_large {
                    if entry.body.len().saturating_add(data.len()) > max_body_bytes {
                        entry.too_large = true;
                        entry.body.clear();
                    } else {
                        entry.body.extend_from_slice(data);
                    }
                }
                if end_stream {
                    entry.end_stream = true;
                    if entry.headers_complete && !ready_queue.contains(&frame.stream_id) {
                        ready_queue.push_back(frame.stream_id);
                    }
                }
            }
        }
        _ => {
            // Unknown extension frames MUST be ignored per RFC 9113 §4.1.
        }
    }
    Ok(false)
}

fn build_h2_request(headers: &[(String, String)], body: Vec<u8>) -> Result<H2Request, String> {
    let mut method = None;
    let mut path = None;
    let mut scheme = None;
    let mut authority = None;
    let mut regular = Vec::new();
    for (k, v) in headers {
        match k.as_str() {
            ":method" => method = Some(v.clone()),
            ":path" => path = Some(v.clone()),
            ":scheme" => scheme = Some(v.clone()),
            ":authority" => authority = Some(v.clone()),
            _ if k.starts_with(':') => {}
            _ => regular.push((k.clone(), v.clone())),
        }
    }
    let method = method.ok_or_else(|| "missing :method pseudo-header".to_string())?;
    let path = path.ok_or_else(|| "missing :path pseudo-header".to_string())?;
    let scheme = scheme.unwrap_or_else(|| "http".into());
    let authority = authority
        .or_else(|| {
            regular
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("host"))
                .map(|(_, v)| v.clone())
        })
        .unwrap_or_default();
    Ok(H2Request {
        method,
        path,
        scheme,
        authority,
        headers: regular,
        body,
    })
}

#[allow(clippy::too_many_arguments)]
fn send_server_response<S: Read + Write>(
    stream: &mut S,
    stream_id: u32,
    resp: &H2Response,
    is_head: bool,
    hpack_enc: &HpackEncoder,
    mut stream_window: i64,
    peer_max_frame_size: &mut usize,
    peer_conn_window: &mut i64,
    peer_initial_stream_window: &mut i64,
    max_body_bytes: usize,
    hpack_dec: &mut HpackDecoder,
    streams: &mut BTreeMap<u32, ServerStreamState>,
    pending_continuation: &mut Option<u32>,
    last_stream_id: &mut u32,
    ready_queue: &mut VecDeque<u32>,
) -> Result<bool, String> {
    let mut hdrs = Vec::with_capacity(resp.headers.len() + 2);
    hdrs.push((":status".to_string(), resp.status.to_string()));
    // RFC 9110 §8.6: MUST NOT send Content-Length in 1xx or 204 responses.
    let forbid_content_length = resp.status == 204 || (100..200).contains(&resp.status);
    let mut has_cl = false;
    for (k, v) in &resp.headers {
        let lower = k.to_ascii_lowercase();
        if is_forbidden_h2_header(&lower) || lower.starts_with(':') {
            continue;
        }
        if lower == "content-length" {
            if forbid_content_length {
                continue;
            }
            has_cl = true;
        }
        hdrs.push((lower, v.clone()));
    }
    if !has_cl && !forbid_content_length {
        hdrs.push(("content-length".to_string(), resp.body.len().to_string()));
    }
    let block = hpack_enc.encode_block(&hdrs);
    let send_body = !is_head && !resp.body.is_empty() && !matches!(resp.status, 204 | 304);
    write_header_block(stream, stream_id, &block, !send_body, *peer_max_frame_size)?;
    if !send_body {
        stream.flush().map_err(|e| format!("HTTP/2 flush: {e}"))?;
        return Ok(false);
    }

    let mut offset = 0usize;
    let mut non_progress_frames = 0usize;
    while offset < resp.body.len() {
        let avail = (*peer_conn_window).min(stream_window);
        if avail <= 0 {
            non_progress_frames += 1;
            if non_progress_frames > MAX_FLOW_CONTROL_WAIT_FRAMES {
                let _ = write_goaway(stream, *last_stream_id, ERR_ENHANCE_YOUR_CALM);
                let _ = stream.flush();
                return Err("HTTP/2 flow-control wait exceeded control-frame limit".into());
            }
            stream.flush().map_err(|e| format!("HTTP/2 flush: {e}"))?;
            let Some(frame) = read_frame(stream, DEFAULT_MAX_FRAME_SIZE)? else {
                return Ok(true);
            };
            enforce_server_continuation(stream, &frame, *pending_continuation, *last_stream_id)?;
            if frame.frame_type == FRAME_WINDOW_UPDATE && frame.stream_id == stream_id {
                if frame.payload.len() != 4 {
                    let _ = write_goaway(stream, *last_stream_id, ERR_FRAME_SIZE_ERROR);
                    let _ = stream.flush();
                    return Err("invalid WINDOW_UPDATE frame".into());
                }
                let inc = u32::from_be_bytes([
                    frame.payload[0] & 0x7f,
                    frame.payload[1],
                    frame.payload[2],
                    frame.payload[3],
                ]);
                if inc == 0 {
                    let _ = write_rst_stream(stream, stream_id, ERR_PROTOCOL_ERROR);
                    let _ = stream.flush();
                    return Ok(false);
                }
                let next = stream_window + i64::from(inc);
                if next > MAX_FLOW_CONTROL_WINDOW {
                    let _ = write_rst_stream(stream, stream_id, ERR_FLOW_CONTROL_ERROR);
                    let _ = stream.flush();
                    return Ok(false);
                }
                stream_window = next;
                continue;
            }
            if frame.frame_type == FRAME_RST_STREAM && frame.stream_id == stream_id {
                return Ok(false);
            }
            let prev_init = *peer_initial_stream_window;
            let stop = process_server_frame(
                stream,
                frame,
                max_body_bytes,
                hpack_dec,
                peer_max_frame_size,
                peer_conn_window,
                peer_initial_stream_window,
                streams,
                pending_continuation,
                last_stream_id,
                ready_queue,
            )?;
            stream_window += *peer_initial_stream_window - prev_init;
            if stream_window > MAX_FLOW_CONTROL_WINDOW {
                let _ = write_rst_stream(stream, stream_id, ERR_FLOW_CONTROL_ERROR);
                let _ = stream.flush();
                return Ok(false);
            }
            if stop {
                return Ok(true);
            }
            continue;
        }
        non_progress_frames = 0;
        let max_chunk = (*peer_max_frame_size).min(avail as usize);
        let remaining = resp.body.len() - offset;
        let chunk_len = remaining.min(max_chunk);
        let end_flags = if offset + chunk_len == resp.body.len() {
            FLAG_END_STREAM
        } else {
            0
        };
        write_frame(
            stream,
            FRAME_DATA,
            end_flags,
            stream_id,
            &resp.body[offset..offset + chunk_len],
        )?;
        *peer_conn_window -= chunk_len as i64;
        stream_window -= chunk_len as i64;
        offset += chunk_len;
    }
    stream.flush().map_err(|e| format!("HTTP/2 flush: {e}"))?;
    Ok(false)
}

// ---------------------------------------------------------------------------
// HTTP/2 Client Round-Trip (RFC 9113)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ClientRespState {
    header_block: Vec<u8>,
    status: Option<u16>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    done: bool,
    saw_end_stream: bool,
    pending_continuation: Option<u32>,
}

/// Execute one synchronous RFC 9113 HTTP/2 request/response exchange on `stream`.
pub fn h2_client_roundtrip<S: Read + Write>(
    mut stream: S,
    req: &H2Request,
) -> Result<H2Response, String> {
    write_all_retry(&mut stream, H2_PREFACE).map_err(|e| format!("HTTP/2 write preface: {e}"))?;
    write_settings(
        &mut stream,
        &[
            (SETTINGS_ENABLE_PUSH, 0),
            (SETTINGS_INITIAL_WINDOW_SIZE, TARGET_RECV_WINDOW_SIZE),
            (SETTINGS_MAX_FRAME_SIZE, DEFAULT_MAX_FRAME_SIZE as u32),
        ],
    )?;
    let conn_win_bump = TARGET_RECV_WINDOW_SIZE.saturating_sub(DEFAULT_INITIAL_WINDOW_SIZE as u32);
    write_window_update(&mut stream, 0, conn_win_bump)?;

    let hpack_enc = HpackEncoder::new();
    let mut hdrs = Vec::with_capacity(req.headers.len() + 4);
    hdrs.push((":method".into(), req.method.clone()));
    hdrs.push((":path".into(), req.path.clone()));
    hdrs.push((":scheme".into(), req.scheme.clone()));
    hdrs.push((":authority".into(), req.authority.clone()));
    for (k, v) in &req.headers {
        let lower = k.to_ascii_lowercase();
        if is_forbidden_h2_header(&lower) || lower == "host" || lower.starts_with(':') {
            continue;
        }
        hdrs.push((lower, v.clone()));
    }
    let block = hpack_enc.encode_block(&hdrs);
    let stream_id = 1u32;
    let mut server_max_frame_size = DEFAULT_MAX_FRAME_SIZE;
    let mut server_conn_window = DEFAULT_INITIAL_WINDOW_SIZE;
    let mut server_stream_window = DEFAULT_INITIAL_WINDOW_SIZE;
    let mut server_initial_stream_window = DEFAULT_INITIAL_WINDOW_SIZE;

    write_header_block(
        &mut stream,
        stream_id,
        &block,
        req.body.is_empty(),
        server_max_frame_size,
    )?;

    let mut hpack_dec = HpackDecoder::new(4096);
    let mut resp = ClientRespState::default();

    // Stream request body respecting server connection & stream flow-control windows.
    let mut sent = 0usize;
    while sent < req.body.len() {
        let avail = server_conn_window.min(server_stream_window);
        if avail <= 0 {
            stream
                .flush()
                .map_err(|e| format!("HTTP/2 client flush: {e}"))?;
            let Some(frame) = read_frame(&mut stream, DEFAULT_MAX_FRAME_SIZE)? else {
                return Err("HTTP/2 server closed connection during request body upload".into());
            };
            let closed = process_client_frame(
                &mut stream,
                frame,
                stream_id,
                &mut hpack_dec,
                &mut server_max_frame_size,
                &mut server_conn_window,
                &mut server_stream_window,
                &mut server_initial_stream_window,
                &mut resp,
            )?;
            if resp.done || closed {
                break;
            }
            continue;
        }
        let max_chunk = server_max_frame_size.min(avail as usize);
        let chunk_len = (req.body.len() - sent).min(max_chunk);
        let flags = if sent + chunk_len == req.body.len() {
            FLAG_END_STREAM
        } else {
            0
        };
        write_frame(
            &mut stream,
            FRAME_DATA,
            flags,
            stream_id,
            &req.body[sent..sent + chunk_len],
        )?;
        server_conn_window -= chunk_len as i64;
        server_stream_window -= chunk_len as i64;
        sent += chunk_len;
    }
    stream
        .flush()
        .map_err(|e| format!("HTTP/2 client flush: {e}"))?;

    while !resp.done {
        let Some(frame) = read_frame(&mut stream, DEFAULT_MAX_FRAME_SIZE)? else {
            break;
        };
        let closed = process_client_frame(
            &mut stream,
            frame,
            stream_id,
            &mut hpack_dec,
            &mut server_max_frame_size,
            &mut server_conn_window,
            &mut server_stream_window,
            &mut server_initial_stream_window,
            &mut resp,
        )?;
        if closed {
            break;
        }
    }

    if resp.pending_continuation.is_some() {
        return Err("HTTP/2 peer closed connection before END_HEADERS".into());
    }

    let _ = write_goaway(&mut stream, 0, ERR_NO_ERROR);
    let _ = stream.flush();

    let status = resp
        .status
        .ok_or_else(|| "HTTP/2 response missing :status header".to_string())?;
    Ok(H2Response {
        status,
        headers: resp.headers,
        body: resp.body,
    })
}

#[allow(clippy::too_many_arguments)]
fn process_client_frame<S: Read + Write>(
    stream: &mut S,
    frame: H2Frame,
    stream_id: u32,
    hpack_dec: &mut HpackDecoder,
    server_max_frame_size: &mut usize,
    server_conn_window: &mut i64,
    server_stream_window: &mut i64,
    server_initial_stream_window: &mut i64,
    resp: &mut ClientRespState,
) -> Result<bool, String> {
    if let Some(expected_sid) = resp.pending_continuation {
        if frame.frame_type != FRAME_CONTINUATION || frame.stream_id != expected_sid {
            let _ = write_goaway(stream, 0, ERR_PROTOCOL_ERROR);
            let _ = stream.flush();
            return Err("HTTP/2 expected CONTINUATION frame from peer".into());
        }
    } else if frame.frame_type == FRAME_CONTINUATION {
        let _ = write_goaway(stream, 0, ERR_PROTOCOL_ERROR);
        let _ = stream.flush();
        return Err("HTTP/2 unexpected CONTINUATION frame from peer".into());
    }

    match frame.frame_type {
        FRAME_SETTINGS => {
            if frame.flags & FLAG_ACK != 0 {
                return Ok(false);
            }
            if frame.payload.len() % 6 != 0 {
                let _ = write_goaway(stream, 0, ERR_FRAME_SIZE_ERROR);
                let _ = stream.flush();
                return Err("server SETTINGS frame length not multiple of 6".into());
            }
            for chunk in frame.payload.chunks_exact(6) {
                let id = u16::from_be_bytes([chunk[0], chunk[1]]);
                let val = u32::from_be_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]);
                match id {
                    SETTINGS_INITIAL_WINDOW_SIZE => {
                        if val > MAX_FLOW_CONTROL_WINDOW as u32 {
                            let _ = write_goaway(stream, 0, ERR_FLOW_CONTROL_ERROR);
                            let _ = stream.flush();
                            return Err("server SETTINGS_INITIAL_WINDOW_SIZE exceeds 2^31-1".into());
                        }
                        let delta = i64::from(val) - *server_initial_stream_window;
                        *server_initial_stream_window = i64::from(val);
                        *server_stream_window += delta;
                        if *server_stream_window > MAX_FLOW_CONTROL_WINDOW {
                            let _ = write_goaway(stream, 0, ERR_FLOW_CONTROL_ERROR);
                            let _ = stream.flush();
                            return Err(
                                "HTTP/2 server stream flow-control window exceeded 2^31-1".into()
                            );
                        }
                    }
                    SETTINGS_MAX_FRAME_SIZE => {
                        let sz = val as usize;
                        if (DEFAULT_MAX_FRAME_SIZE..=MAX_ALLOWED_FRAME_SIZE).contains(&sz) {
                            *server_max_frame_size = sz;
                        }
                    }
                    _ => {}
                }
            }
            write_frame(stream, FRAME_SETTINGS, FLAG_ACK, 0, &[])?;
            stream
                .flush()
                .map_err(|e| format!("HTTP/2 flush SETTINGS ACK: {e}"))?;
        }
        FRAME_PING => {
            if frame.flags & FLAG_ACK == 0 && frame.payload.len() == 8 {
                write_frame(stream, FRAME_PING, FLAG_ACK, 0, &frame.payload)?;
                stream
                    .flush()
                    .map_err(|e| format!("HTTP/2 flush PING ACK: {e}"))?;
            }
        }
        FRAME_WINDOW_UPDATE => {
            if frame.payload.len() != 4 {
                let _ = write_goaway(stream, 0, ERR_FRAME_SIZE_ERROR);
                let _ = stream.flush();
                return Err("invalid server WINDOW_UPDATE frame size".into());
            }
            let inc = u32::from_be_bytes([
                frame.payload[0] & 0x7f,
                frame.payload[1],
                frame.payload[2],
                frame.payload[3],
            ]);
            if inc == 0 {
                let _ = write_goaway(stream, 0, ERR_PROTOCOL_ERROR);
                let _ = stream.flush();
                return Err("HTTP/2 peer sent zero WINDOW_UPDATE increment".into());
            }
            if frame.stream_id == 0 {
                let next = *server_conn_window + i64::from(inc);
                if next > MAX_FLOW_CONTROL_WINDOW {
                    let _ = write_goaway(stream, 0, ERR_FLOW_CONTROL_ERROR);
                    let _ = stream.flush();
                    return Err(
                        "HTTP/2 server connection flow-control window exceeded 2^31-1".into(),
                    );
                }
                *server_conn_window = next;
            } else if frame.stream_id == stream_id {
                let next = *server_stream_window + i64::from(inc);
                if next > MAX_FLOW_CONTROL_WINDOW {
                    let _ = write_rst_stream(stream, stream_id, ERR_FLOW_CONTROL_ERROR);
                    let _ = stream.flush();
                    return Err("HTTP/2 server stream flow-control window exceeded 2^31-1".into());
                }
                *server_stream_window = next;
            }
        }
        FRAME_HEADERS if frame.stream_id == stream_id => {
            let frag = strip_headers_framing(&frame.payload, frame.flags)?;
            if resp.header_block.len().saturating_add(frag.len()) > MAX_HEADER_BLOCK_BYTES {
                let _ = write_goaway(stream, 0, ERR_ENHANCE_YOUR_CALM);
                let _ = stream.flush();
                return Err("HTTP/2 response header block exceeds cap".into());
            }
            resp.header_block.extend_from_slice(frag);
            if frame.flags & FLAG_END_STREAM != 0 {
                resp.saw_end_stream = true;
            }
            if frame.flags & FLAG_END_HEADERS != 0 {
                apply_client_response_headers(
                    hpack_dec,
                    &mut resp.header_block,
                    &mut resp.status,
                    &mut resp.headers,
                )?;
                if resp.saw_end_stream {
                    resp.done = true;
                }
            } else {
                resp.pending_continuation = Some(stream_id);
            }
        }
        FRAME_CONTINUATION if frame.stream_id == stream_id => {
            if resp.header_block.len().saturating_add(frame.payload.len()) > MAX_HEADER_BLOCK_BYTES
            {
                let _ = write_goaway(stream, 0, ERR_ENHANCE_YOUR_CALM);
                let _ = stream.flush();
                return Err("HTTP/2 response header block exceeds cap".into());
            }
            resp.header_block.extend_from_slice(&frame.payload);
            if frame.flags & FLAG_END_HEADERS != 0 {
                resp.pending_continuation = None;
                apply_client_response_headers(
                    hpack_dec,
                    &mut resp.header_block,
                    &mut resp.status,
                    &mut resp.headers,
                )?;
                if resp.saw_end_stream {
                    resp.done = true;
                }
            }
        }
        FRAME_DATA if frame.stream_id == stream_id => {
            let flow_len = frame.payload.len() as u32;
            let data = strip_padding(&frame.payload, frame.flags)?;
            let end_stream = frame.flags & FLAG_END_STREAM != 0;
            if resp.body.len().saturating_add(data.len()) > MAX_CLIENT_RESPONSE_BYTES {
                return Err("HTTP/2 response body exceeds 256 MiB cap".into());
            }
            resp.body.extend_from_slice(data);
            if flow_len > 0 {
                write_window_update(stream, 0, flow_len)?;
                if !end_stream {
                    write_window_update(stream, stream_id, flow_len)?;
                }
                stream
                    .flush()
                    .map_err(|e| format!("HTTP/2 flush WINDOW_UPDATE: {e}"))?;
            }
            if end_stream {
                resp.saw_end_stream = true;
                resp.done = true;
            }
        }
        FRAME_RST_STREAM if frame.stream_id == stream_id => {
            let code = if frame.payload.len() >= 4 {
                u32::from_be_bytes([
                    frame.payload[0],
                    frame.payload[1],
                    frame.payload[2],
                    frame.payload[3],
                ])
            } else {
                0
            };
            return Err(format!("HTTP/2 stream reset by peer (error code {code})"));
        }
        FRAME_GOAWAY => {
            if !resp.done {
                let code = if frame.payload.len() >= 8 {
                    u32::from_be_bytes([
                        frame.payload[4],
                        frame.payload[5],
                        frame.payload[6],
                        frame.payload[7],
                    ])
                } else {
                    0
                };
                if resp.status.is_none() {
                    return Err(format!(
                        "HTTP/2 peer sent GOAWAY (error code {code}) before response completed"
                    ));
                }
            }
            return Ok(true);
        }
        _ => {}
    }
    Ok(false)
}

fn apply_client_response_headers(
    hpack_dec: &mut HpackDecoder,
    block: &mut Vec<u8>,
    resp_status: &mut Option<u16>,
    resp_headers: &mut Vec<(String, String)>,
) -> Result<(), String> {
    let decoded = hpack_dec.decode_block(block)?;
    block.clear();
    let mut status_here: Option<u16> = None;
    let mut regular = Vec::new();
    for (k, v) in decoded {
        if k == ":status" {
            status_here = Some(
                v.parse::<u16>()
                    .map_err(|_| format!("invalid HTTP/2 :status `{v}`"))?,
            );
        } else if !k.starts_with(':') {
            regular.push((k, v));
        }
    }
    if let Some(code) = status_here {
        // Ignore 1xx informational responses (e.g., 100 Continue).
        if (100..200).contains(&code) {
            return Ok(());
        }
        *resp_status = Some(code);
        *resp_headers = regular;
    }
    Ok(())
}

fn split_h2_authority_and_path(rest: &str) -> (&str, String) {
    let no_frag = rest
        .split_once('#')
        .map(|(before, _)| before)
        .unwrap_or(rest);
    match no_frag.find(['/', '?']) {
        Some(idx) if no_frag.as_bytes()[idx] == b'/' => {
            (&no_frag[..idx], no_frag[idx..].to_string())
        }
        Some(idx) => (&no_frag[..idx], format!("/{}", &no_frag[idx..])),
        None => (no_frag, "/".to_string()),
    }
}

/// Issue a synchronous HTTP/2 request to `url` over TLS (ALPN `h2`) for `https://`
/// or cleartext prior-knowledge `h2c` for `http://`, supporting IPv4, hostnames,
/// and bracketed IPv6 (`[::1]`).
pub fn h2_request_over_tcp_or_tls(
    url: &str,
    policy: &HttpsPolicy,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<H2Response, String> {
    let (scheme, rest, default_port) = if let Some(r) = url.strip_prefix("https://") {
        ("https", r, 443u16)
    } else if let Some(r) = url.strip_prefix("http://") {
        ("http", r, 80u16)
    } else {
        return Err(format!(
            "unsupported HTTP/2 URL scheme in `{url}` (expected http:// or https://)"
        ));
    };

    let (authority, path_query) = split_h2_authority_and_path(rest);
    let (host, parsed_port) = parse_authority_host_port(authority)?;
    if policy.proxy_for(&host).is_some() {
        return Err(format!("{H2_FALLBACK_PROXY_PREFIX} for `{host}`"));
    }
    let port = parsed_port.unwrap_or(default_port);
    let authority_hdr = format_http_host_header(&host, parsed_port, default_port);

    let tcp = loop {
        match TcpStream::connect((host.as_str(), port)) {
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            res => {
                break res.map_err(|e| {
                    format!("HTTP/2 connect {}: {e}", format_host_port(&host, port))
                })?;
            }
        }
    };
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(120)));

    let req = H2Request {
        method: method.to_string(),
        path: if path_query.is_empty() {
            "/".into()
        } else {
            path_query
        },
        scheme: scheme.to_string(),
        authority: authority_hdr,
        headers: headers.to_vec(),
        body: body.to_vec(),
    };

    if scheme == "https" {
        let tls_cfg =
            policy.rustls_client_config_with_alpn(vec![b"h2".to_vec(), b"http/1.1".to_vec()])?;
        let server_name = rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|e| format!("HTTP/2 TLS server name `{host}`: {e}"))?;
        let conn = rustls::ClientConnection::new(tls_cfg, server_name)
            .map_err(|e| format!("HTTP/2 TLS client init: {e}"))?;
        let mut tls = rustls::StreamOwned::new(conn, tcp);
        tls.conn
            .complete_io(&mut tls.sock)
            .map_err(|e| format!("HTTP/2 TLS handshake: {e}"))?;
        if tls.conn.alpn_protocol() != Some(b"h2".as_slice()) {
            return Err(H2_FALLBACK_ALPN_ERR.into());
        }
        h2_client_roundtrip(tls, &req)
    } else {
        h2_client_roundtrip(tcp, &req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn rfc7541_huffman_table_satisfies_kraft_and_appendix_c_vectors() {
        // Exact Kraft sum for 257-symbol complete canonical Huffman tree = 2^30.
        let kraft: u64 = HUFFMAN_TABLE
            .iter()
            .map(|&(_, len)| 1u64 << (30 - len))
            .sum();
        assert_eq!(kraft, 1u64 << 30, "Huffman Kraft sum must equal 2^30");

        // RFC 7541 Appendix C.4 & C.6 official Huffman wire test vectors.
        let vectors: &[(&str, &[u8])] = &[
            (
                "www.example.com",
                &[
                    0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff,
                ],
            ),
            ("no-cache", &[0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf]),
            (
                "custom-key",
                &[0x25, 0xa8, 0x49, 0xe9, 0x5b, 0xa9, 0x7d, 0x7f],
            ),
            (
                "custom-value",
                &[0x25, 0xa8, 0x49, 0xe9, 0x5b, 0xb8, 0xe8, 0xb4, 0xbf],
            ),
            ("302", &[0x64, 0x02]),
            ("private", &[0xae, 0xc3, 0x77, 0x1a, 0x4b]),
            (
                "Mon, 21 Oct 2013 20:13:21 GMT",
                &[
                    0xd0, 0x7a, 0xbe, 0x94, 0x10, 0x54, 0xd4, 0x44, 0xa8, 0x20, 0x05, 0x95, 0x04,
                    0x0b, 0x81, 0x66, 0xe0, 0x82, 0xa6, 0x2d, 0x1b, 0xff,
                ],
            ),
            (
                "https://www.example.com",
                &[
                    0x9d, 0x29, 0xad, 0x17, 0x18, 0x63, 0xc7, 0x8f, 0x0b, 0x97, 0xc8, 0xe9, 0xae,
                    0x82, 0xae, 0x43, 0xd3,
                ],
            ),
            ("gzip", &[0x9b, 0xd9, 0xab]),
            (
                "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
                &[
                    0x94, 0xe7, 0x82, 0x1d, 0xd7, 0xf2, 0xe6, 0xc7, 0xb3, 0x35, 0xdf, 0xdf, 0xcd,
                    0x5b, 0x39, 0x60, 0xd5, 0xaf, 0x27, 0x08, 0x7f, 0x36, 0x72, 0xc1, 0xab, 0x27,
                    0x0f, 0xb5, 0x29, 0x1f, 0x95, 0x87, 0x31, 0x60, 0x65, 0xc0, 0x03, 0xed, 0x4e,
                    0xe5, 0xb1, 0x06, 0x3d, 0x50, 0x07,
                ],
            ),
        ];
        for &(plain, wire) in vectors {
            assert_eq!(huffman_encode(plain.as_bytes()), wire, "encode `{plain}`");
            assert_eq!(
                huffman_decode(wire).unwrap(),
                plain.as_bytes(),
                "decode `{plain}`"
            );
        }

        // Round-trip every byte value 0..=255.
        let all_bytes: Vec<u8> = (0u8..=255u8).collect();
        let encoded = huffman_encode(&all_bytes);
        assert_eq!(huffman_decode(&encoded).unwrap(), all_bytes);

        // Reject invalid non-1s padding and EOS symbol.
        assert!(huffman_decode(&[0x3f, 0xff, 0xff, 0xff]).is_err());
        assert!(huffman_decode(&[0xff]).is_err());
    }

    #[test]
    fn hpack_static_dynamic_and_huffman_roundtrip() {
        // RFC 7541 Appendix C.4.1 -> C.4.2 -> C.4.3 stateful dynamic-table + Huffman decode.
        let mut dec = HpackDecoder::new(4096);
        let req1 = [
            0x82, 0x86, 0x84, 0x41, 0x8c, 0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab,
            0x90, 0xf4, 0xff,
        ];
        let h1 = dec.decode_block(&req1).unwrap();
        assert_eq!(
            h1,
            vec![
                (":method".into(), "GET".into()),
                (":scheme".into(), "http".into()),
                (":path".into(), "/".into()),
                (":authority".into(), "www.example.com".into()),
            ]
        );
        // Second request references dynamic index 62 (`:authority: www.example.com`).
        let req2 = [
            0x82, 0x86, 0x84, 0xbe, 0x58, 0x86, 0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf,
        ];
        let h2 = dec.decode_block(&req2).unwrap();
        assert_eq!(
            h2,
            vec![
                (":method".into(), "GET".into()),
                (":scheme".into(), "http".into()),
                (":path".into(), "/".into()),
                (":authority".into(), "www.example.com".into()),
                ("cache-control".into(), "no-cache".into()),
            ]
        );

        // Encoder round-trip with static + custom + sensitive headers.
        let enc = HpackEncoder::new();
        let headers = vec![
            (":method".into(), "POST".into()),
            (":path".into(), "/repo.git/git-upload-pack".into()),
            (":scheme".into(), "https".into()),
            (":authority".into(), "[::1]:8443".into()),
            ("git-protocol".into(), "version=2".into()),
            ("authorization".into(), "Bearer secret".into()),
        ];
        let encoded = enc.encode_block(&headers);
        let mut dec2 = HpackDecoder::new(4096);
        assert_eq!(dec2.decode_block(&encoded).unwrap(), headers);
    }

    #[test]
    fn frame_codec_roundtrip_and_size_limit() {
        let mut wire = Vec::new();
        write_frame(&mut wire, FRAME_DATA, FLAG_END_STREAM, 3, b"hello h2").unwrap();
        let mut cursor = std::io::Cursor::new(&wire);
        let frame = read_frame(&mut cursor, DEFAULT_MAX_FRAME_SIZE)
            .unwrap()
            .unwrap();
        assert_eq!(frame.frame_type, FRAME_DATA);
        assert_eq!(frame.flags, FLAG_END_STREAM);
        assert_eq!(frame.stream_id, 3);
        assert_eq!(frame.payload, b"hello h2");
        assert!(
            read_frame(&mut cursor, DEFAULT_MAX_FRAME_SIZE)
                .unwrap()
                .is_none()
        );

        // Reject frame larger than max_frame_size.
        let mut cursor2 = std::io::Cursor::new(&wire);
        assert!(read_frame(&mut cursor2, 4).is_err());
    }

    #[test]
    fn loopback_h2_roundtrip_with_large_body_ping_and_goaway() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let srv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            serve_h2_connection(sock, 2 * 1024 * 1024, |req| {
                assert_eq!(req.method, "POST");
                assert_eq!(req.path, "/echo?k=1");
                assert!(
                    req.headers
                        .iter()
                        .any(|(k, v)| k == "git-protocol" && v == "version=2")
                );
                // Echo back a body > 128 KiB to exercise bidirectional WINDOW_UPDATE.
                let mut body = req.body;
                body.extend_from_slice(b"-echoed");
                H2Response {
                    status: 200,
                    headers: vec![
                        ("content-type".into(), "application/octet-stream".into()),
                        ("x-h2-server".into(), "arks".into()),
                    ],
                    body,
                }
            })
            .unwrap();
        });

        let payload: Vec<u8> = (0..(180 * 1024)).map(|i| (i % 251) as u8).collect();
        let mut expected = payload.clone();
        expected.extend_from_slice(b"-echoed");

        let url = format!("http://{addr}/echo?k=1");
        let resp = h2_request_over_tcp_or_tls(
            &url,
            &HttpsPolicy::default(),
            "POST",
            &[("Git-Protocol".into(), "version=2".into())],
            &payload,
        )
        .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("x-h2-server"), Some("arks"));
        assert_eq!(resp.body, expected);
        srv.join().unwrap();
    }

    #[test]
    fn loopback_h2_ping_ack_and_goaway_handling() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let srv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            serve_h2_connection(sock, 1024 * 1024, |_req| H2Response {
                status: 200,
                headers: vec![("content-type".into(), "text/plain".into())],
                body: b"pong".to_vec(),
            })
            .unwrap();
        });

        let mut client = TcpStream::connect(addr).unwrap();
        client.write_all(H2_PREFACE).unwrap();
        write_settings(&mut client, &[(SETTINGS_ENABLE_PUSH, 0)]).unwrap();
        let ping_opaque = *b"12345678";
        write_frame(&mut client, FRAME_PING, 0, 0, &ping_opaque).unwrap();
        client.flush().unwrap();

        let mut saw_ping_ack = false;
        for _ in 0..8 {
            let frame = read_frame(&mut client, DEFAULT_MAX_FRAME_SIZE)
                .unwrap()
                .unwrap();
            if frame.frame_type == FRAME_PING && (frame.flags & FLAG_ACK != 0) {
                assert_eq!(frame.payload, ping_opaque);
                saw_ping_ack = true;
                break;
            }
        }
        assert!(
            saw_ping_ack,
            "server must echo PING ACK with identical 8-byte payload"
        );
        write_goaway(&mut client, 0, ERR_NO_ERROR).unwrap();
        client.flush().unwrap();
        srv.join().unwrap();
    }

    #[test]
    fn pipelined_second_stream_arriving_mid_flow_control_is_not_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let srv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            serve_h2_connection(sock, 1024 * 1024, |req| match req.path.as_str() {
                "/stream1" => H2Response {
                    status: 200,
                    headers: vec![("content-type".into(), "application/octet-stream".into())],
                    body: vec![b'A'; 512],
                },
                "/stream3" => H2Response {
                    status: 200,
                    headers: vec![("content-type".into(), "text/plain".into())],
                    body: b"second-stream-ok".to_vec(),
                },
                _ => H2Response {
                    status: 404,
                    headers: Vec::new(),
                    body: Vec::new(),
                },
            })
            .unwrap();
        });

        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client.write_all(H2_PREFACE).unwrap();
        // Tiny initial stream window (64 bytes) so stream 1 stalls in send_server_response.
        write_settings(
            &mut client,
            &[
                (SETTINGS_ENABLE_PUSH, 0),
                (SETTINGS_INITIAL_WINDOW_SIZE, 64),
            ],
        )
        .unwrap();
        let enc = HpackEncoder::new();
        let b1 = enc.encode_block(&[
            (":method".into(), "GET".into()),
            (":path".into(), "/stream1".into()),
            (":scheme".into(), "http".into()),
            (":authority".into(), addr.to_string()),
        ]);
        write_header_block(&mut client, 1, &b1, true, DEFAULT_MAX_FRAME_SIZE).unwrap();
        client.flush().unwrap();

        // Read until we receive the first 64-byte DATA chunk of stream 1 (server is now blocked waiting on WINDOW_UPDATE).
        let mut s1_body = Vec::new();
        let mut s3_body = Vec::new();
        let mut s1_done = false;
        let mut s3_done = false;
        let mut sent_s3 = false;
        while !(s1_done && s3_done) {
            let frame = read_frame(&mut client, DEFAULT_MAX_FRAME_SIZE)
                .unwrap()
                .unwrap();
            match frame.frame_type {
                FRAME_DATA if frame.stream_id == 1 => {
                    s1_body.extend_from_slice(&frame.payload);
                    if frame.flags & FLAG_END_STREAM != 0 {
                        s1_done = true;
                    } else if !sent_s3 {
                        // Pipeline stream 3 while server is waiting for stream 1 WINDOW_UPDATE!
                        let b3 = enc.encode_block(&[
                            (":method".into(), "GET".into()),
                            (":path".into(), "/stream3".into()),
                            (":scheme".into(), "http".into()),
                            (":authority".into(), addr.to_string()),
                        ]);
                        write_header_block(&mut client, 3, &b3, true, DEFAULT_MAX_FRAME_SIZE)
                            .unwrap();
                        // Now release stream 1 flow-control window.
                        write_window_update(&mut client, 1, 1024).unwrap();
                        client.flush().unwrap();
                        sent_s3 = true;
                    }
                }
                FRAME_DATA if frame.stream_id == 3 => {
                    s3_body.extend_from_slice(&frame.payload);
                    if frame.flags & FLAG_END_STREAM != 0 {
                        s3_done = true;
                    }
                }
                _ => {}
            }
        }
        assert!(
            sent_s3,
            "stream 3 must have been pipelined mid-flow-control"
        );
        assert_eq!(s1_body, vec![b'A'; 512]);
        assert_eq!(s3_body, b"second-stream-ok");
        write_goaway(&mut client, 0, ERR_NO_ERROR).unwrap();
        client.flush().unwrap();
        srv.join().unwrap();
    }

    #[test]
    fn client_waits_for_continuation_after_headers_end_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let srv = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut preface = [0u8; 24];
            read_exact_retry(&mut sock, &mut preface).unwrap();
            assert_eq!(&preface, H2_PREFACE);
            write_settings(&mut sock, &[]).unwrap();
            sock.flush().unwrap();

            // Drain until client stream 1 HEADERS arrives.
            loop {
                let frame = read_frame(&mut sock, DEFAULT_MAX_FRAME_SIZE)
                    .unwrap()
                    .unwrap();
                if frame.frame_type == FRAME_HEADERS && frame.stream_id == 1 {
                    break;
                }
            }
            let enc = HpackEncoder::new();
            let full_block = enc.encode_block(&[
                (":status".into(), "204".into()),
                ("x-split-header".into(), "joined-via-continuation".into()),
            ]);
            let mid = full_block.len() / 2;
            // Send HEADERS with END_STREAM set but END_HEADERS cleared, followed by CONTINUATION(END_HEADERS).
            write_frame(
                &mut sock,
                FRAME_HEADERS,
                FLAG_END_STREAM,
                1,
                &full_block[..mid],
            )
            .unwrap();
            write_frame(
                &mut sock,
                FRAME_CONTINUATION,
                FLAG_END_HEADERS,
                1,
                &full_block[mid..],
            )
            .unwrap();
            sock.flush().unwrap();
            // Wait for client GOAWAY.
            let _ = read_frame(&mut sock, DEFAULT_MAX_FRAME_SIZE);
        });

        let url = format!("http://{addr}/split-headers");
        let resp = h2_request_over_tcp_or_tls(&url, &HttpsPolicy::default(), "GET", &[], &[])
            .expect("client must wait for CONTINUATION after HEADERS(END_STREAM)");
        assert_eq!(resp.status, 204);
        assert_eq!(
            resp.header("x-split-header"),
            Some("joined-via-continuation")
        );
        assert!(resp.body.is_empty());
        srv.join().unwrap();
    }

    #[test]
    fn window_update_overflow_zero_increment_and_max_concurrent_streams() {
        // 1. Server rejects connection WINDOW_UPDATE overflow > 2^31 - 1 with GOAWAY(FLOW_CONTROL_ERROR).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            serve_h2_connection(sock, 1024, |_req| H2Response {
                status: 200,
                headers: Vec::new(),
                body: Vec::new(),
            })
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client.write_all(H2_PREFACE).unwrap();
        write_settings(&mut client, &[]).unwrap();
        write_window_update(&mut client, 0, MAX_FLOW_CONTROL_WINDOW as u32).unwrap();
        client.flush().unwrap();
        let mut saw_flow_err = false;
        for _ in 0..8 {
            let Some(frame) = read_frame(&mut client, DEFAULT_MAX_FRAME_SIZE).unwrap() else {
                break;
            };
            if frame.frame_type == FRAME_GOAWAY && frame.payload.len() >= 8 {
                let code = u32::from_be_bytes([
                    frame.payload[4],
                    frame.payload[5],
                    frame.payload[6],
                    frame.payload[7],
                ]);
                assert_eq!(code, ERR_FLOW_CONTROL_ERROR);
                saw_flow_err = true;
                break;
            }
        }
        assert!(saw_flow_err, "server must send GOAWAY(FLOW_CONTROL_ERROR)");
        assert!(srv.join().unwrap().is_err());

        // 2. Client rejects server WINDOW_UPDATE with inc == 0 and overflow > 2^31 - 1.
        for (bad_inc, expect_substr) in [
            (0u32, "zero WINDOW_UPDATE"),
            (MAX_FLOW_CONTROL_WINDOW as u32, "exceeded 2^31-1"),
        ] {
            let l2 = TcpListener::bind("127.0.0.1:0").unwrap();
            let a2 = l2.local_addr().unwrap();
            let s2 = thread::spawn(move || {
                let (mut sock, _) = l2.accept().unwrap();
                let mut p = [0u8; 24];
                read_exact_retry(&mut sock, &mut p).unwrap();
                write_settings(&mut sock, &[]).unwrap();
                write_frame(&mut sock, FRAME_WINDOW_UPDATE, 0, 0, &bad_inc.to_be_bytes()).unwrap();
                sock.flush().unwrap();
                while let Ok(Some(f)) = read_frame(&mut sock, DEFAULT_MAX_FRAME_SIZE) {
                    if f.frame_type == FRAME_GOAWAY {
                        break;
                    }
                }
            });
            let res = h2_request_over_tcp_or_tls(
                &format!("http://{a2}/"),
                &HttpsPolicy::default(),
                "GET",
                &[],
                &[],
            );
            let err = res.expect_err("client must reject invalid WINDOW_UPDATE");
            assert!(
                err.contains(expect_substr),
                "unexpected error `{err}` (expected `{expect_substr}`)"
            );
            s2.join().unwrap();
        }

        // 3. Server enforces SETTINGS_MAX_CONCURRENT_STREAMS = 128 with RST_STREAM(REFUSED_STREAM).
        let l3 = TcpListener::bind("127.0.0.1:0").unwrap();
        let a3 = l3.local_addr().unwrap();
        let s3 = thread::spawn(move || {
            let (sock, _) = l3.accept().unwrap();
            serve_h2_connection(sock, 1024, |_req| H2Response {
                status: 204,
                headers: vec![("content-length".into(), "0".into())],
                body: Vec::new(),
            })
            .unwrap();
        });
        let mut c3 = TcpStream::connect(a3).unwrap();
        c3.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c3.write_all(H2_PREFACE).unwrap();
        write_settings(&mut c3, &[]).unwrap();
        let enc = HpackEncoder::new();
        let hdr_block = enc.encode_block(&[
            (":method".into(), "POST".into()),
            (":path".into(), "/open".into()),
            (":scheme".into(), "http".into()),
            (":authority".into(), a3.to_string()),
        ]);
        // Open 128 concurrent unfinished streams (no END_STREAM).
        for i in 0..MAX_CONCURRENT_STREAMS {
            let sid = (i as u32) * 2 + 1;
            write_header_block(&mut c3, sid, &hdr_block, false, DEFAULT_MAX_FRAME_SIZE).unwrap();
        }
        // 129th stream must be refused with RST_STREAM(REFUSED_STREAM).
        let refused_sid = (MAX_CONCURRENT_STREAMS as u32) * 2 + 1;
        write_header_block(
            &mut c3,
            refused_sid,
            &hdr_block,
            true,
            DEFAULT_MAX_FRAME_SIZE,
        )
        .unwrap();
        c3.flush().unwrap();
        let mut saw_refused = false;
        for _ in 0..16 {
            let frame = read_frame(&mut c3, DEFAULT_MAX_FRAME_SIZE)
                .unwrap()
                .unwrap();
            if frame.frame_type == FRAME_RST_STREAM && frame.stream_id == refused_sid {
                let code = u32::from_be_bytes([
                    frame.payload[0],
                    frame.payload[1],
                    frame.payload[2],
                    frame.payload[3],
                ]);
                assert_eq!(code, ERR_REFUSED_STREAM);
                saw_refused = true;
                break;
            }
        }
        assert!(
            saw_refused,
            "129th concurrent stream must get RST_STREAM(REFUSED_STREAM)"
        );
        write_goaway(&mut c3, 0, ERR_NO_ERROR).unwrap();
        c3.flush().unwrap();
        s3.join().unwrap();
    }

    #[test]
    fn url_query_fragment_proxy_fallback_and_204_omits_content_length() {
        assert_eq!(
            split_h2_authority_and_path("host?q=1#frag"),
            ("host", "/?q=1".into())
        );
        assert_eq!(
            split_h2_authority_and_path("[::1]:8443?a=1#top"),
            ("[::1]:8443", "/?a=1".into())
        );
        assert_eq!(
            split_h2_authority_and_path("host/p/q?x=2#sec"),
            ("host", "/p/q?x=2".into())
        );
        assert_eq!(
            split_h2_authority_and_path("host#onlyfrag"),
            ("host", "/".into())
        );

        let proxied = HttpsPolicy {
            proxy: Some("http://127.0.0.1:8888".into()),
            ..Default::default()
        };
        let err =
            h2_request_over_tcp_or_tls("https://example.com?q=1#frag", &proxied, "GET", &[], &[])
                .expect_err("proxied request must signal HTTP/1.1 fallback");
        assert!(is_h2_fallback_error(&err), "unexpected error: {err}");

        // 204 No Content MUST omit content-length (RFC 9110 §8.6).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            serve_h2_connection(sock, 1024, |req| {
                assert_eq!(req.path, "/?q=1");
                H2Response {
                    status: 204,
                    headers: vec![
                        ("content-length".into(), "0".into()),
                        ("x-check".into(), "no-cl".into()),
                    ],
                    body: Vec::new(),
                }
            })
            .unwrap();
        });
        let resp = h2_request_over_tcp_or_tls(
            &format!("http://{addr}?q=1#frag"),
            &HttpsPolicy::default(),
            "GET",
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(resp.status, 204);
        assert_eq!(resp.header("x-check"), Some("no-cl"));
        assert!(
            resp.header("content-length").is_none(),
            "204 response must not include content-length header"
        );
        srv.join().unwrap();
    }
}
