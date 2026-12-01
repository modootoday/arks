//! MCP server transports:
//! - `--stdio`: seamless `Content-Length: N\r\n\r\n<json>` AND line-delimited JSON-RPC (`{...}\n`),
//!   capped at 4 MiB per message with clean EOF termination.
//! - `--http <addr>`: bounded HTTP/1.1 JSON-RPC 2.0 server (`POST /`, `POST /mcp`, `GET /health`)
//!   enforcing mandatory bearer authentication off-loopback with constant-time token verification.

#![forbid(unsafe_code)]

use crate::cmd::mcp::McpContext;
use crate::cmd::mcp::protocol::{
    self, ERR_INVALID_REQUEST, ERR_PARSE, ERR_UNAUTHORIZED, JsonRpcResponse,
};
use crate::error::{CliError, CliResult};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

pub const DEFAULT_HTTP_ADDR: &str = "127.0.0.1:3931";
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_HEADER_COUNT: usize = 64;
const MAX_HEADER_LINE_BYTES: usize = 8192;
const HTTP_REQUEST_DEADLINE: Duration = Duration::from_secs(15);
const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(15);

/// Framing detected for an incoming `--stdio` MCP message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdioFraming {
    ContentLength,
    LineDelimited,
}

/// Fail-closed security invariant for HTTP transport: non-loopback bind addresses
/// MUST configure a non-empty bearer token before binding the listening socket.
pub fn validate_http_security(addr: SocketAddr, auth_token: Option<&str>) -> CliResult<()> {
    if !addr.ip().is_loopback() {
        let has_token = auth_token.is_some_and(|t| !t.trim().is_empty());
        if !has_token {
            return Err(CliError::Usage(format!(
                "refusing to bind MCP HTTP server on non-loopback address `{addr}` without `--auth-token` (or `ARKS_MCP_AUTH_TOKEN`)"
            )));
        }
    }
    Ok(())
}

/// Constant-time byte slice equality via fixed 32-byte SHA-256 digest XOR fold
/// so neither token contents nor token length leak via comparison timing.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let da = arks_hash::hash_container_bytes(arks_hash::ObjectFormat::Sha256, a);
    let db = arks_hash::hash_container_bytes(arks_hash::ObjectFormat::Sha256, b);
    let ba = da.as_bytes();
    let bb = db.as_bytes();
    let mut diff: u8 = u8::from(ba.len() != 32 || bb.len() != 32);
    for (&x, &y) in ba.iter().zip(bb.iter()) {
        diff |= core::hint::black_box(x ^ y);
    }
    core::hint::black_box(diff) == 0
}

fn is_http_tchar(b: u8) -> bool {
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
}

fn parse_strict_content_length(raw: &str) -> Result<usize, String> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid Content-Length header".into());
    }
    raw.parse::<usize>()
        .map_err(|_| "invalid Content-Length header".into())
}

fn validate_transfer_encoding(raw: &str) -> Result<(), String> {
    let tokens: Vec<&str> = raw
        .split(',')
        .map(|t| t.trim_matches([' ', '\t']))
        .collect();
    if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("chunked") {
        Ok(())
    } else {
        Err("unsupported or malformed Transfer-Encoding header".into())
    }
}

fn is_valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

fn is_loopback_host_port(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.contains('@') || s.contains('/') || s.contains('\\') {
        return false;
    }
    if let Some(after_bracket) = s.strip_prefix('[') {
        let Some((inside, rest)) = after_bracket.split_once(']') else {
            return false;
        };
        if inside != "::1" {
            return false;
        }
        return rest.is_empty() || rest.strip_prefix(':').is_some_and(is_valid_port);
    }
    let (host, port_ok) = match s.split_once(':') {
        Some((h, p)) => (h, is_valid_port(p)),
        None => (s, true),
    };
    port_ok && (host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost"))
}

fn is_loopback_origin(raw: &str) -> bool {
    let s = raw.trim();
    let Some((scheme, rest)) = s.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    if rest.contains(['/', '?', '#', '@', '\\']) {
        return false;
    }
    is_loopback_host_port(rest)
}

fn is_timeout_err(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

struct DeadlineStream {
    stream: TcpStream,
    deadline: Instant,
}

impl DeadlineStream {
    fn new(stream: TcpStream, deadline: Instant) -> Self {
        Self { stream, deadline }
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP request deadline exceeded",
            ));
        }
        let remaining = self.deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP request deadline exceeded",
            ));
        }
        let _ = self
            .stream
            .set_read_timeout(Some(remaining.max(Duration::from_millis(1))));
        self.stream.read(buf)
    }
}

#[derive(Debug)]
enum ReadLineError {
    TooLong,
    InvalidUtf8,
    Io(io::Error),
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, ReadLineError> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().map_err(ReadLineError::Io)?;
        if available.is_empty() {
            if total == 0 {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > max_bytes {
                return Err(ReadLineError::TooLong);
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let len = available.len();
        if total + len > max_bytes {
            return Err(ReadLineError::TooLong);
        }
        buf.extend_from_slice(available);
        total += len;
        reader.consume(len);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| ReadLineError::InvalidUtf8)
}

enum StdioReadError {
    Eof,
    Fatal {
        framing: StdioFraming,
        message: String,
    },
}

fn read_stdio_message<R: BufRead>(
    reader: &mut R,
    default_framing: StdioFraming,
) -> Result<Option<(String, StdioFraming)>, StdioReadError> {
    let first_line = loop {
        match read_bounded_line(reader, MAX_MESSAGE_BYTES + 2) {
            Ok(None) => return Ok(None),
            Ok(Some(line)) => {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if !trimmed.trim().is_empty() {
                    break trimmed.to_string();
                }
            }
            Err(ReadLineError::TooLong) => {
                return Err(StdioReadError::Fatal {
                    framing: default_framing,
                    message: format!("message line exceeds {MAX_MESSAGE_BYTES} byte limit"),
                });
            }
            Err(ReadLineError::InvalidUtf8) => {
                return Err(StdioReadError::Fatal {
                    framing: default_framing,
                    message: "invalid UTF-8 input".into(),
                });
            }
            Err(ReadLineError::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(StdioReadError::Eof);
            }
            Err(ReadLineError::Io(e)) => {
                return Err(StdioReadError::Fatal {
                    framing: default_framing,
                    message: format!("stdio read error: {e}"),
                });
            }
        }
    };

    let lead = first_line.trim_start();
    if lead.starts_with('{') || lead.starts_with('[') {
        return Ok(Some((first_line, StdioFraming::LineDelimited)));
    }

    // Enter LSP/MCP header mode strictly when the first line begins with
    // `Content-Length:` or `Content-Type:` (case-insensitive).
    if let Some((k, v)) = first_line.split_once(':') {
        if k.eq_ignore_ascii_case("content-length") || k.eq_ignore_ascii_case("content-type") {
            let mut content_length: Option<usize> = None;
            if k.eq_ignore_ascii_case("content-length") {
                let parsed =
                    parse_strict_content_length(v.trim()).map_err(|msg| StdioReadError::Fatal {
                        framing: StdioFraming::ContentLength,
                        message: msg,
                    })?;
                content_length = Some(parsed);
            }
            let mut header_count = 1usize;
            loop {
                let hdr_line = match read_bounded_line(reader, MAX_HEADER_LINE_BYTES) {
                    Ok(Some(l)) => l,
                    Ok(None) => return Err(StdioReadError::Eof),
                    Err(ReadLineError::TooLong) => {
                        return Err(StdioReadError::Fatal {
                            framing: StdioFraming::ContentLength,
                            message: "MCP framing header line exceeds maximum allowed size".into(),
                        });
                    }
                    Err(ReadLineError::InvalidUtf8) => {
                        return Err(StdioReadError::Fatal {
                            framing: StdioFraming::ContentLength,
                            message: "invalid UTF-8 in MCP framing header".into(),
                        });
                    }
                    Err(ReadLineError::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        return Err(StdioReadError::Eof);
                    }
                    Err(ReadLineError::Io(e)) => {
                        return Err(StdioReadError::Fatal {
                            framing: StdioFraming::ContentLength,
                            message: format!("stdio header read error: {e}"),
                        });
                    }
                };
                let trimmed = hdr_line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    break;
                }
                header_count += 1;
                if header_count > MAX_HEADER_COUNT {
                    return Err(StdioReadError::Fatal {
                        framing: StdioFraming::ContentLength,
                        message: "too many MCP framing headers".into(),
                    });
                }
                let Some((hk, hv)) = trimmed.split_once(':') else {
                    return Err(StdioReadError::Fatal {
                        framing: StdioFraming::ContentLength,
                        message: "malformed MCP framing header".into(),
                    });
                };
                if hk.is_empty() || !hk.bytes().all(is_http_tchar) {
                    return Err(StdioReadError::Fatal {
                        framing: StdioFraming::ContentLength,
                        message: "invalid MCP framing header name".into(),
                    });
                }
                if hk.eq_ignore_ascii_case("content-length") {
                    if content_length.is_some() {
                        return Err(StdioReadError::Fatal {
                            framing: StdioFraming::ContentLength,
                            message: "duplicate Content-Length header".into(),
                        });
                    }
                    let parsed = parse_strict_content_length(hv.trim()).map_err(|msg| {
                        StdioReadError::Fatal {
                            framing: StdioFraming::ContentLength,
                            message: msg,
                        }
                    })?;
                    content_length = Some(parsed);
                }
            }
            let Some(len) = content_length else {
                return Err(StdioReadError::Fatal {
                    framing: StdioFraming::ContentLength,
                    message: "missing Content-Length header".into(),
                });
            };
            if len > MAX_MESSAGE_BYTES {
                return Err(StdioReadError::Fatal {
                    framing: StdioFraming::ContentLength,
                    message: format!("message body exceeds {MAX_MESSAGE_BYTES} byte limit"),
                });
            }
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body).map_err(|e| {
                if e.kind() == io::ErrorKind::UnexpectedEof {
                    StdioReadError::Eof
                } else {
                    StdioReadError::Fatal {
                        framing: StdioFraming::ContentLength,
                        message: format!("failed to read MCP body: {e}"),
                    }
                }
            })?;
            let body_str = String::from_utf8(body).map_err(|_| StdioReadError::Fatal {
                framing: StdioFraming::ContentLength,
                message: "invalid UTF-8 MCP body".into(),
            })?;
            return Ok(Some((body_str, StdioFraming::ContentLength)));
        }
    }

    // Fallback: pass malformed non-header line to JSON-RPC handler so it emits `-32700`.
    Ok(Some((first_line, StdioFraming::LineDelimited)))
}

fn write_stdio_response<W: Write>(
    writer: &mut W,
    resp: &JsonRpcResponse,
    framing: StdioFraming,
) -> io::Result<()> {
    let payload = serde_json::to_string(resp).map_err(io::Error::other)?;
    match framing {
        StdioFraming::ContentLength => {
            write!(
                writer,
                "Content-Length: {}\r\n\r\n{}",
                payload.len(),
                payload
            )?;
        }
        StdioFraming::LineDelimited => {
            writeln!(writer, "{payload}")?;
        }
    }
    writer.flush()
}

/// Serve MCP over process stdin/stdout until EOF (or one message when `once == true`).
pub fn serve_stdio(ctx: &McpContext, once: bool) -> CliResult<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    serve_stdio_io(&mut reader, &mut writer, ctx, once)
}

/// Testable reader/writer core for the `--stdio` transport.
pub fn serve_stdio_io<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    ctx: &McpContext,
    once: bool,
) -> CliResult<()> {
    let mut active_framing = StdioFraming::LineDelimited;
    loop {
        match read_stdio_message(reader, active_framing) {
            Ok(None) => break,
            Ok(Some((raw, framing))) => {
                active_framing = framing;
                if let Some(resp) = protocol::handle_raw_message(&raw, ctx) {
                    write_stdio_response(writer, &resp, framing)?;
                }
                if once {
                    break;
                }
            }
            Err(StdioReadError::Eof) => break,
            Err(StdioReadError::Fatal { framing, message }) => {
                let err_resp = JsonRpcResponse::err(
                    Value::Null,
                    ERR_PARSE,
                    format!("transport frame error: {message}"),
                    None,
                );
                let _ = write_stdio_response(writer, &err_resp, framing);
                // Fail closed: abort stdio loop cleanly so unconsumed oversized/desynced
                // tail bytes can never be parsed or executed as new JSON-RPC requests.
                break;
            }
        }
    }
    Ok(())
}

/// Serve MCP over HTTP/1.1 (`POST /`, `POST /mcp`, `GET /health`).
pub fn serve_http(
    ctx: &McpContext,
    addr: SocketAddr,
    auth_token: Option<&str>,
    once: bool,
) -> CliResult<()> {
    validate_http_security(addr, auth_token)?;

    let listener = TcpListener::bind(addr)
        .map_err(|e| CliError::Msg(format!("failed to bind MCP HTTP listener on `{addr}`: {e}")))?;
    let bound = listener
        .local_addr()
        .map_err(|e| CliError::Msg(format!("failed to query bound address: {e}")))?;
    let is_loopback = bound.ip().is_loopback();
    eprintln!("arks mcp serve listening on http://{bound}");

    for incoming in listener.incoming() {
        let Ok(stream) = incoming else {
            continue;
        };
        let handled_mcp = handle_http_connection(stream, ctx, auth_token, is_loopback);
        if once && handled_mcp {
            break;
        }
    }
    Ok(())
}

fn handle_http_connection(
    stream: TcpStream,
    ctx: &McpContext,
    auth_token: Option<&str>,
    is_loopback: bool,
) -> bool {
    let deadline = Instant::now() + HTTP_REQUEST_DEADLINE;
    let _ = stream.set_write_timeout(Some(SOCKET_WRITE_TIMEOUT));

    let Ok(mut writer) = stream.try_clone() else {
        return false;
    };
    let mut reader = BufReader::new(DeadlineStream::new(stream, deadline));

    let req_line = match read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES) {
        Ok(Some(line)) => line,
        Ok(None) => return false,
        Err(ReadLineError::TooLong) => {
            write_json_response(
                &mut writer,
                414,
                "URI Too Long",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "HTTP request line exceeds maximum allowed size",
                    None,
                ),
            );
            return false;
        }
        Err(ReadLineError::InvalidUtf8) => {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "invalid UTF-8 in HTTP request line",
                    None,
                ),
            );
            return false;
        }
        Err(ReadLineError::Io(e)) if is_timeout_err(&e) => {
            write_json_response(
                &mut writer,
                408,
                "Request Timeout",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "HTTP request deadline exceeded",
                    None,
                ),
            );
            return false;
        }
        Err(ReadLineError::Io(_)) => return false,
    };

    let req_trimmed = match req_line.strip_suffix("\r\n") {
        Some(t) => t,
        None => match req_line.strip_suffix('\n') {
            Some(t) => t,
            None => {
                write_json_response(
                    &mut writer,
                    400,
                    "Bad Request",
                    None,
                    &JsonRpcResponse::err(
                        Value::Null,
                        ERR_INVALID_REQUEST,
                        "unterminated HTTP request line",
                        None,
                    ),
                );
                return false;
            }
        },
    };
    if req_trimmed.contains('\r') || req_trimmed.contains('\0') {
        write_json_response(
            &mut writer,
            400,
            "Bad Request",
            None,
            &JsonRpcResponse::err(
                Value::Null,
                ERR_INVALID_REQUEST,
                "malformed HTTP request line",
                None,
            ),
        );
        return false;
    }
    let parts: Vec<&str> = req_trimmed.split(' ').collect();
    let (method, target, version) = match parts.as_slice() {
        [m, t, v] if !m.is_empty() && !t.is_empty() && !v.is_empty() => (*m, *t, *v),
        _ => {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "malformed HTTP request line",
                    None,
                ),
            );
            return false;
        }
    };
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        write_json_response(
            &mut writer,
            400,
            "Bad Request",
            None,
            &JsonRpcResponse::err(
                Value::Null,
                ERR_INVALID_REQUEST,
                format!("unsupported HTTP version `{version}` (expected HTTP/1.0 or HTTP/1.1)"),
                None,
            ),
        );
        return false;
    }
    let path = target.split('?').next().unwrap_or(target);

    let mut headers: HashMap<String, String> = HashMap::new();
    let mut header_count = 0usize;
    loop {
        let line = match read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES) {
            Ok(Some(l)) => l,
            Ok(None) => {
                write_json_response(
                    &mut writer,
                    400,
                    "Bad Request",
                    None,
                    &JsonRpcResponse::err(
                        Value::Null,
                        ERR_INVALID_REQUEST,
                        "unexpected EOF while reading HTTP headers",
                        None,
                    ),
                );
                return false;
            }
            Err(ReadLineError::TooLong) => {
                write_json_response(
                    &mut writer,
                    431,
                    "Request Header Fields Too Large",
                    None,
                    &JsonRpcResponse::err(
                        Value::Null,
                        ERR_INVALID_REQUEST,
                        "HTTP header line exceeds maximum allowed size",
                        None,
                    ),
                );
                return false;
            }
            Err(ReadLineError::InvalidUtf8) => {
                write_json_response(
                    &mut writer,
                    400,
                    "Bad Request",
                    None,
                    &JsonRpcResponse::err(
                        Value::Null,
                        ERR_INVALID_REQUEST,
                        "invalid UTF-8 in HTTP header",
                        None,
                    ),
                );
                return false;
            }
            Err(ReadLineError::Io(e)) if is_timeout_err(&e) => {
                write_json_response(
                    &mut writer,
                    408,
                    "Request Timeout",
                    None,
                    &JsonRpcResponse::err(
                        Value::Null,
                        ERR_INVALID_REQUEST,
                        "HTTP request deadline exceeded",
                        None,
                    ),
                );
                return false;
            }
            Err(ReadLineError::Io(_)) => return false,
        };
        let trimmed = match line.strip_suffix("\r\n") {
            Some(t) => t,
            None => match line.strip_suffix('\n') {
                Some(t) => t,
                None => {
                    write_json_response(
                        &mut writer,
                        400,
                        "Bad Request",
                        None,
                        &JsonRpcResponse::err(
                            Value::Null,
                            ERR_INVALID_REQUEST,
                            "unterminated HTTP header line",
                            None,
                        ),
                    );
                    return false;
                }
            },
        };
        if trimmed.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADER_COUNT {
            write_json_response(
                &mut writer,
                431,
                "Request Header Fields Too Large",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    format!("HTTP header count exceeds limit ({MAX_HEADER_COUNT})"),
                    None,
                ),
            );
            return false;
        }
        let Some((k, v)) = trimmed.split_once(':') else {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "malformed HTTP header line (missing colon)",
                    None,
                ),
            );
            return false;
        };
        if k.is_empty() || !k.bytes().all(is_http_tchar) {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "invalid HTTP header name (RFC 9112 §5.1)",
                    None,
                ),
            );
            return false;
        }
        if v.bytes()
            .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
        {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "invalid control character in HTTP header value",
                    None,
                ),
            );
            return false;
        }
        let key = k.to_ascii_lowercase();
        let val = v.trim_matches([' ', '\t']).to_string();
        if matches!(
            key.as_str(),
            "content-length" | "transfer-encoding" | "authorization" | "host" | "origin"
        ) && headers.contains_key(&key)
        {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    format!("duplicate `{key}` header rejected"),
                    None,
                ),
            );
            return false;
        }
        headers.insert(key, val);
    }

    // RFC 9112 §6.3 smuggling guard: reject simultaneous Transfer-Encoding and Content-Length.
    if headers.contains_key("transfer-encoding") && headers.contains_key("content-length") {
        write_json_response(
            &mut writer,
            400,
            "Bad Request",
            None,
            &JsonRpcResponse::err(
                Value::Null,
                ERR_INVALID_REQUEST,
                "simultaneous Transfer-Encoding and Content-Length headers rejected",
                None,
            ),
        );
        return false;
    }
    if let Some(te) = headers.get("transfer-encoding") {
        if let Err(msg) = validate_transfer_encoding(te) {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(Value::Null, ERR_INVALID_REQUEST, msg, None),
            );
            return false;
        }
    }
    if let Some(cl) = headers.get("content-length") {
        if parse_strict_content_length(cl).is_err() {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "invalid Content-Length header",
                    None,
                ),
            );
            return false;
        }
    }

    // DNS-rebinding & cross-origin browser mitigation on unauthenticated loopback servers.
    if is_loopback && auth_token.is_none() {
        if ctx.allow_write {
            let host_ok = headers
                .get("host")
                .is_some_and(|h| is_loopback_host_port(h));
            if !host_ok {
                write_json_response(
                    &mut writer,
                    403,
                    "Forbidden",
                    None,
                    &JsonRpcResponse::err(
                        Value::Null,
                        ERR_UNAUTHORIZED,
                        "forbidden: loopback Host header required when --allow-write is enabled without --auth-token",
                        None,
                    ),
                );
                return false;
            }
        }
        if let Some(origin) = headers.get("origin") {
            if !is_loopback_origin(origin) {
                write_json_response(
                    &mut writer,
                    403,
                    "Forbidden",
                    None,
                    &JsonRpcResponse::err(
                        Value::Null,
                        ERR_UNAUTHORIZED,
                        "forbidden: non-loopback Origin header rejected on loopback server",
                        None,
                    ),
                );
                return false;
            }
        }
    }

    if method == "GET" && path == "/health" {
        let health = json!({
            "ok": true,
            "server": "arks-mcp",
            "version": env!("CARGO_PKG_VERSION"),
            "read_only": !ctx.allow_write,
            "auth_required": auth_token.is_some()
        });
        write_raw_http_json(&mut writer, 200, "OK", None, &health.to_string());
        return false;
    }

    if path != "/" && path != "/mcp" {
        write_json_response(
            &mut writer,
            404,
            "Not Found",
            None,
            &JsonRpcResponse::err(
                Value::Null,
                ERR_INVALID_REQUEST,
                format!("unknown endpoint `{path}`"),
                None,
            ),
        );
        return false;
    }

    if method != "POST" {
        write_json_response(
            &mut writer,
            405,
            "Method Not Allowed",
            None,
            &JsonRpcResponse::err(
                Value::Null,
                ERR_INVALID_REQUEST,
                "only POST is allowed on MCP endpoint",
                None,
            ),
        );
        return false;
    }

    // Constant-time Bearer token check whenever an auth token is configured.
    if let Some(expected) = auth_token {
        let authorized = headers
            .get("authorization")
            .and_then(|val| extract_bearer_token(val))
            .is_some_and(|provided| constant_time_eq(provided.as_bytes(), expected.as_bytes()));
        if !authorized {
            write_json_response(
                &mut writer,
                401,
                "Unauthorized",
                Some("WWW-Authenticate: Bearer realm=\"arks-mcp\""),
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_UNAUTHORIZED,
                    "unauthorized: valid Bearer token required",
                    None,
                ),
            );
            return false;
        }
    }

    if let Some(ct) = headers.get("content-type") {
        let media = ct.split(';').next().unwrap_or("").trim();
        if !media.is_empty() && !media.eq_ignore_ascii_case("application/json") {
            write_json_response(
                &mut writer,
                415,
                "Unsupported Media Type",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "Content-Type must be application/json",
                    None,
                ),
            );
            return false;
        }
    }

    let body_bytes = match read_http_body(&mut reader, &headers) {
        Ok(b) => b,
        Err(HttpBodyError::TooLarge) => {
            write_json_response(
                &mut writer,
                413,
                "Payload Too Large",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    format!("request body exceeds {MAX_MESSAGE_BYTES} byte limit"),
                    None,
                ),
            );
            return false;
        }
        Err(HttpBodyError::Timeout) => {
            write_json_response(
                &mut writer,
                408,
                "Request Timeout",
                None,
                &JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "HTTP request deadline exceeded",
                    None,
                ),
            );
            return false;
        }
        Err(HttpBodyError::BadRequest(msg)) => {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(Value::Null, ERR_PARSE, msg, None),
            );
            return false;
        }
    };

    let body_str = match String::from_utf8(body_bytes) {
        Ok(s) => s,
        Err(_) => {
            write_json_response(
                &mut writer,
                400,
                "Bad Request",
                None,
                &JsonRpcResponse::err(Value::Null, ERR_PARSE, "invalid UTF-8 request body", None),
            );
            return false;
        }
    };

    match protocol::handle_raw_message(&body_str, ctx) {
        Some(resp) => {
            if resp.error_code() == Some(ERR_PARSE) {
                write_json_response(&mut writer, 400, "Bad Request", None, &resp);
                return false;
            }
            write_json_response(&mut writer, 200, "OK", None, &resp);
        }
        None => {
            let _ = write!(
                writer,
                "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = writer.flush();
        }
    }
    true
}

fn extract_bearer_token(header: &str) -> Option<&str> {
    let trimmed = header.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 7 || !bytes[..6].eq_ignore_ascii_case(b"bearer") {
        return None;
    }
    if bytes[6] != b' ' && bytes[6] != b'\t' {
        return None;
    }
    let tok = trimmed.get(7..)?.trim();
    if tok.is_empty() { None } else { Some(tok) }
}

enum HttpBodyError {
    TooLarge,
    Timeout,
    BadRequest(String),
}

fn read_http_body<R: BufRead>(
    reader: &mut R,
    headers: &HashMap<String, String>,
) -> Result<Vec<u8>, HttpBodyError> {
    if let Some(te) = headers.get("transfer-encoding") {
        if headers.contains_key("content-length") {
            return Err(HttpBodyError::BadRequest(
                "simultaneous Transfer-Encoding and Content-Length headers rejected".into(),
            ));
        }
        validate_transfer_encoding(te).map_err(HttpBodyError::BadRequest)?;
        return read_chunked_body(reader);
    }
    let Some(cl_raw) = headers.get("content-length") else {
        return Err(HttpBodyError::BadRequest(
            "missing Content-Length header".into(),
        ));
    };
    let len = parse_strict_content_length(cl_raw).map_err(HttpBodyError::BadRequest)?;
    if len > MAX_MESSAGE_BYTES {
        return Err(HttpBodyError::TooLarge);
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).map_err(|e| {
        if is_timeout_err(&e) {
            HttpBodyError::Timeout
        } else {
            HttpBodyError::BadRequest(format!("incomplete HTTP body: {e}"))
        }
    })?;
    Ok(body)
}

fn read_chunked_body<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, HttpBodyError> {
    let mut out = Vec::new();
    loop {
        let size_line = match read_bounded_line(reader, MAX_HEADER_LINE_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => {
                return Err(HttpBodyError::BadRequest(
                    "unexpected EOF in chunked body".into(),
                ));
            }
            Err(ReadLineError::TooLong) => {
                return Err(HttpBodyError::BadRequest(
                    "chunk size line exceeds limit".into(),
                ));
            }
            Err(ReadLineError::InvalidUtf8) => {
                return Err(HttpBodyError::BadRequest(
                    "invalid UTF-8 in chunk size line".into(),
                ));
            }
            Err(ReadLineError::Io(e)) if is_timeout_err(&e) => return Err(HttpBodyError::Timeout),
            Err(ReadLineError::Io(e)) => {
                return Err(HttpBodyError::BadRequest(format!(
                    "bad chunk size line: {e}"
                )));
            }
        };
        let Some(line_no_crlf) = size_line.strip_suffix("\r\n") else {
            return Err(HttpBodyError::BadRequest(
                "chunk size line missing CRLF".into(),
            ));
        };
        if line_no_crlf.contains('\r') {
            return Err(HttpBodyError::BadRequest(
                "bare CR in chunk size line".into(),
            ));
        }
        let hex_part = match line_no_crlf.split_once(';') {
            Some((h, _)) => h.trim_end_matches([' ', '\t']),
            None => line_no_crlf,
        };
        if hex_part.is_empty() || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(HttpBodyError::BadRequest("invalid hex chunk size".into()));
        }
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| HttpBodyError::BadRequest("invalid hex chunk size".into()))?;
        if chunk_len == 0 {
            let mut trailer_count = 0usize;
            loop {
                let trailer_line = match read_bounded_line(reader, MAX_HEADER_LINE_BYTES) {
                    Ok(Some(line)) => line,
                    Ok(None) => {
                        return Err(HttpBodyError::BadRequest(
                            "unterminated chunked trailer block".into(),
                        ));
                    }
                    Err(ReadLineError::TooLong) => {
                        return Err(HttpBodyError::BadRequest(
                            "chunk trailer line exceeds limit".into(),
                        ));
                    }
                    Err(ReadLineError::InvalidUtf8) => {
                        return Err(HttpBodyError::BadRequest(
                            "invalid UTF-8 in chunk trailer".into(),
                        ));
                    }
                    Err(ReadLineError::Io(e)) if is_timeout_err(&e) => {
                        return Err(HttpBodyError::Timeout);
                    }
                    Err(ReadLineError::Io(e)) => {
                        return Err(HttpBodyError::BadRequest(format!(
                            "bad chunk trailer line: {e}"
                        )));
                    }
                };
                if trailer_line == "\r\n" {
                    break;
                }
                let Some(trimmed) = trailer_line.strip_suffix("\r\n") else {
                    return Err(HttpBodyError::BadRequest(
                        "chunk trailer line missing CRLF".into(),
                    ));
                };
                if trimmed.contains('\r') {
                    return Err(HttpBodyError::BadRequest(
                        "bare CR in chunk trailer line".into(),
                    ));
                }
                let Some((tk, _)) = trimmed.split_once(':') else {
                    return Err(HttpBodyError::BadRequest(
                        "malformed chunk trailer header".into(),
                    ));
                };
                if tk.is_empty() || !tk.bytes().all(is_http_tchar) {
                    return Err(HttpBodyError::BadRequest(
                        "invalid chunk trailer header name".into(),
                    ));
                }
                trailer_count += 1;
                if trailer_count > MAX_HEADER_COUNT {
                    return Err(HttpBodyError::BadRequest(
                        "too many chunk trailer headers".into(),
                    ));
                }
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_MESSAGE_BYTES {
            return Err(HttpBodyError::TooLarge);
        }
        let mut chunk = vec![0u8; chunk_len];
        reader.read_exact(&mut chunk).map_err(|e| {
            if is_timeout_err(&e) {
                HttpBodyError::Timeout
            } else {
                HttpBodyError::BadRequest(format!("incomplete chunk payload: {e}"))
            }
        })?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).map_err(|e| {
            if is_timeout_err(&e) {
                HttpBodyError::Timeout
            } else {
                HttpBodyError::BadRequest(format!("missing CRLF after chunk payload: {e}"))
            }
        })?;
        if crlf != *b"\r\n" {
            return Err(HttpBodyError::BadRequest(
                "chunk payload not terminated by CRLF".into(),
            ));
        }
    }
    Ok(out)
}

fn write_json_response<W: Write>(
    writer: &mut W,
    status: u16,
    reason: &str,
    extra_header: Option<&str>,
    resp: &JsonRpcResponse,
) {
    let body = serde_json::to_string(resp).unwrap_or_else(|_| {
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization error\"}}".to_string()
    });
    write_raw_http_json(writer, status, reason, extra_header, &body);
}

fn write_raw_http_json<W: Write>(
    writer: &mut W,
    status: u16,
    reason: &str,
    extra_header: Option<&str>,
    body: &str,
) {
    let extra = match extra_header {
        Some(h) => format!("{h}\r\n"),
        None => String::new(),
    };
    let _ = write!(
        writer,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = writer.flush();
}
