use super::{
    DEFAULT_INITIAL_WINDOW_SIZE, DEFAULT_MAX_FRAME_SIZE, ERR_ENHANCE_YOUR_CALM,
    ERR_FLOW_CONTROL_ERROR, ERR_FRAME_SIZE_ERROR, ERR_PROTOCOL_ERROR, ERR_REFUSED_STREAM, FLAG_ACK,
    FLAG_END_HEADERS, FLAG_END_STREAM, FRAME_CONTINUATION, FRAME_DATA, FRAME_GOAWAY, FRAME_HEADERS,
    FRAME_PING, FRAME_PRIORITY, FRAME_RST_STREAM, FRAME_SETTINGS, FRAME_WINDOW_UPDATE, H2_PREFACE,
    H2Frame, H2Request, H2Response, HpackDecoder, HpackEncoder, MAX_ALLOWED_FRAME_SIZE,
    MAX_CONCURRENT_STREAMS, MAX_FLOW_CONTROL_WAIT_FRAMES, MAX_FLOW_CONTROL_WINDOW,
    MAX_HEADER_BLOCK_BYTES, SETTINGS_HEADER_TABLE_SIZE, SETTINGS_INITIAL_WINDOW_SIZE,
    SETTINGS_MAX_CONCURRENT_STREAMS, SETTINGS_MAX_FRAME_SIZE, TARGET_RECV_WINDOW_SIZE,
    is_forbidden_h2_header, read_exact_retry, read_frame, strip_headers_framing, strip_padding,
    write_frame, write_goaway, write_header_block, write_rst_stream, write_settings,
    write_window_update,
};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};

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
            if !frame.payload.len().is_multiple_of(6) {
                let _ = write_goaway(stream, *last_stream_id, ERR_FRAME_SIZE_ERROR);
                let _ = stream.flush();
                return Err("SETTINGS payload length not a multiple of 6".into());
            }
            for chunk in frame.payload.as_chunks::<6>().0 {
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
            if frame.stream_id == 0 || frame.stream_id.is_multiple_of(2) {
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
