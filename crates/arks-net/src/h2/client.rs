use super::{
    DEFAULT_INITIAL_WINDOW_SIZE, DEFAULT_MAX_FRAME_SIZE, ERR_ENHANCE_YOUR_CALM,
    ERR_FLOW_CONTROL_ERROR, ERR_FRAME_SIZE_ERROR, ERR_NO_ERROR, ERR_PROTOCOL_ERROR, FLAG_ACK,
    FLAG_END_HEADERS, FLAG_END_STREAM, FRAME_CONTINUATION, FRAME_DATA, FRAME_GOAWAY, FRAME_HEADERS,
    FRAME_PING, FRAME_RST_STREAM, FRAME_SETTINGS, FRAME_WINDOW_UPDATE, H2_FALLBACK_ALPN_ERR,
    H2_FALLBACK_PROXY_PREFIX, H2_PREFACE, H2Frame, H2Request, H2Response, HpackDecoder,
    HpackEncoder, MAX_ALLOWED_FRAME_SIZE, MAX_CLIENT_RESPONSE_BYTES, MAX_FLOW_CONTROL_WINDOW,
    MAX_HEADER_BLOCK_BYTES, SETTINGS_ENABLE_PUSH, SETTINGS_INITIAL_WINDOW_SIZE,
    SETTINGS_MAX_FRAME_SIZE, TARGET_RECV_WINDOW_SIZE, is_forbidden_h2_header, read_frame,
    strip_headers_framing, strip_padding, write_all_retry, write_frame, write_goaway,
    write_header_block, write_rst_stream, write_settings, write_window_update,
};
use crate::HttpsPolicy;
use crate::ipv6::{format_host_port, format_http_host_header, parse_authority_host_port};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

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
            if !frame.payload.len().is_multiple_of(6) {
                let _ = write_goaway(stream, 0, ERR_FRAME_SIZE_ERROR);
                let _ = stream.flush();
                return Err("server SETTINGS frame length not multiple of 6".into());
            }
            for chunk in frame.payload.as_chunks::<6>().0 {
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

pub(super) fn split_h2_authority_and_path(rest: &str) -> (&str, String) {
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
