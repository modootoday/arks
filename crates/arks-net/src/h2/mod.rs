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

mod client;
mod hpack;
mod server;
#[cfg(test)]
mod tests;

pub use client::{h2_client_roundtrip, h2_request_over_tcp_or_tls};
pub use hpack::{
    HpackDecoder, HpackEncoder, hpack_decode_int, hpack_encode_int, huffman_decode, huffman_encode,
};
pub use server::serve_h2_connection;

use std::io::{Read, Write};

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

fn is_forbidden_h2_header(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade"
    )
}
