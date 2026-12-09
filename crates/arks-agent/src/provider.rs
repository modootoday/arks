//! Provider registry, configuration management, diagnostics, and in-process mocks.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::client::{
    ChatMessage, ChatRequest, ProviderKind, classify_provider_err, failure_reason, http_get_models,
    send_chat, tcp_probe,
};

/// Metadata describing a built-in LLM provider preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderPreset {
    pub id: &'static str,
    pub kind: ProviderKind,
    pub base_url: &'static str,
    pub default_model: &'static str,
    pub api_key_envs: &'static [&'static str],
    pub notes: &'static str,
}

/// Registered provider presets supported by `arks agent`.
pub const PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        id: "openai-compat",
        kind: ProviderKind::OpenAiCompat,
        base_url: "http://127.0.0.1:11434/v1",
        default_model: "llama3.2",
        api_key_envs: &["OPENAI_API_KEY"],
        notes: "OpenAI Chat Completions wire protocol (override --base-url)",
    },
    ProviderPreset {
        id: "ollama",
        kind: ProviderKind::OpenAiCompat,
        base_url: "http://127.0.0.1:11434/v1",
        default_model: "llama3.2",
        api_key_envs: &["OPENAI_API_KEY"],
        notes: "OpenAI-compat preset; local Ollama default",
    },
    ProviderPreset {
        id: "openai",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://api.openai.com/v1",
        default_model: "",
        api_key_envs: &["OPENAI_API_KEY"],
        notes: "OpenAI Chat Completions API (ARKS_AGENT_API_KEY / OPENAI_API_KEY; set --model or ARKS_AGENT_MODEL)",
    },
    ProviderPreset {
        id: "claude",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com",
        default_model: "",
        api_key_envs: &["ANTHROPIC_API_KEY"],
        notes: "Anthropic Messages API /v1/messages (ANTHROPIC_API_KEY; set --model or ARKS_AGENT_MODEL)",
    },
    ProviderPreset {
        id: "anthropic",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com",
        default_model: "",
        api_key_envs: &["ANTHROPIC_API_KEY"],
        notes: "alias of claude; Anthropic Messages API /v1/messages (set --model or ARKS_AGENT_MODEL)",
    },
    ProviderPreset {
        id: "grok",
        kind: ProviderKind::Xai,
        base_url: "https://api.x.ai/v1",
        default_model: "",
        api_key_envs: &["XAI_API_KEY"],
        notes: "xAI Chat Completions API /v1/chat/completions (XAI_API_KEY; set --model or ARKS_AGENT_MODEL)",
    },
    ProviderPreset {
        id: "xai",
        kind: ProviderKind::Xai,
        base_url: "https://api.x.ai/v1",
        default_model: "",
        api_key_envs: &["XAI_API_KEY"],
        notes: "alias of grok; xAI Chat Completions API (set --model or ARKS_AGENT_MODEL)",
    },
    ProviderPreset {
        id: "gemini",
        kind: ProviderKind::Gemini,
        base_url: "https://generativelanguage.googleapis.com",
        default_model: "",
        api_key_envs: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        notes: "Google Gemini generateContent API (GEMINI_API_KEY / GOOGLE_API_KEY; set --model or ARKS_AGENT_MODEL)",
    },
    ProviderPreset {
        id: "google",
        kind: ProviderKind::Gemini,
        base_url: "https://generativelanguage.googleapis.com",
        default_model: "",
        api_key_envs: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        notes: "alias of gemini; Google Gemini generateContent API (set --model or ARKS_AGENT_MODEL)",
    },
];

/// Look up a built-in provider preset by identifier.
pub fn resolve_provider(id: &str) -> Option<ProviderPreset> {
    PRESETS.iter().copied().find(|p| p.id == id)
}

/// Resolve the wire protocol family for a provider id (defaults to OpenAI-compatible).
pub fn resolve_provider_kind(id: &str) -> ProviderKind {
    resolve_provider(id)
        .map(|p| p.kind)
        .unwrap_or(ProviderKind::OpenAiCompat)
}

/// Default model name for a provider id.
pub fn default_model_for(id: &str) -> &'static str {
    resolve_provider(id)
        .map(|p| p.default_model)
        .unwrap_or("llama3.2")
}

/// Read a non-empty environment variable value.
pub(crate) fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Path to the user's `arks agent` configuration file.
pub(crate) fn config_path() -> PathBuf {
    if let Some(p) = non_empty_env("ARKS_AGENT_CONFIG") {
        return PathBuf::from(p);
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("arks").join("agent.conf")
}

/// Load key=value configuration pairs from `agent.conf`.
pub(crate) fn load_config_map() -> Result<BTreeMap<String, String>, String> {
    let path = config_path();
    let mut map = BTreeMap::new();
    if !path.is_file() {
        return Ok(map);
    }
    let raw = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        map.insert(k.trim().to_string(), v.trim().to_string());
    }
    Ok(map)
}

fn save_config_map(map: &BTreeMap<String, String>) -> Result<(), String> {
    for (k, v) in map {
        if k.contains(['\r', '\n', '=']) || v.contains(['\r', '\n']) {
            return Err(format!("invalid newline or '=' in config entry `{k}`"));
        }
    }
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut out = String::from("# arks agent config (never commit secrets)\n");
    for (k, v) in map {
        out.push_str(k);
        out.push('=');
        out.push_str(v);
        out.push('\n');
    }
    fs::write(&path, out).map_err(|e| e.to_string())
}

/// Return true if the saved config applies to provider `id` (same provider id or unset).
pub(crate) fn config_matches_provider(map: &BTreeMap<String, String>, id: &str) -> bool {
    match map.get("provider").map(String::as_str) {
        None | Some("") => true,
        Some(cfg_id) => cfg_id == id,
    }
}

/// Return the saved model from `agent.conf` only when it belongs to provider `id`.
pub(crate) fn config_model_for(map: &BTreeMap<String, String>, id: &str) -> Option<String> {
    if !config_matches_provider(map, id) {
        return None;
    }
    map.get("model").filter(|m| !m.trim().is_empty()).cloned()
}

/// Resolve the active model from `--model`, `ARKS_AGENT_MODEL`, `agent.conf`, or a preset default.
///
/// Fails closed when no explicit model is configured for cloud providers (whose `default_model`
/// is intentionally unset so stale hardcoded identifiers are never sent silently).
pub(crate) fn resolve_model_for(
    args: &[String],
    map: &BTreeMap<String, String>,
    id: &str,
    allow_mock_fallback: bool,
) -> Result<String, String> {
    if let Some(m) = flag_value(args, &["--model"]).filter(|s| !s.trim().is_empty()) {
        return Ok(m.to_string());
    }
    if let Some(m) = non_empty_env("ARKS_AGENT_MODEL") {
        return Ok(m);
    }
    if let Some(m) = config_model_for(map, id) {
        return Ok(m);
    }
    if allow_mock_fallback {
        return Ok("arks-fixture".to_string());
    }
    let preset_default = default_model_for(id);
    if !preset_default.is_empty() {
        return Ok(preset_default.to_string());
    }
    Err(format!(
        "no model configured for provider `{id}`; pass `--model <id>`, set `ARKS_AGENT_MODEL`, or configure `arks agent provider set {id} --model <id>`"
    ))
}

/// Read a single-value flag (`--flag VAL` or `--flag=VAL`).
pub(crate) fn flag_value<'a>(args: &'a [String], names: &[&str]) -> Option<&'a str> {
    let mut i = 0;
    while i < args.len() {
        for n in names {
            if args[i] == *n {
                return args.get(i + 1).map(String::as_str);
            }
            let prefix = format!("{n}=");
            if let Some(v) = args[i].strip_prefix(&prefix) {
                return Some(v);
            }
        }
        i += 1;
    }
    None
}

/// Determine the active provider base URL from explicit flag, env, matching config, or preset default.
///
/// Crucially, `agent.conf`'s `base_url` is ONLY inherited when `agent.conf`'s `provider` matches `id`
/// (or is unset), preventing cross-provider endpoint/credential bleed.
pub(crate) fn effective_base_url(id: &str, override_url: Option<&str>) -> String {
    if let Some(u) = override_url {
        return u.to_string();
    }
    if let Some(u) = non_empty_env("ARKS_AGENT_BASE_URL") {
        return u;
    }
    if let Ok(map) = load_config_map()
        && config_matches_provider(&map, id)
        && let Some(u) = map.get("base_url")
        && !u.is_empty()
    {
        return u.clone();
    }
    resolve_provider(id)
        .map(|p| p.base_url.to_string())
        .unwrap_or_else(|| "http://127.0.0.1:11434/v1".into())
}

/// Resolve the active API key for provider `id`.
///
/// Precedence:
/// 1. `ARKS_AGENT_API_KEY`
/// 2. `ARKS_AGENT_API_KEY_ENV` (operator explicit env-var override)
/// 3. `agent.conf[api_key_env]` (only when config provider matches `id` or is unset)
/// 4. Provider preset default environment variables (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, etc.)
pub(crate) fn resolve_api_key_for(id: &str) -> Option<String> {
    if let Some(k) = non_empty_env("ARKS_AGENT_API_KEY") {
        return Some(k);
    }
    if let Some(var) = non_empty_env("ARKS_AGENT_API_KEY_ENV")
        && let Some(k) = non_empty_env(&var)
    {
        return Some(k);
    }
    if let Ok(map) = load_config_map()
        && config_matches_provider(&map, id)
        && let Some(var) = map.get("api_key_env")
        && let Some(k) = non_empty_env(var)
    {
        return Some(k);
    }
    if let Some(preset) = resolve_provider(id) {
        for var in preset.api_key_envs {
            if let Some(k) = non_empty_env(var) {
                return Some(k);
            }
        }
    } else if let Some(k) = non_empty_env("OPENAI_API_KEY") {
        return Some(k);
    }
    None
}

/// Redacted indicator of whether an API key is configured for `id`.
pub(crate) fn redact_key_present_for(id: &str) -> &'static str {
    if resolve_api_key_for(id).is_some() {
        "***"
    } else {
        "none"
    }
}

/// Ephemeral in-process mock server speaking OpenAI-compat, Anthropic, Gemini, and xAI JSON wire formats.
pub(crate) fn spawn_in_process_mock()
-> Result<(SocketAddr, Arc<AtomicBool>, thread::JoinHandle<()>), String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let _ = listener.set_nonblocking(true);
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let handle = thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    loop {
                        match stream.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let head = String::from_utf8_lossy(&buf[..i]);
                                    let cl = head.lines().find_map(|l| {
                                        l.split_once(':').and_then(|(k, v)| {
                                            if k.trim().eq_ignore_ascii_case("content-length") {
                                                v.trim().parse::<usize>().ok()
                                            } else {
                                                None
                                            }
                                        })
                                    });
                                    if let Some(need) = cl {
                                        if buf.len().saturating_sub(i + 4) >= need {
                                            break;
                                        }
                                    } else {
                                        break;
                                    }
                                }
                                if buf.len() > 256 * 1024 {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let req = String::from_utf8_lossy(&buf);
                    let start = req.lines().next().unwrap_or("");
                    let path = start.split_whitespace().nth(1).unwrap_or("/");
                    let (status, body) = if path.contains(":generateContent") {
                        (
                            200,
                            serde_json::json!({
                                "candidates": [{
                                    "content": {
                                        "role": "model",
                                        "parts": [{ "text": "arks agent gemini mock: LGTM" }]
                                    }
                                }]
                            })
                            .to_string(),
                        )
                    } else if path.contains("/messages") {
                        (
                            200,
                            serde_json::json!({
                                "id": "msg-arks-mock",
                                "type": "message",
                                "role": "assistant",
                                "content": [{ "type": "text", "text": "arks agent anthropic mock: LGTM" }]
                            })
                            .to_string(),
                        )
                    } else if path.contains("/models") {
                        (
                            200,
                            serde_json::json!({
                                "object": "list",
                                "data": [{ "id": "arks-mock", "object": "model" }],
                                "models": [{ "name": "models/arks-mock" }]
                            })
                            .to_string(),
                        )
                    } else if path.contains("/chat/completions") {
                        (
                            200,
                            serde_json::json!({
                                "id": "chatcmpl-arks-mock",
                                "object": "chat.completion",
                                "choices": [{
                                    "index": 0,
                                    "message": {
                                        "role": "assistant",
                                        "content": "arks agent openai-compat mock: LGTM"
                                    },
                                    "finish_reason": "stop"
                                }]
                            })
                            .to_string(),
                        )
                    } else {
                        (
                            404,
                            serde_json::json!({ "error": "arks mock: unknown path" }).to_string(),
                        )
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Arks-Agent-Mock: in-process\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    thread::sleep(Duration::from_millis(20));
    Ok((addr, stop, handle))
}

/// CLI handler for `arks agent provider`.
pub(crate) fn cmd_provider(args: &[String]) -> ExitCode {
    let sub = args.first().map(String::as_str).unwrap_or("");
    match sub {
        "" | "-h" | "--help" | "help" => {
            eprintln!(
                "arks agent provider — list|show <id>|test <id>|set <id>|smoke [<id>|--mock] \
                 [--base-url ...] [--api-key-env VAR] [--model NAME]\n  \
                 smoke: send one test chat request against an http:// or https:// provider endpoint or --mock"
            );
            ExitCode::SUCCESS
        }
        "list" => {
            for p in PRESETS {
                println!("{}\t{}\t{}", p.id, p.base_url, p.notes);
            }
            ExitCode::SUCCESS
        }
        "show" => {
            let id = args.get(1).map(String::as_str).unwrap_or("");
            if id.is_empty() {
                eprintln!("arks agent provider show: needs <id>");
                return ExitCode::from(2);
            }
            let Some(p) = resolve_provider(id) else {
                eprintln!("arks agent provider show: unknown id `{id}`");
                return ExitCode::from(2);
            };
            let base = effective_base_url(id, None);
            println!("id={}", p.id);
            println!("base_url={base}");
            println!(
                "default_model={}",
                if p.default_model.is_empty() {
                    "(none; set --model or ARKS_AGENT_MODEL)"
                } else {
                    p.default_model
                }
            );
            println!("notes={}", p.notes);
            let key_env = non_empty_env("ARKS_AGENT_API_KEY_ENV").or_else(|| {
                load_config_map().ok().and_then(|m| {
                    if config_matches_provider(&m, id) {
                        m.get("api_key_env").cloned()
                    } else {
                        None
                    }
                })
            });
            if let Some(v) = key_env {
                println!("api_key_env={v}");
            }
            println!("api_key={}", redact_key_present_for(id));
            ExitCode::SUCCESS
        }
        "test" => {
            let id = args.get(1).map(String::as_str).unwrap_or("");
            if id.is_empty() {
                eprintln!("arks agent provider test: needs <id>");
                return ExitCode::from(2);
            }
            let Some(preset) = resolve_provider(id) else {
                eprintln!("arks agent provider test: unknown id `{id}`");
                return ExitCode::from(2);
            };
            let base = effective_base_url(id, flag_value(args, &["--base-url"]));
            println!("provider={id}");
            println!("base_url={base}");
            match tcp_probe(&base) {
                Ok(()) => println!("tcp=ok"),
                Err(e) => {
                    println!("tcp=fail");
                    println!("error_class={}", classify_provider_err(&e));
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            }
            let api_key = resolve_api_key_for(id);
            match http_get_models(preset.kind, &base, api_key.as_deref()) {
                Ok((code, body)) => {
                    println!("models_http={code}");
                    if !body.is_empty() {
                        println!("{body}");
                    }
                    if code == 0 || code >= 400 {
                        eprintln!(
                            "note: provider probe returned non-success HTTP ({})",
                            classify_provider_err(&format!("http {code}"))
                        );
                        ExitCode::from(1)
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    println!("models_http=skipped");
                    println!("error_class={}", classify_provider_err(&e));
                    eprintln!("{e}");
                    ExitCode::SUCCESS
                }
            }
        }
        "set" => {
            let id = args.get(1).map(String::as_str).unwrap_or("");
            if id.is_empty() || resolve_provider(id).is_none() {
                eprintln!("arks agent provider set: needs known <id>");
                return ExitCode::from(2);
            }
            let mut map = match load_config_map() {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("arks agent provider set: {e}");
                    return ExitCode::from(1);
                }
            };
            map.insert("provider".into(), id.into());
            if let Some(u) = flag_value(args, &["--base-url"]) {
                map.insert("base_url".into(), u.into());
            } else if let Some(p) = resolve_provider(id) {
                map.insert("base_url".into(), p.base_url.into());
            }
            if let Some(v) = flag_value(args, &["--api-key-env"]) {
                map.insert("api_key_env".into(), v.into());
            }
            if let Some(m) = flag_value(args, &["--model"]) {
                map.insert("model".into(), m.into());
            }
            if let Err(e) = save_config_map(&map) {
                eprintln!("arks agent provider set: {e}");
                return ExitCode::from(1);
            }
            eprintln!(
                "arks agent provider set: provider={id} -> {}",
                config_path().display()
            );
            ExitCode::SUCCESS
        }
        "smoke" => cmd_provider_smoke(args),
        other => {
            eprintln!("arks agent provider: unknown `{other}` (list|show|test|set|smoke)");
            ExitCode::from(2)
        }
    }
}

fn cmd_provider_smoke(args: &[String]) -> ExitCode {
    let want_mock = args.iter().any(|a| a == "--mock");
    let mut positional_id: Option<&str> = None;
    let mut idx = 1usize;
    while idx < args.len() {
        let a = args[idx].as_str();
        if matches!(a, "--base-url" | "--model" | "--api-key-env") {
            idx += 2;
            continue;
        }
        if a.starts_with('-') {
            idx += 1;
            continue;
        }
        positional_id = Some(a);
        break;
    }
    let id = positional_id.unwrap_or(if want_mock { "openai-compat" } else { "ollama" });
    let Some(preset) = resolve_provider(id) else {
        eprintln!(
            "arks agent provider smoke: unknown provider `{id}` \
             (supported: ollama|openai-compat|openai|claude|anthropic|gemini|google|grok|xai)"
        );
        return ExitCode::from(2);
    };
    let map = load_config_map().unwrap_or_default();
    let model = match resolve_model_for(args, &map, id, want_mock) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("arks agent provider smoke: {e}");
            return ExitCode::from(2);
        }
    };

    let mut mock_stop: Option<Arc<AtomicBool>> = None;
    let mut mock_handle: Option<thread::JoinHandle<()>> = None;
    let base = if want_mock {
        match spawn_in_process_mock() {
            Ok((addr, stop, handle)) => {
                mock_stop = Some(stop);
                mock_handle = Some(handle);
                println!("openai_compat_mock=in_process");
                match preset.kind {
                    ProviderKind::OpenAiCompat | ProviderKind::Xai => format!("http://{addr}/v1"),
                    ProviderKind::Anthropic | ProviderKind::Gemini => format!("http://{addr}"),
                }
            }
            Err(e) => {
                eprintln!("arks agent provider smoke --mock: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        effective_base_url(id, flag_value(args, &["--base-url"]))
    };

    println!("provider_smoke=chat");
    println!("provider={id}");
    println!("base_url={base}");
    println!("model={model}");
    println!("spawns_ollama_cli=never");
    match tcp_probe(&base) {
        Ok(()) => println!("tcp=ok"),
        Err(e) => {
            println!("tcp=fail");
            println!("smoke_result=fail");
            println!("reason=provider not reachable ({e})");
            println!("error_class={}", classify_provider_err(&e));
            eprintln!("note: provider unreachable; start it or use --mock");
            stop_mock(mock_stop, mock_handle);
            return ExitCode::from(1);
        }
    }
    let api_key = resolve_api_key_for(id);
    match http_get_models(preset.kind, &base, api_key.as_deref()) {
        Ok((code, body)) => {
            println!("models_http={code}");
            if !body.is_empty() {
                let preview: String = body.chars().take(160).collect();
                println!("models_preview={preview}");
            }
        }
        Err(e) => {
            println!("models_http=fail");
            println!("error_class={}", classify_provider_err(&e));
            eprintln!("{e}");
        }
    }

    let req = ChatRequest {
        provider: preset.kind,
        base_url: base,
        model,
        messages: vec![ChatMessage::user("arks agent provider smoke ping")],
        api_key,
        max_tokens: None,
    };
    let code = match send_chat(&req) {
        Ok(resp) => {
            println!("chat_http={}", resp.status);
            let preview: String = resp.raw_body.chars().take(200).collect();
            if !preview.is_empty() {
                println!("chat_preview={preview}");
            }
            if (200..300).contains(&resp.status) {
                println!("smoke_result=ok");
                ExitCode::SUCCESS
            } else {
                println!("smoke_result=fail");
                println!("reason=chat HTTP {}", resp.status);
                ExitCode::from(1)
            }
        }
        Err(e) => {
            println!("chat_http=fail");
            println!("smoke_result=fail");
            println!("reason={}", failure_reason(&e));
            println!("error={e}");
            println!("error_class={}", classify_provider_err(&e));
            ExitCode::from(1)
        }
    };
    stop_mock(mock_stop, mock_handle);
    code
}

pub(crate) fn stop_mock(stop: Option<Arc<AtomicBool>>, handle: Option<thread::JoinHandle<()>>) {
    if let Some(s) = stop {
        s.store(true, Ordering::SeqCst);
    }
    if let Some(h) = handle {
        let _ = h.join();
    }
}

fn is_secret_config_key(k: &str) -> bool {
    let lower = k.to_ascii_lowercase();
    if lower == "api_key_env" {
        return false;
    }
    lower.contains("key") || lower.contains("token") || lower.contains("secret")
}

/// CLI handler for `arks agent config`.
pub(crate) fn cmd_config(args: &[String]) -> ExitCode {
    let sub = args.first().map(String::as_str).unwrap_or("show");
    match sub {
        "-h" | "--help" | "help" => {
            eprintln!("arks agent config — show|path");
            ExitCode::SUCCESS
        }
        "path" => {
            println!("{}", config_path().display());
            ExitCode::SUCCESS
        }
        "show" | "" => {
            let path = config_path();
            println!("path={}", path.display());
            match load_config_map() {
                Ok(map) if map.is_empty() => {
                    let id =
                        non_empty_env("ARKS_AGENT_PROVIDER").unwrap_or_else(|| "ollama".into());
                    println!("provider={id}");
                    println!("base_url={}", effective_base_url(&id, None));
                    println!("api_key={}", redact_key_present_for(&id));
                }
                Ok(map) => {
                    let id = map
                        .get("provider")
                        .filter(|s| !s.trim().is_empty())
                        .cloned()
                        .unwrap_or_else(|| "ollama".into());
                    for (k, v) in map {
                        if is_secret_config_key(&k) {
                            println!("{k}=***");
                        } else {
                            println!("{k}={v}");
                        }
                    }
                    println!("api_key={}", redact_key_present_for(&id));
                }
                Err(e) => {
                    eprintln!("arks agent config show: {e}");
                    return ExitCode::from(1);
                }
            }
            eprintln!("note: secrets redacted");
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("arks agent config: unknown `{other}` (show|path)");
            ExitCode::from(2)
        }
    }
}

/// CLI handler for `arks agent doctor`.
pub(crate) fn cmd_doctor(_args: &[String]) -> ExitCode {
    let map = load_config_map().unwrap_or_default();
    let id = non_empty_env("ARKS_AGENT_PROVIDER")
        .or_else(|| {
            map.get("provider")
                .filter(|s| !s.trim().is_empty())
                .cloned()
        })
        .unwrap_or_else(|| "ollama".into());
    let base = effective_base_url(&id, None);
    println!("config={}", config_path().display());
    println!("provider={id}");
    println!("base_url={base}");
    println!("api_key={}", redact_key_present_for(&id));
    match tcp_probe(&base) {
        Ok(()) => {
            println!("tcp=ok");
            println!("doctor=ok");
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("tcp=fail");
            eprintln!("{e}");
            eprintln!("doctor=fail (start local provider or fix base_url)");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_presets_do_not_hardcode_default_models_and_fail_closed() {
        for cloud_id in [
            "openai",
            "claude",
            "anthropic",
            "grok",
            "xai",
            "gemini",
            "google",
        ] {
            assert!(
                default_model_for(cloud_id).is_empty(),
                "{cloud_id} must not hardcode a stale default_model"
            );
            let map = BTreeMap::new();
            let err = resolve_model_for(&[], &map, cloud_id, false).unwrap_err();
            assert!(
                err.contains("--model") && err.contains("ARKS_AGENT_MODEL"),
                "missing model error for {cloud_id}: {err}"
            );
            let mut configured = BTreeMap::new();
            configured.insert("provider".to_string(), cloud_id.to_string());
            configured.insert("model".to_string(), "custom-model-v1".to_string());
            assert_eq!(
                resolve_model_for(&[], &configured, cloud_id, false).unwrap(),
                "custom-model-v1"
            );
            assert_eq!(
                resolve_model_for(&[], &map, cloud_id, true).unwrap(),
                "arks-fixture"
            );
        }
        assert_eq!(default_model_for("ollama"), "llama3.2");
        assert_eq!(default_model_for("openai-compat"), "llama3.2");
    }
}
