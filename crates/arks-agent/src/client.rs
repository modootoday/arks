//! Multi-provider LLM HTTP/HTTPS wire client using `serde_json`.
//!
//! Supports four native provider protocols with zero manual JSON string building
//! or subprocess spawns:
//! - OpenAI-compatible (`/v1/chat/completions`, `/v1/models`) — OpenAI, Ollama, generic compatible servers
//! - Anthropic Messages API (`/v1/messages`, `x-api-key`, `anthropic-version`)
//! - Google Gemini API (`/v1beta/models/<model>:generateContent`, `x-goog-api-key`)
//! - xAI Grok API (`/v1/chat/completions`, `Authorization: Bearer`)

use std::io::{Read, Write};
use std::net::{Ipv6Addr, TcpStream};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::https;

/// Default Anthropic protocol version header value.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Default Anthropic `max_tokens` when caller omits an explicit budget.
pub const DEFAULT_ANTHROPIC_MAX_TOKENS: u32 = 4096;

/// Upper bound on plain-HTTP and HTTPS JSON response bodies (4 MiB) to prevent OOM DoS
/// while allowing full multi-KB assistant payloads to parse cleanly without premature truncation.
pub const MAX_HTTP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum plain-HTTP response header block size (64 KiB).
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

/// Wire protocol family spoken by a provider preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    OpenAiCompat,
    Anthropic,
    Gemini,
    Xai,
}

/// Single turn in a chat conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    /// Create a user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }

    /// Create an assistant message.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }

    /// Create a system instruction message.
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }
}

/// Complete chat completion request independent of wire framing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatRequest {
    pub provider: ProviderKind,
    pub base_url: String,
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub api_key: Option<String>,
    pub max_tokens: Option<u32>,
}

/// Parsed chat response preserving HTTP status and raw body alongside extracted assistant text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatResponse {
    pub status: u16,
    pub raw_body: String,
    pub assistant_text: Option<String>,
}

/// Truncate a string to at most `max` Unicode scalar values.
pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "\n...[truncated]"
    }
}

/// Validate an HTTP header name against RFC 9110 `tchar` token grammar.
pub(crate) fn validate_header_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("empty HTTP header name".into());
    }
    let valid = name.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            )
    });
    if !valid {
        return Err("invalid HTTP header name".into());
    }
    Ok(())
}

/// Validate an HTTP header value (reject CR, LF, NUL, and non-HTAB ASCII controls)
/// without echoing secret header values in errors.
pub(crate) fn validate_header_value(name: &str, value: &str) -> Result<(), String> {
    let invalid = value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f);
    if invalid {
        return Err(format!(
            "HTTP header `{name}` contains forbidden control or CRLF characters"
        ));
    }
    Ok(())
}

/// Validate an HTTP/1.1 request-target path against request-line smuggling.
pub(crate) fn validate_request_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') {
        return Err("HTTP request path must start with '/'".into());
    }
    let invalid = path
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7f || b == b'\r' || b == b'\n');
    if invalid {
        return Err("HTTP request path contains forbidden whitespace or control characters".into());
    }
    Ok(())
}

/// Base URL without its `http://` / `https://` scheme.
pub(crate) fn strip_scheme(base_url: &str) -> &str {
    base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))
        .unwrap_or(base_url)
}

/// `scheme://authority` of a base URL (strips path, query, and fragment).
pub(crate) fn url_origin(base_url: &str) -> String {
    let scheme = if base_url.starts_with("https://") {
        "https"
    } else {
        "http"
    };
    let rest = strip_scheme(base_url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    format!("{scheme}://{authority}")
}

/// Extract `(host, port)` from an `http://` or `https://` base URL using strict
/// RFC 3986 authority parsing (supports IPv6 `[::1]`, drops `userinfo@`, rejects
/// empty hosts, unbracketed IPv6, control characters, and whitespace).
pub(crate) fn parse_host_port(base_url: &str) -> Result<(String, u16), String> {
    let is_https = base_url.starts_with("https://");
    let rest = base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))
        .ok_or_else(|| format!("unsupported URL scheme (need http/https): {base_url}"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    let default_port = if is_https { 443 } else { 80 };
    let (host, opt_port) = parse_authority_host_port(hostport)
        .map_err(|e| format!("bad authority in base URL: {e}"))?;
    let port = opt_port.unwrap_or(default_port);
    if host.is_empty() || host.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err("base URL host is empty or contains invalid characters".into());
    }
    Ok((host, port))
}

fn parse_authority_host_port(authority: &str) -> Result<(String, Option<u16>), String> {
    if authority.is_empty()
        || authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid authority `{authority}`"));
    }

    let hostport = match authority.rsplit_once('@') {
        Some((_, rest)) if !rest.is_empty() => rest,
        Some(_) => return Err(format!("missing host after userinfo in `{authority}`")),
        None => authority,
    };

    if let Some(rest) = hostport.strip_prefix('[') {
        let Some((inner, tail)) = rest.split_once(']') else {
            return Err(format!("unclosed IPv6 bracket in `{authority}`"));
        };
        if inner.is_empty() || inner.contains('[') || inner.contains(']') {
            return Err(format!("malformed IPv6 literal in `{authority}`"));
        }
        if inner.contains('%') || inner.parse::<Ipv6Addr>().is_err() {
            return Err(format!("invalid IPv6 address `{inner}` in `{authority}`"));
        }
        if tail.is_empty() {
            return Ok((inner.to_string(), None));
        }
        let Some(port_str) = tail.strip_prefix(':') else {
            return Err(format!(
                "unexpected trailing characters after IPv6 literal in `{authority}`"
            ));
        };
        let port = parse_strict_port(port_str, authority)?;
        return Ok((inner.to_string(), Some(port)));
    }

    if hostport.contains('[') || hostport.contains(']') {
        return Err(format!("unexpected bracket in authority `{authority}`"));
    }

    match hostport.split_once(':') {
        None => Ok((hostport.to_string(), None)),
        Some((host, port_str)) => {
            if host.is_empty() {
                return Err(format!("missing host before port in `{authority}`"));
            }
            if port_str.contains(':') {
                return Err(format!(
                    "unbracketed IPv6 literal in authority `{authority}` (use `[...]`)"
                ));
            }
            let port = parse_strict_port(port_str, authority)?;
            Ok((host.to_string(), Some(port)))
        }
    }
}

fn parse_strict_port(port_str: &str, context: &str) -> Result<u16, String> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid port `{port_str}` in `{context}`"));
    }
    port_str
        .parse::<u16>()
        .map_err(|_| format!("port out of range `{port_str}` in `{context}`"))
}

/// Format an HTTP `Host` header value with brackets for bare IPv6 literals.
pub(crate) fn format_host_header(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Classify a transport error message into a stable operator error class.
pub(crate) fn classify_provider_err(err: &str) -> &'static str {
    let e = err.to_ascii_lowercase();
    if e.contains("connection refused") {
        "err_class=conn_refused"
    } else if e.contains("timed out") || e.contains("timeout") {
        "err_class=timeout"
    } else if e.contains("failed to lookup")
        || e.contains("dns")
        || e.contains("name or service")
        || e.contains("no such host")
    {
        "err_class=dns"
    } else if https::is_tls_message(&e) {
        "err_class=tls"
    } else if e.contains("connection reset") || e.contains("broken pipe") {
        "err_class=reset"
    } else {
        "err_class=other"
    }
}

/// One-line smoke failure reason; TLS failures name the trust-anchor knobs.
pub(crate) fn failure_reason(err: &str) -> String {
    if classify_provider_err(err) == "err_class=tls" {
        format!("TLS failure: {}", https::TLS_HINT)
    } else {
        "provider unreachable".into()
    }
}

/// Provider TCP reachability probe with short backoff.
pub(crate) fn tcp_probe(base_url: &str) -> Result<(), String> {
    tcp_probe_retries(base_url, 3)
}

fn tcp_probe_retries(base_url: &str, attempts: u32) -> Result<(), String> {
    let proxy = if base_url.starts_with("https://") {
        https::probe_proxy(base_url)
    } else {
        None
    };
    let (host, port) = match proxy {
        Some(target) => {
            println!("tcp_target=proxy");
            target
        }
        None => parse_host_port(base_url)?,
    };
    let attempts = attempts.max(1);
    let mut last = String::new();
    for i in 1..=attempts {
        match TcpStream::connect((host.as_str(), port)) {
            Ok(stream) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                if i > 1 {
                    eprintln!("note: provider tcp retry ok attempt={i}/{attempts}");
                }
                return Ok(());
            }
            Err(e) => {
                last = format!("connect {host}:{port}: {e}");
                eprintln!(
                    "note: provider tcp fail attempt={i}/{attempts}: {last} ({})",
                    classify_provider_err(&last)
                );
                if i < attempts {
                    std::thread::sleep(Duration::from_millis(40 * u64::from(i)));
                }
            }
        }
    }
    Err(format!(
        "{last} [{}] (retries={attempts})",
        classify_provider_err(&last)
    ))
}

fn base_path_trimmed(base_url: &str) -> String {
    let without_query = strip_scheme(base_url)
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    without_query
        .split_once('/')
        .map(|(_, p)| format!("/{}", p.trim_end_matches('/')))
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string()
}

/// Resolve the HTTP path for OpenAI-compatible `/v1/chat/completions`.
pub(crate) fn chat_completions_path(base_url: &str) -> String {
    let base = base_path_trimmed(base_url);
    if base.is_empty() {
        "/v1/chat/completions".into()
    } else if base.ends_with("/chat/completions") {
        base
    } else {
        format!("{base}/chat/completions")
    }
}

/// Resolve the HTTP path for Anthropic `/v1/messages`.
pub(crate) fn anthropic_messages_path(base_url: &str) -> String {
    let base = base_path_trimmed(base_url);
    if base.is_empty() {
        "/v1/messages".into()
    } else if base.ends_with("/messages") {
        base
    } else if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    }
}

/// Resolve the HTTP path for Gemini `/v1beta/models/<model>:generateContent`.
pub(crate) fn gemini_generate_path(base_url: &str, model: &str) -> Result<String, String> {
    let clean_model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    let valid_chars = !clean_model.is_empty()
        && !clean_model.contains("..")
        && clean_model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid_chars {
        return Err(format!("invalid Gemini model identifier: `{model}`"));
    }
    let base = base_path_trimmed(base_url);
    if base.is_empty() {
        Ok(format!("/v1beta/models/{clean_model}:generateContent"))
    } else if base.ends_with("/v1beta") || base.ends_with("/v1") {
        Ok(format!("{base}/models/{clean_model}:generateContent"))
    } else {
        Ok(format!(
            "{base}/v1beta/models/{clean_model}:generateContent"
        ))
    }
}

/// Resolve the HTTP path for provider model listing probes.
pub(crate) fn models_path(kind: ProviderKind, base_url: &str) -> String {
    let base = base_path_trimmed(base_url);
    match kind {
        ProviderKind::OpenAiCompat | ProviderKind::Xai => {
            if base.is_empty() {
                "/models".into()
            } else {
                format!("{base}/models")
            }
        }
        ProviderKind::Anthropic => {
            if base.is_empty() {
                "/v1/models".into()
            } else if base.ends_with("/v1") {
                format!("{base}/models")
            } else {
                format!("{base}/v1/models")
            }
        }
        ProviderKind::Gemini => {
            if base.is_empty() {
                "/v1beta/models".into()
            } else if base.ends_with("/v1beta") || base.ends_with("/v1") {
                format!("{base}/models")
            } else {
                format!("{base}/v1beta/models")
            }
        }
    }
}

fn provider_headers(
    kind: ProviderKind,
    api_key: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    let mut headers: Vec<(String, String)> = Vec::new();
    match kind {
        ProviderKind::OpenAiCompat | ProviderKind::Xai => {
            if let Some(key) = api_key {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
        }
        ProviderKind::Anthropic => {
            headers.push(("anthropic-version".into(), ANTHROPIC_VERSION.into()));
            if let Some(key) = api_key {
                headers.push(("x-api-key".into(), key.to_string()));
            }
        }
        ProviderKind::Gemini => {
            if let Some(key) = api_key {
                headers.push(("x-goog-api-key".into(), key.to_string()));
            }
        }
    }
    for (k, v) in &headers {
        validate_header_name(k)?;
        validate_header_value(k, v)?;
    }
    Ok(headers)
}

/// Encode a provider-specific JSON chat request strictly via `serde_json`.
pub fn encode_chat_request_body(req: &ChatRequest) -> Result<String, String> {
    let trimmed_messages: Vec<ChatMessage> = req
        .messages
        .iter()
        .map(|m| ChatMessage {
            role: m.role.clone(),
            content: truncate_chars(&m.content, 12_000),
        })
        .collect();

    match req.provider {
        ProviderKind::OpenAiCompat | ProviderKind::Xai => {
            #[derive(Serialize)]
            struct OpenAiPayload<'a> {
                model: &'a str,
                messages: &'a [ChatMessage],
                stream: bool,
                #[serde(skip_serializing_if = "Option::is_none")]
                max_tokens: Option<u32>,
            }
            let payload = OpenAiPayload {
                model: &req.model,
                messages: &trimmed_messages,
                stream: false,
                max_tokens: req.max_tokens.filter(|&n| n > 0),
            };
            serde_json::to_string(&payload).map_err(|e| format!("serialize openai payload: {e}"))
        }
        ProviderKind::Anthropic => {
            #[derive(Serialize)]
            struct AnthropicMsg<'a> {
                role: &'a str,
                content: &'a str,
            }
            #[derive(Serialize)]
            struct AnthropicPayload<'a> {
                model: &'a str,
                max_tokens: u32,
                #[serde(skip_serializing_if = "Option::is_none")]
                system: Option<String>,
                messages: Vec<AnthropicMsg<'a>>,
            }
            let mut system_parts = Vec::new();
            let mut turns = Vec::new();
            for msg in &trimmed_messages {
                if msg.role == "system" {
                    system_parts.push(msg.content.as_str());
                } else {
                    let role = if msg.role == "assistant" {
                        "assistant"
                    } else {
                        "user"
                    };
                    turns.push(AnthropicMsg {
                        role,
                        content: &msg.content,
                    });
                }
            }
            let system = if system_parts.is_empty() {
                None
            } else {
                Some(system_parts.join("\n\n"))
            };
            let payload = AnthropicPayload {
                model: &req.model,
                max_tokens: req
                    .max_tokens
                    .unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS)
                    .max(1),
                system,
                messages: turns,
            };
            serde_json::to_string(&payload).map_err(|e| format!("serialize anthropic payload: {e}"))
        }
        ProviderKind::Gemini => {
            #[derive(Serialize)]
            struct GeminiPart<'a> {
                text: &'a str,
            }
            #[derive(Serialize)]
            struct GeminiSystem<'a> {
                parts: Vec<GeminiPart<'a>>,
            }
            #[derive(Serialize)]
            struct GeminiContent<'a> {
                role: &'a str,
                parts: Vec<GeminiPart<'a>>,
            }
            #[derive(Serialize)]
            #[serde(rename_all = "camelCase")]
            struct GeminiGenerationConfig {
                max_output_tokens: u32,
            }
            #[derive(Serialize)]
            #[serde(rename_all = "camelCase")]
            struct GeminiPayload<'a> {
                #[serde(skip_serializing_if = "Option::is_none")]
                system_instruction: Option<GeminiSystem<'a>>,
                contents: Vec<GeminiContent<'a>>,
                #[serde(skip_serializing_if = "Option::is_none")]
                generation_config: Option<GeminiGenerationConfig>,
            }
            let mut system_parts = Vec::new();
            let mut contents = Vec::new();
            for msg in &trimmed_messages {
                if msg.role == "system" {
                    system_parts.push(GeminiPart { text: &msg.content });
                } else {
                    let role = if msg.role == "assistant" || msg.role == "model" {
                        "model"
                    } else {
                        "user"
                    };
                    contents.push(GeminiContent {
                        role,
                        parts: vec![GeminiPart { text: &msg.content }],
                    });
                }
            }
            let system_instruction = if system_parts.is_empty() {
                None
            } else {
                Some(GeminiSystem {
                    parts: system_parts,
                })
            };
            let generation_config = req
                .max_tokens
                .filter(|&n| n > 0)
                .map(|max_output_tokens| GeminiGenerationConfig { max_output_tokens });
            let payload = GeminiPayload {
                system_instruction,
                contents,
                generation_config,
            };
            serde_json::to_string(&payload).map_err(|e| format!("serialize gemini payload: {e}"))
        }
    }
}

/// Extract assistant reply text from a provider JSON response strictly via `serde_json`.
pub fn extract_assistant_text(kind: ProviderKind, raw_body: &str) -> Option<String> {
    let val: Value = serde_json::from_str(raw_body).ok()?;
    match kind {
        ProviderKind::OpenAiCompat | ProviderKind::Xai => {
            let content = val
                .get("choices")?
                .as_array()?
                .first()?
                .get("message")?
                .get("content")?;
            if let Some(s) = content.as_str() {
                return (!s.is_empty()).then(|| s.to_string());
            }
            if let Some(parts) = content.as_array() {
                let joined: Vec<&str> = parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect();
                let combined = joined.join("\n");
                return (!combined.is_empty()).then_some(combined);
            }
            None
        }
        ProviderKind::Anthropic => {
            let blocks = val.get("content")?.as_array()?;
            let mut parts = Vec::new();
            for block in blocks {
                let is_text = block
                    .get("type")
                    .and_then(Value::as_str)
                    .map(|t| t == "text")
                    .unwrap_or(true);
                if is_text {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        parts.push(t);
                    }
                }
            }
            let combined = parts.join("\n");
            (!combined.is_empty()).then_some(combined)
        }
        ProviderKind::Gemini => {
            let parts = val
                .get("candidates")?
                .as_array()?
                .first()?
                .get("content")?
                .get("parts")?
                .as_array()?;
            let texts: Vec<&str> = parts
                .iter()
                .filter(|p| p.get("thought").and_then(Value::as_bool) != Some(true))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            let combined = texts.join("\n");
            (!combined.is_empty()).then_some(combined)
        }
    }
}

/// Send a multi-provider chat completion request over native HTTP or HTTPS.
pub fn send_chat(req: &ChatRequest) -> Result<ChatResponse, String> {
    let body = encode_chat_request_body(req)?;
    let path = match req.provider {
        ProviderKind::OpenAiCompat | ProviderKind::Xai => chat_completions_path(&req.base_url),
        ProviderKind::Anthropic => anthropic_messages_path(&req.base_url),
        ProviderKind::Gemini => gemini_generate_path(&req.base_url, &req.model)?,
    };
    validate_request_path(&path)?;
    let headers = provider_headers(req.provider, req.api_key.as_deref())?;
    let (status, raw_body) = http_post_json(
        &req.base_url,
        &path,
        &body,
        &headers,
        MAX_HTTP_RESPONSE_BYTES,
    )?;
    let assistant_text = extract_assistant_text(req.provider, &raw_body);
    Ok(ChatResponse {
        status,
        raw_body,
        assistant_text,
    })
}

/// Probe a provider's model listing endpoint over native HTTP or HTTPS.
pub(crate) fn http_get_models(
    kind: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
) -> Result<(u16, String), String> {
    let path = models_path(kind, base_url);
    validate_request_path(&path)?;
    let headers = provider_headers(kind, api_key)?;
    let (status, body) = http_get_json(base_url, &path, &headers, 64 * 1024)?;
    Ok((status, body.chars().take(512).collect()))
}

/// Send a raw JSON body to an OpenAI-compatible chat endpoint (used by `proxy.rs`).
pub(crate) fn http_post_openai_raw(
    base_url: &str,
    body: &str,
    api_key: Option<&str>,
) -> Result<(u16, String), String> {
    let path = chat_completions_path(base_url);
    validate_request_path(&path)?;
    let headers = provider_headers(ProviderKind::OpenAiCompat, api_key)?;
    http_post_json(base_url, &path, body, &headers, MAX_HTTP_RESPONSE_BYTES)
}

fn http_get_json(
    base_url: &str,
    path: &str,
    headers: &[(String, String)],
    max_bytes: usize,
) -> Result<(u16, String), String> {
    validate_request_path(path)?;
    for (k, v) in headers {
        validate_header_name(k)?;
        validate_header_value(k, v)?;
    }
    if base_url.starts_with("https://") {
        let _ = parse_host_port(base_url)?;
        let url = format!("{}{path}", url_origin(base_url));
        let borrowed: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        return https::get_json_with_headers(&url, &borrowed, max_bytes);
    }
    let (host, port) = parse_host_port(base_url)?;
    let mut stream = TcpStream::connect((host.as_str(), port))
        .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let host_hdr = format_host_header(&host, port);
    validate_header_value("Host", &host_hdr)?;
    let mut req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_hdr}\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nConnection: close\r\n"
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    read_plain_http_response(&mut stream, max_bytes)
}

fn http_post_json(
    base_url: &str,
    path: &str,
    body: &str,
    headers: &[(String, String)],
    max_bytes: usize,
) -> Result<(u16, String), String> {
    validate_request_path(path)?;
    for (k, v) in headers {
        validate_header_name(k)?;
        validate_header_value(k, v)?;
    }
    if base_url.starts_with("https://") {
        let _ = parse_host_port(base_url)?;
        let url = format!("{}{path}", url_origin(base_url));
        let borrowed: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (status, resp_body) = https::post_json_with_headers(&url, body, &borrowed, max_bytes)?;
        if status >= 500 {
            eprintln!("note: chat upstream status={status} — no blind POST retry");
        }
        return Ok((status, resp_body));
    }
    let (host, port) = parse_host_port(base_url)?;
    let host_hdr = format_host_header(&host, port);
    validate_header_value("Host", &host_hdr)?;
    let mut last_conn = String::new();
    let mut stream = None;
    for i in 1..=3u32 {
        match TcpStream::connect((host.as_str(), port)) {
            Ok(s) => {
                if i > 1 {
                    eprintln!(
                        "note: chat connect retry ok attempt={i}/3 ({})",
                        classify_provider_err(&last_conn)
                    );
                }
                stream = Some(s);
                break;
            }
            Err(e) => {
                last_conn = format!("connect {host}:{port}: {e}");
                eprintln!(
                    "note: chat connect fail attempt={i}/3: {last_conn} ({})",
                    classify_provider_err(&last_conn)
                );
                if i < 3 {
                    std::thread::sleep(Duration::from_millis(40 * u64::from(i)));
                }
            }
        }
    }
    let mut stream =
        stream.ok_or_else(|| format!("{last_conn} [{}]", classify_provider_err(&last_conn)))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_hdr}\r\nContent-Type: application/json\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).map_err(|e| {
        format!(
            "write headers: {e} [{}]",
            classify_provider_err(&e.to_string())
        )
    })?;
    stream.write_all(body.as_bytes()).map_err(|e| {
        format!(
            "write body: {e} [{}]",
            classify_provider_err(&e.to_string())
        )
    })?;
    let (status, resp_body) = read_plain_http_response(&mut stream, max_bytes)
        .map_err(|e| format!("read: {e} [{}]", classify_provider_err(&e)))?;
    if status == 0 || status >= 500 {
        eprintln!(
            "note: chat upstream status={status} ({}) — no blind POST retry",
            classify_provider_err(&format!("http {status}"))
        );
    }
    Ok((status, resp_body))
}

fn read_plain_http_response(
    stream: &mut impl Read,
    max_bytes: usize,
) -> Result<(u16, String), String> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let max_total = max_bytes.saturating_add(MAX_HTTP_HEADER_BYTES);

    // Read until we have the final (non-1xx) response header block.
    let (head_str, status, body_start) = loop {
        while buf.windows(4).position(|w| w == b"\r\n\r\n").is_none() {
            let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("incomplete HTTP response headers".into());
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() > MAX_HTTP_HEADER_BYTES {
                return Err("HTTP response headers exceed limit".into());
            }
        }
        let split = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| "incomplete HTTP response headers".to_string())?;
        let head = String::from_utf8_lossy(&buf[..split]).into_owned();
        let status = parse_status_code(&head);
        if (100..200).contains(&status) {
            buf.drain(..split + 4);
            continue;
        }
        break (head, status, split + 4);
    };

    let is_chunked = head_str.lines().any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let content_length = head_str.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("content-length") {
            v.trim().parse::<usize>().ok()
        } else {
            None
        }
    });

    if let Some(cl) = content_length {
        if !is_chunked && cl > max_bytes {
            return Err(format!(
                "HTTP response Content-Length {cl} exceeds {max_bytes} byte limit"
            ));
        }
    }

    // Read body bounded to max_total, stopping promptly once Content-Length is satisfied.
    if let Some(cl) = content_length {
        if !is_chunked {
            while buf.len().saturating_sub(body_start) < cl {
                let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > max_total {
                    return Err(format!("HTTP response exceeds {max_bytes} byte limit"));
                }
            }
            let raw_body = &buf[body_start..];
            if raw_body.len() < cl {
                return Err(format!(
                    "truncated HTTP response body ({} < Content-Length {cl})",
                    raw_body.len()
                ));
            }
            return Ok((
                status,
                String::from_utf8_lossy(&raw_body[..cl]).into_owned(),
            ));
        }
    }

    loop {
        let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > max_total {
            return Err(format!("HTTP response exceeds {max_bytes} byte limit"));
        }
    }

    let raw_body = &buf[body_start..];
    let decoded = if is_chunked {
        decode_chunked(raw_body, max_bytes)?
    } else {
        if raw_body.len() > max_bytes {
            return Err(format!("HTTP response exceeds {max_bytes} byte limit"));
        }
        raw_body.to_vec()
    };
    Ok((status, String::from_utf8_lossy(&decoded).into_owned()))
}

fn parse_status_code(head: &str) -> u16 {
    head.lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

pub(crate) fn decode_chunked(mut data: &[u8], max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") {
        let size_line = String::from_utf8_lossy(&data[..crlf]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        if size_hex.is_empty() {
            return Err("malformed chunked response: empty chunk size".into());
        }
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("malformed chunked response: invalid hex size `{size_hex}`"))?;
        data = &data[crlf + 2..];
        if chunk_len == 0 {
            return Ok(out);
        }
        if data.len() < chunk_len + 2 {
            return Err("truncated chunked HTTP response".into());
        }
        if out.len().saturating_add(chunk_len) > max_bytes {
            return Err(format!(
                "chunked HTTP response exceeds {max_bytes} byte limit"
            ));
        }
        out.extend_from_slice(&data[..chunk_len]);
        data = &data[chunk_len..];
        if !data.starts_with(b"\r\n") {
            return Err("malformed chunked response: missing trailing CRLF".into());
        }
        data = &data[2..];
    }
    Err("truncated chunked HTTP response: missing terminal 0 chunk".into())
}
