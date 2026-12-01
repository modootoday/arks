//! Loopback health and OpenAI-compatible chat completions proxy (`arks agent serve|bot`).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::client::{
    ProviderKind, chat_completions_path, format_host_header, http_post_openai_raw, parse_host_port,
    truncate_chars, url_origin, validate_header_value, validate_request_path,
};
use crate::https;
use crate::provider::{
    config_model_for, default_model_for, effective_base_url, flag_value, load_config_map,
    non_empty_env, resolve_api_key_for, resolve_provider_kind,
};

/// CLI handler for `arks agent serve` and `arks agent bot`.
pub(crate) fn cmd_serve_bot(kind: &str, args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "arks agent {kind} [--listen HOST:PORT] [--once] [--provider ID] [--base-url URL] [--model MODEL] — \
             loopback health + POST /v1/chat/completions OpenAI-compatible proxy (JSON + SSE streaming)"
        );
        return ExitCode::SUCCESS;
    }
    let once = args.iter().any(|a| a == "--once");
    let listen = flag_value(args, &["--listen"])
        .unwrap_or("127.0.0.1:3930")
        .to_string();
    let addr: SocketAddr = match listen.parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("arks agent {kind}: bad --listen: {e}");
            return ExitCode::from(2);
        }
    };
    if !addr.ip().is_loopback() {
        eprintln!(
            "arks agent {kind}: non-loopback bind — configure firewall/TLS before exposing outside localhost"
        );
    }
    let map = load_config_map().unwrap_or_default();
    let provider_id = flag_value(args, &["--provider"])
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| non_empty_env("ARKS_AGENT_PROVIDER"))
        .or_else(|| {
            map.get("provider")
                .filter(|s| !s.trim().is_empty())
                .cloned()
        })
        .unwrap_or_else(|| "ollama".into());
    let provider_kind = resolve_provider_kind(&provider_id);
    if !matches!(
        provider_kind,
        ProviderKind::OpenAiCompat | ProviderKind::Xai
    ) {
        eprintln!(
            "arks agent {kind}: proxy requires an OpenAI-compatible provider (ollama|openai-compat|openai|grok|xai); `{provider_id}` is not supported for pass-through proxy"
        );
        return ExitCode::from(2);
    }
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("arks agent {kind}: bind failed: {e}");
            return ExitCode::from(1);
        }
    };
    let _ = listener.set_nonblocking(false);
    let base = effective_base_url(&provider_id, flag_value(args, &["--base-url"]));
    let default_model = flag_value(args, &["--model"])
        .map(str::to_string)
        .or_else(|| config_model_for(&map, &provider_id))
        .unwrap_or_else(|| default_model_for(&provider_id).to_string());
    let api_key = resolve_api_key_for(&provider_id);

    eprintln!(
        "arks agent {kind} listening on http://{}/ (health + chat proxy -> {base}; {})",
        listener
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| listen.clone()),
        if once { "--once" } else { "long-running" }
    );
    let mut served = 0u64;
    loop {
        match listener.accept() {
            Ok((mut stream, peer)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                let req = read_http_request_limited(&mut stream, 256 * 1024);
                match req {
                    Ok((method, path, req_body)) => {
                        let path_only = path.split('?').next().unwrap_or(path.as_str());
                        if method == "POST"
                            && (path_only == "/v1/chat/completions"
                                || path_only == "/chat/completions")
                        {
                            if chat_body_wants_stream(&req_body) {
                                if let Err(e) = proxy_chat_completion_stream(
                                    &mut stream,
                                    &base,
                                    &default_model,
                                    &req_body,
                                    api_key.as_deref(),
                                ) {
                                    let body = json!({
                                        "error": "stream proxy failed",
                                        "detail": e,
                                    })
                                    .to_string();
                                    let _ = write_http_json(&mut stream, 502, &body);
                                }
                            } else {
                                match proxy_chat_completion(
                                    &base,
                                    &default_model,
                                    &req_body,
                                    api_key.as_deref(),
                                ) {
                                    Ok((code, resp)) => {
                                        let st = if code == 0 { 502 } else { code };
                                        let _ = write_http_json(&mut stream, st, &resp);
                                    }
                                    Err(e) => {
                                        let body = json!({
                                            "error": "proxy failed",
                                            "detail": e,
                                        })
                                        .to_string();
                                        let _ = write_http_json(&mut stream, 502, &body);
                                    }
                                }
                            }
                        } else {
                            let body = json!({
                                "ok": true,
                                "service": "arks-agent",
                                "mode": kind,
                                "peer": peer.to_string(),
                                "served": served + 1,
                                "provider": provider_id,
                                "upstream": base,
                                "chat": "POST /v1/chat/completions",
                                "stream": "SSE when stream=true",
                            })
                            .to_string();
                            let _ = write_http_json(&mut stream, 200, &body);
                        }
                    }
                    Err(e) => {
                        let body = json!({
                            "error": "bad request",
                            "detail": e,
                        })
                        .to_string();
                        let _ = write_http_json(&mut stream, 400, &body);
                    }
                }
                served += 1;
                if once {
                    eprintln!("arks agent {kind}: served one response (--once) then exit");
                    return ExitCode::SUCCESS;
                }
                if served == 1 {
                    eprintln!("arks agent {kind}: long-running health+chat proxy (Ctrl-C to stop)");
                }
            }
            Err(e) => {
                eprintln!("arks agent {kind}: accept failed: {e}");
                return ExitCode::from(1);
            }
        }
    }
}

fn write_http_json(stream: &mut impl Write, status: u16, body: &str) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        502 => "Bad Gateway",
        _ => "OK",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())
}

/// Inspect a JSON chat request payload via `serde_json` to determine whether streaming was requested.
pub(crate) fn chat_body_wants_stream(body: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    match val.get("stream") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_u64() == Some(1),
        _ => false,
    }
}

/// Normalize an incoming proxy request body via `serde_json`, ensuring `model`, `messages`, and `stream`.
pub(crate) fn ensure_chat_body(req_body: &str, default_model: &str, stream: bool) -> String {
    if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(req_body.trim()) {
        if map.get("messages").and_then(Value::as_array).is_some() {
            let needs_model = map
                .get("model")
                .and_then(Value::as_str)
                .map(|m| m.trim().is_empty())
                .unwrap_or(true);
            if needs_model {
                map.insert("model".into(), Value::String(default_model.to_string()));
            }
            map.insert("stream".into(), Value::Bool(stream));
            if let Ok(encoded) = serde_json::to_string(&Value::Object(map)) {
                return encoded;
            }
        } else {
            let model = map
                .get("model")
                .and_then(Value::as_str)
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(default_model)
                .to_string();
            let prompt = map
                .get("prompt")
                .or_else(|| map.get("content"))
                .and_then(Value::as_str)
                .unwrap_or(req_body);
            return build_single_turn_json(&model, prompt, stream);
        }
    }
    build_single_turn_json(default_model, req_body, stream)
}

fn build_single_turn_json(model: &str, prompt: &str, stream: bool) -> String {
    let mut msg = Map::new();
    msg.insert("role".into(), Value::String("user".into()));
    msg.insert(
        "content".into(),
        Value::String(truncate_chars(prompt, 12_000)),
    );
    json!({
        "model": model,
        "messages": [Value::Object(msg)],
        "stream": stream,
    })
    .to_string()
}

fn read_http_request_limited(
    stream: &mut impl Read,
    max_body: usize,
) -> Result<(String, String, String), String> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let (head, rest) = buf.split_at(i + 4);
            let head_str = String::from_utf8_lossy(head);
            let mut lines = head_str.split("\r\n");
            let start = lines.next().unwrap_or("");
            let mut parts = start.split_whitespace();
            let method = parts.next().unwrap_or("GET").to_string();
            let path = parts.next().unwrap_or("/").to_string();
            let mut content_length = 0usize;
            for line in lines {
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        content_length = v
                            .trim()
                            .parse::<usize>()
                            .map_err(|_| "invalid Content-Length header".to_string())?;
                    }
                }
            }
            if content_length > max_body {
                return Err(format!("body too large ({content_length} > {max_body})"));
            }
            let mut body = rest.to_vec();
            while body.len() < content_length {
                let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&tmp[..n]);
            }
            if body.len() < content_length {
                return Err("truncated HTTP request body".into());
            }
            body.truncate(content_length);
            let body = String::from_utf8_lossy(&body).into_owned();
            return Ok((method, path, body));
        }
        if buf.len() > max_body + 8192 {
            return Err("headers too large".into());
        }
    }
    Err("incomplete HTTP request".into())
}

fn proxy_chat_completion(
    base_url: &str,
    default_model: &str,
    req_body: &str,
    api_key: Option<&str>,
) -> Result<(u16, String), String> {
    let body = ensure_chat_body(req_body, default_model, false);
    http_post_openai_raw(base_url, &body, api_key)
}

fn proxy_chat_completion_stream(
    client: &mut impl Write,
    base_url: &str,
    default_model: &str,
    req_body: &str,
    api_key: Option<&str>,
) -> Result<(), String> {
    let body = ensure_chat_body(req_body, default_model, true);
    let path = chat_completions_path(base_url);
    validate_request_path(&path)?;
    if let Some(key) = api_key {
        validate_header_value("Authorization", &format!("Bearer {key}"))?;
    }
    if base_url.starts_with("https://") {
        let _ = parse_host_port(base_url)?;
        let url = format!("{}{path}", url_origin(base_url));
        let auth_val = api_key.map(|k| format!("Bearer {k}"));
        let extra: Vec<(&str, &str)> = auth_val
            .as_deref()
            .map(|v| vec![("Authorization", v)])
            .unwrap_or_default();
        let (status, mut upstream) = https::post_stream_with_headers(&url, &body, &extra)?;
        if status >= 400 {
            let mut preview = String::new();
            let _ = upstream.by_ref().take(400).read_to_string(&mut preview);
            return Err(format!("upstream HTTP {status}: {preview}"));
        }
        return relay_stream(client, &[], &mut upstream, false);
    }
    let (host, port) = parse_host_port(base_url)?;
    let host_hdr = format_host_header(&host, port);
    validate_header_value("Host", &host_hdr)?;
    let mut upstream = TcpStream::connect((host.as_str(), port))
        .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    let _ = upstream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = upstream.set_write_timeout(Some(Duration::from_secs(30)));
    let mut headers = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_hdr}\r\nContent-Type: application/json\r\nAccept: text/event-stream\r\nAccept-Encoding: identity\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(key) = api_key {
        headers.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    headers.push_str("\r\n");
    upstream
        .write_all(headers.as_bytes())
        .map_err(|e| e.to_string())?;
    upstream
        .write_all(body.as_bytes())
        .map_err(|e| e.to_string())?;

    let mut head = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        let n = upstream.read(&mut tmp).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&tmp[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if head.len() > 64 * 1024 {
            return Err("upstream headers too large".into());
        }
    }
    let split = head
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "incomplete upstream response".to_string())?;
    let (hdr, rest) = head.split_at(split + 4);
    let hdr_str = String::from_utf8_lossy(hdr);
    let status = hdr_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if status == 0 || status >= 400 {
        let preview = String::from_utf8_lossy(rest);
        return Err(format!(
            "upstream HTTP {status}: {}",
            preview.chars().take(400).collect::<String>()
        ));
    }
    let upstream_chunked = hdr_str.lines().any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    relay_stream(client, rest, &mut upstream, upstream_chunked)
}

fn relay_stream(
    client: &mut impl Write,
    rest: &[u8],
    upstream: &mut impl Read,
    upstream_chunked: bool,
) -> Result<(), String> {
    const MAX_STREAM_BYTES: usize = 8 * 1024 * 1024;
    let out_head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
    client
        .write_all(out_head.as_bytes())
        .map_err(|e| e.to_string())?;

    if upstream_chunked {
        return relay_chunked_sse(client, rest, upstream, MAX_STREAM_BYTES);
    }

    if !rest.is_empty() {
        client.write_all(rest).map_err(|e| e.to_string())?;
    }
    let mut total = rest.len();
    let mut buf = [0u8; 4096];
    loop {
        match upstream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                client.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                total += n;
                if total > MAX_STREAM_BYTES {
                    let _ = client.write_all(b"\ndata: [DONE]\n\n");
                    break;
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let _ = client.flush();
    Ok(())
}

/// Incrementally strip HTTP/1.1 chunk framing while relaying SSE payloads to `client`.
fn relay_chunked_sse(
    client: &mut impl Write,
    initial: &[u8],
    upstream: &mut impl Read,
    max_bytes: usize,
) -> Result<(), String> {
    let mut buf = initial.to_vec();
    let mut total = 0usize;
    let mut tmp = [0u8; 4096];

    loop {
        while buf.windows(2).position(|w| w == b"\r\n").is_none() {
            match upstream.read(&mut tmp) {
                Ok(0) => {
                    let _ = client.flush();
                    return Ok(());
                }
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    let _ = client.flush();
                    return Ok(());
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        let crlf = buf
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "incomplete chunk header".to_string())?;
        let size_line = String::from_utf8_lossy(&buf[..crlf]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid SSE chunk size `{size_hex}`"))?;
        buf.drain(..crlf + 2);
        if chunk_len == 0 {
            break;
        }
        while buf.len() < chunk_len + 2 {
            match upstream.read(&mut tmp) {
                Ok(0) => return Err("truncated chunked SSE stream".into()),
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(e) => return Err(e.to_string()),
            }
        }
        client
            .write_all(&buf[..chunk_len])
            .map_err(|e| e.to_string())?;
        let _ = client.flush();
        buf.drain(..chunk_len + 2);
        total = total.saturating_add(chunk_len);
        if total > max_bytes {
            let _ = client.write_all(b"\ndata: [DONE]\n\n");
            break;
        }
    }
    let _ = client.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_stream_flag_detection_ignores_nested_text() {
        assert!(chat_body_wants_stream(r#"{"stream":true,"messages":[]}"#));
        assert!(chat_body_wants_stream(r#"{"stream": 1, "messages": []}"#));
        assert!(!chat_body_wants_stream(r#"{"stream":false,"messages":[]}"#));
        assert!(!chat_body_wants_stream(
            r#"{"messages":[{"role":"user","content":"\"stream\":true"}]}"#
        ));
    }

    #[test]
    fn ensure_chat_body_injects_model_and_enforces_stream_flag() {
        let out = ensure_chat_body(
            r#"{"messages":[{"role":"user","content":"hi"}],"stream":true}"#,
            "llama3.2",
            false,
        );
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["model"], "llama3.2");
        assert_eq!(parsed["stream"], false);
        assert_eq!(parsed["messages"][0]["content"], "hi");

        let wrapped = ensure_chat_body("plain prompt", "gpt-4o-mini", true);
        let parsed2: Value = serde_json::from_str(&wrapped).expect("valid json");
        assert_eq!(parsed2["model"], "gpt-4o-mini");
        assert_eq!(parsed2["stream"], true);
        assert_eq!(parsed2["messages"][0]["content"], "plain prompt");
    }

    #[test]
    fn relay_chunked_sse_strips_hex_framing_cleanly() {
        let chunk1 = b"data: hello\n\n";
        let chunk2 = b"data: [DONE]\n\n";
        let wire = format!(
            "{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            chunk1.len(),
            std::str::from_utf8(chunk1).expect("utf8"),
            chunk2.len(),
            std::str::from_utf8(chunk2).expect("utf8")
        );
        let mut out = Vec::new();
        let mut cursor = std::io::Cursor::new(wire.into_bytes());
        relay_stream(&mut out, &[], &mut cursor, true).expect("relay");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.ends_with("data: hello\n\ndata: [DONE]\n\n"), "{text}");
        assert!(!text.contains("\r\nd\r\n"), "raw hex frame leaked: {text}");
    }
}
