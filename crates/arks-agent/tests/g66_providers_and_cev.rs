//! Wave 5A (`G66`) loopback E2E tests for all 4 LLM wire protocols
//! (OpenAI/OpenAI-compat, Anthropic, Google Gemini, xAI) and full-Hangul pure
//! `serde` CEV schema evaluation.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use arks_agent::{
    ANTHROPIC_VERSION, CEV_SCHEMA_VERSION, CevClaim, CevInput, CevReport, CevSeverity, CevVerdict,
    ChatMessage, ChatRequest, ProviderKind, contains_hangul, encode_chat_request_body,
    evaluate_cev, evaluate_cev_text, extract_assistant_text, find_hangul_spans, inspect_path,
    is_hangul_char, send_chat,
};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

fn spawn_recording_server(
    expected_requests: usize,
    responder: impl Fn(&CapturedRequest) -> (u16, String, Vec<(&'static str, &'static str)>)
    + Send
    + Sync
    + 'static,
) -> (
    SocketAddr,
    Arc<Mutex<Vec<CapturedRequest>>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured);
    let responder = Arc::new(responder);

    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            let head_end = loop {
                match stream.read(&mut tmp) {
                    Ok(0) | Err(_) => break None,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break Some(i + 4);
                        }
                    }
                }
            };
            let Some(head_end) = head_end else {
                continue;
            };
            let head_str = String::from_utf8_lossy(&buf[..head_end]).into_owned();
            let mut lines = head_str.split("\r\n");
            let req_line = lines.next().unwrap_or("");
            let mut parts = req_line.split_whitespace();
            let method = parts.next().unwrap_or("GET").to_string();
            let path = parts.next().unwrap_or("/").to_string();
            let mut headers = BTreeMap::new();
            let mut content_length = 0usize;
            for line in lines {
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim().to_string();
                    if key == "content-length" {
                        content_length = val.parse().unwrap_or(0);
                    }
                    headers.insert(key, val);
                }
            }
            while buf.len() < head_end + content_length {
                match stream.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            }
            let body =
                String::from_utf8_lossy(&buf[head_end..(head_end + content_length).min(buf.len())])
                    .into_owned();
            let req = CapturedRequest {
                method,
                path,
                headers,
                body,
            };
            let (status, resp_body, extra_hdrs) = responder(&req);
            captured_bg.lock().expect("lock").push(req);

            let mut raw = format!("HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\n");
            let mut is_chunked = false;
            for (k, v) in extra_hdrs {
                if k.eq_ignore_ascii_case("transfer-encoding")
                    && v.to_ascii_lowercase().contains("chunked")
                {
                    is_chunked = true;
                }
                raw.push_str(&format!("{k}: {v}\r\n"));
            }
            if is_chunked {
                raw.push_str("Connection: close\r\n\r\n");
                let _ = stream.write_all(raw.as_bytes());
                let chunk = format!("{:x}\r\n{}\r\n0\r\n\r\n", resp_body.len(), resp_body);
                let _ = stream.write_all(chunk.as_bytes());
            } else {
                raw.push_str(&format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                ));
                let _ = stream.write_all(raw.as_bytes());
            }
            let _ = stream.flush();
        }
    });

    (addr, captured, handle)
}

#[test]
fn openai_compat_wire_protocol_roundtrip_and_chunked_decode() {
    let (addr, seen, handle) = spawn_recording_server(1, |_| {
        let body = json!({
            "id": "chatcmpl-test-1",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "OpenAI response with \"quotes\" and\nnewlines"
                }
            }]
        })
        .to_string();
        (200, body, vec![("Transfer-Encoding", "chunked")])
    });

    let req = ChatRequest {
        provider: ProviderKind::OpenAiCompat,
        base_url: format!("http://{addr}/v1"),
        model: "gpt-4o-mini".into(),
        messages: vec![
            ChatMessage::system("Be concise."),
            ChatMessage::user("Review: fn main() { println!(\"hi\"); }"),
        ],
        api_key: Some("sk-openai-test-token".into()),
        max_tokens: None,
    };
    let resp = send_chat(&req).expect("openai send_chat");
    handle.join().expect("server join");

    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.assistant_text.as_deref(),
        Some("OpenAI response with \"quotes\" and\nnewlines")
    );

    let captured = seen.lock().expect("lock");
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method, "POST");
    assert_eq!(captured[0].path, "/v1/chat/completions");
    assert_eq!(
        captured[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-openai-test-token")
    );
    let sent: Value = serde_json::from_str(&captured[0].body).expect("valid json");
    assert_eq!(sent["model"], "gpt-4o-mini");
    assert_eq!(sent["stream"], false);
    assert_eq!(sent["messages"].as_array().expect("messages").len(), 2);
}

#[test]
fn anthropic_messages_wire_protocol_headers_system_and_blocks() {
    let (addr, seen, handle) = spawn_recording_server(1, |_| {
        let body = json!({
            "id": "msg_01test",
            "type": "message",
            "role": "assistant",
            "content": [
                { "type": "text", "text": "Block one" },
                { "type": "text", "text": "Block two" }
            ]
        })
        .to_string();
        (200, body, vec![])
    });

    let req = ChatRequest {
        provider: ProviderKind::Anthropic,
        base_url: format!("http://{addr}"),
        model: "claude-sonnet-4-20250514".into(),
        messages: vec![
            ChatMessage::system("You are a strict reviewer."),
            ChatMessage::user("First question"),
            ChatMessage::assistant("First answer"),
            ChatMessage::user("Follow-up question"),
        ],
        api_key: Some("sk-ant-test-token".into()),
        max_tokens: Some(1024),
    };
    let resp = send_chat(&req).expect("anthropic send_chat");
    handle.join().expect("server join");

    assert_eq!(resp.status, 200);
    assert_eq!(resp.assistant_text.as_deref(), Some("Block one\nBlock two"));

    let captured = seen.lock().expect("lock");
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].path, "/v1/messages");
    assert_eq!(
        captured[0].headers.get("x-api-key").map(String::as_str),
        Some("sk-ant-test-token")
    );
    assert_eq!(
        captured[0]
            .headers
            .get("anthropic-version")
            .map(String::as_str),
        Some(ANTHROPIC_VERSION)
    );
    assert!(!captured[0].headers.contains_key("authorization"));

    let sent: Value = serde_json::from_str(&captured[0].body).expect("valid json");
    assert_eq!(sent["model"], "claude-sonnet-4-20250514");
    assert_eq!(sent["max_tokens"], 1024);
    assert_eq!(sent["system"], "You are a strict reviewer.");
    let msgs = sent["messages"].as_array().expect("messages array");
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[2]["role"], "user");
}

#[test]
fn gemini_generate_content_wire_protocol_headers_and_role_mapping() {
    let (addr, seen, handle) = spawn_recording_server(1, |_| {
        let body = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "text": "Gemini line 1" },
                        { "text": "Gemini line 2" }
                    ]
                }
            }]
        })
        .to_string();
        (200, body, vec![])
    });

    let req = ChatRequest {
        provider: ProviderKind::Gemini,
        base_url: format!("http://{addr}"),
        model: "gemini-2.5-flash".into(),
        messages: vec![
            ChatMessage::system("Enforce clean Rust."),
            ChatMessage::user("Hello"),
            ChatMessage::assistant("Hi there"),
            ChatMessage::user("Check this diff"),
        ],
        api_key: Some("AIza-test-gemini-key".into()),
        max_tokens: None,
    };
    let resp = send_chat(&req).expect("gemini send_chat");
    handle.join().expect("server join");

    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.assistant_text.as_deref(),
        Some("Gemini line 1\nGemini line 2")
    );

    let captured = seen.lock().expect("lock");
    assert_eq!(captured.len(), 1);
    assert_eq!(
        captured[0].path,
        "/v1beta/models/gemini-2.5-flash:generateContent"
    );
    assert_eq!(
        captured[0]
            .headers
            .get("x-goog-api-key")
            .map(String::as_str),
        Some("AIza-test-gemini-key")
    );
    assert!(
        !captured[0].path.contains("AIza"),
        "API key must be sent in header, never leaked in URL path/query"
    );

    let sent: Value = serde_json::from_str(&captured[0].body).expect("valid json");
    assert_eq!(
        sent["systemInstruction"]["parts"][0]["text"],
        "Enforce clean Rust."
    );
    let contents = sent["contents"].as_array().expect("contents");
    assert_eq!(contents.len(), 3);
    assert_eq!(contents[0]["role"], "user");
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(contents[2]["role"], "user");
}

#[test]
fn xai_grok_wire_protocol_roundtrip() {
    let (addr, seen, handle) = spawn_recording_server(1, |_| {
        let body = json!({
            "id": "xai-cmpl-1",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "xAI LGTM" }
            }]
        })
        .to_string();
        (200, body, vec![])
    });

    let req = ChatRequest {
        provider: ProviderKind::Xai,
        base_url: format!("http://{addr}/v1"),
        model: "grok-2-latest".into(),
        messages: vec![ChatMessage::user("Inspect patch")],
        api_key: Some("xai-test-key".into()),
        max_tokens: None,
    };
    let resp = send_chat(&req).expect("xai send_chat");
    handle.join().expect("server join");

    assert_eq!(resp.status, 200);
    assert_eq!(resp.assistant_text.as_deref(), Some("xAI LGTM"));

    let captured = seen.lock().expect("lock");
    assert_eq!(captured[0].path, "/v1/chat/completions");
    assert_eq!(
        captured[0].headers.get("authorization").map(String::as_str),
        Some("Bearer xai-test-key")
    );
    let sent: Value = serde_json::from_str(&captured[0].body).expect("valid json");
    assert_eq!(sent["model"], "grok-2-latest");
}

#[test]
fn gemini_rejects_malformed_model_path_traversal() {
    let req = ChatRequest {
        provider: ProviderKind::Gemini,
        base_url: "http://127.0.0.1:9".into(),
        model: "../evil/path".into(),
        messages: vec![ChatMessage::user("hi")],
        api_key: None,
        max_tokens: None,
    };
    let err = send_chat(&req).expect_err("must reject traversal model id");
    assert!(err.contains("invalid Gemini model"), "{err}");
}

#[test]
fn encode_and_extract_handles_escapes_without_manual_string_hacking() {
    let req = ChatRequest {
        provider: ProviderKind::OpenAiCompat,
        base_url: "http://127.0.0.1:11434/v1".into(),
        model: "test-\"quoted\"-model".into(),
        messages: vec![ChatMessage::user("line1\n\"quoted\"\\slash\t\u{0007}")],
        api_key: None,
        max_tokens: None,
    };
    let encoded = encode_chat_request_body(&req).expect("encode");
    let parsed: Value = serde_json::from_str(&encoded).expect("strict json");
    assert_eq!(parsed["model"], "test-\"quoted\"-model");
    assert_eq!(
        parsed["messages"][0]["content"],
        "line1\n\"quoted\"\\slash\t\u{0007}"
    );
    let extracted = extract_assistant_text(
        ProviderKind::OpenAiCompat,
        r#"{"choices":[{"message":{"content":[{"type":"text","text":"partA"},{"type":"text","text":"partB"}]}}]}"#,
    );
    assert_eq!(extracted.as_deref(), Some("partA\npartB"));
}

#[test]
fn cev_hangul_scanner_covers_all_five_unicode_hangul_blocks() {
    let block_samples: &[(&str, char)] = &[
        ("Hangul Syllables start", '\u{AC00}'),
        ("Hangul Syllables end", '\u{D7A3}'),
        ("Hangul Jamo start", '\u{1100}'),
        ("Hangul Jamo end", '\u{11FF}'),
        ("Hangul Compatibility Jamo start", '\u{3130}'),
        ("Hangul Compatibility Jamo end", '\u{318F}'),
        ("Hangul Jamo Extended-A start", '\u{A960}'),
        ("Hangul Jamo Extended-A end", '\u{A97F}'),
        ("Hangul Jamo Extended-B start", '\u{D7B0}'),
        ("Hangul Jamo Extended-B end", '\u{D7FF}'),
    ];
    for (label, ch) in block_samples {
        assert!(
            is_hangul_char(*ch),
            "{label} U+{:04X} must match",
            *ch as u32
        );
        let text = format!("clean line\nsecond {ch} line\n");
        assert!(contains_hangul(&text), "{label} contains_hangul");
        let spans = find_hangul_spans(&text, 10);
        assert_eq!(spans, vec![(2, 8, *ch)], "{label} span mismatch");

        let input = CevInput::for_path("docs/sample.md");
        let report = evaluate_cev_text("docs/sample.md", &text, &input);
        assert_eq!(report.schema_version, CEV_SCHEMA_VERSION);
        assert_eq!(report.verdict, CevVerdict::Fail, "{label} verdict");
        assert!(
            report
                .annotations
                .iter()
                .any(|a| a.line == 2 && a.column == Some(8) && a.severity == CevSeverity::Error),
            "{label} annotation missing: {:?}",
            report.annotations
        );
    }

    // Non-Hangul ASCII, Latin, Greek, and CJK Unified Ideographs must NOT trigger false positives.
    for ch in [
        'A', 'z', '0', '\u{00E9}', '\u{03B1}', '\u{4E2D}', '\u{3042}',
    ] {
        assert!(
            !is_hangul_char(ch),
            "U+{:04X} must not match Hangul",
            ch as u32
        );
    }
}

#[test]
fn cev_pure_serde_json_contract_roundtrips_without_stdout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file_path = dir.path().join("clean.md");
    std::fs::write(&file_path, "# Clean English Spec\n\nAll gates verified.\n").expect("write");

    let mut input = CevInput::for_path(file_path.display().to_string());
    input.claims.push(CevClaim {
        id: "custom.release_lock".into(),
        statement: "Version stays frozen at 1.3.0".into(),
        category: "governance".into(),
        scope_paths: vec!["Cargo.toml".into()],
    });

    let report = evaluate_cev(&input);
    assert_eq!(report.verdict, CevVerdict::Pass);
    assert!(report.findings.is_empty());
    assert!(report.annotations.is_empty());
    assert!(report.claims.iter().any(|c| c.id == "custom.release_lock"));
    assert!(report.evidence.iter().all(|e| e.verified));

    let json_text = serde_json::to_string_pretty(&report).expect("serialize CevReport");
    let roundtrip: CevReport = serde_json::from_str(&json_text).expect("deserialize CevReport");
    assert_eq!(roundtrip, report);

    // Unverified Claimed + PASS phrasing produces NeedsReview + Warning annotation.
    let dishonest = dir.path().join("dishonest.md");
    std::fs::write(
        &dishonest,
        "This feature is Claimed and PASS without Docker.\n",
    )
    .expect("write");
    let review_report = inspect_path(&dishonest);
    assert_eq!(review_report.verdict, CevVerdict::NeedsReview);
    assert!(
        review_report
            .annotations
            .iter()
            .any(|a| a.rule_id == "cev.evidence_honesty" && a.severity == CevSeverity::Warning)
    );
}

#[test]
fn cli_provider_smoke_mock_passes_across_all_four_provider_families() {
    for id in ["openai-compat", "anthropic", "gemini", "xai"] {
        let args: Vec<String> = ["provider", "smoke", id, "--mock"]
            .into_iter()
            .map(String::from)
            .collect();
        let code = arks_agent::run_from_args(&args);
        assert_eq!(
            code,
            std::process::ExitCode::SUCCESS,
            "provider smoke --mock failed for {id}"
        );
    }
}

#[test]
fn cli_cev_check_json_and_text_modes_work_on_clean_and_hangul_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let clean = dir.path().join("clean.txt");
    std::fs::write(&clean, "English only documentation.\n").expect("write");
    let clean_path = clean.display().to_string();

    assert_eq!(
        arks_agent::run_from_args(&["cev-check".into(), clean_path.clone()]),
        std::process::ExitCode::SUCCESS
    );
    assert_eq!(
        arks_agent::run_from_args(&["cev-check".into(), clean_path, "--json".into()]),
        std::process::ExitCode::SUCCESS
    );

    let hangul_jamo_ext_b = dir.path().join("jamo.txt");
    std::fs::write(&hangul_jamo_ext_b, "bad \u{D7B0} line\n").expect("write");
    let bad_path = hangul_jamo_ext_b.display().to_string();
    assert_eq!(
        arks_agent::run_from_args(&["cev-check".into(), bad_path, "--json".into()]),
        std::process::ExitCode::from(1)
    );
}

#[test]
fn cli_chat_multi_turn_works_across_anthropic_and_gemini() {
    let (addr_ant, seen_ant, h_ant) = spawn_recording_server(2, |req| {
        let parsed: Value = serde_json::from_str(&req.body).expect("json");
        let n = parsed["messages"].as_array().expect("messages").len();
        let body = json!({
            "id": "msg_turn",
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "text", "text": format!("anthropic-reply-{n}") }]
        })
        .to_string();
        (200, body, vec![])
    });
    let code = arks_agent::run_from_args(&[
        "chat".into(),
        "--provider".into(),
        "anthropic".into(),
        "--base-url".into(),
        format!("http://{addr_ant}"),
        "--model".into(),
        "claude-sonnet-4-20250514".into(),
        "--message".into(),
        "turn one".into(),
        "--message".into(),
        "turn two".into(),
    ]);
    h_ant.join().expect("join ant");
    assert_eq!(code, std::process::ExitCode::SUCCESS);
    let ant_reqs = seen_ant.lock().expect("lock");
    assert_eq!(ant_reqs.len(), 2);
    let turn2: Value = serde_json::from_str(&ant_reqs[1].body).expect("turn2 json");
    assert_eq!(turn2["messages"].as_array().expect("msgs").len(), 3);
    assert_eq!(turn2["messages"][1]["content"], "anthropic-reply-1");

    let (addr_gem, seen_gem, h_gem) = spawn_recording_server(2, |req| {
        let parsed: Value = serde_json::from_str(&req.body).expect("json");
        let n = parsed["contents"].as_array().expect("contents").len();
        let body = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": format!("gemini-reply-{n}") }]
                }
            }]
        })
        .to_string();
        (200, body, vec![])
    });
    let code = arks_agent::run_from_args(&[
        "chat".into(),
        "--provider".into(),
        "gemini".into(),
        "--base-url".into(),
        format!("http://{addr_gem}"),
        "--model".into(),
        "gemini-2.5-flash".into(),
        "--message".into(),
        "turn one".into(),
        "--message".into(),
        "turn two".into(),
    ]);
    h_gem.join().expect("join gem");
    assert_eq!(code, std::process::ExitCode::SUCCESS);
    let gem_reqs = seen_gem.lock().expect("lock");
    assert_eq!(gem_reqs.len(), 2);
    let turn2: Value = serde_json::from_str(&gem_reqs[1].body).expect("turn2 json");
    assert_eq!(turn2["contents"].as_array().expect("contents").len(), 3);
    assert_eq!(turn2["contents"][1]["role"], "model");
    assert_eq!(turn2["contents"][1]["parts"][0]["text"], "gemini-reply-1");
}

#[test]
fn rejects_crlf_header_injection_and_gemini_colon_smuggling() {
    let bad_key_req = ChatRequest {
        provider: ProviderKind::OpenAiCompat,
        base_url: "http://127.0.0.1:9/v1".into(),
        model: "gpt-4o-mini".into(),
        messages: vec![ChatMessage::user("hi")],
        api_key: Some("secret\r\nX-Injected: evil".into()),
        max_tokens: None,
    };
    let err = send_chat(&bad_key_req).expect_err("must reject CRLF in API key");
    assert!(err.contains("forbidden control"), "{err}");
    assert!(
        !err.contains("secret"),
        "error message must never echo API key material: {err}"
    );

    let bad_path_req = ChatRequest {
        provider: ProviderKind::OpenAiCompat,
        base_url: "http://127.0.0.1:9/v1 HTTP/1.1\r\nEvil: 1".into(),
        model: "gpt-4o-mini".into(),
        messages: vec![ChatMessage::user("hi")],
        api_key: None,
        max_tokens: None,
    };
    assert!(send_chat(&bad_path_req).is_err());

    for bad_model in [
        "gemini-2.5:batchEmbedContents",
        "gemini%2f..%2fevil",
        "gemini\\evil",
    ] {
        let req = ChatRequest {
            provider: ProviderKind::Gemini,
            base_url: "http://127.0.0.1:9".into(),
            model: bad_model.into(),
            messages: vec![ChatMessage::user("hi")],
            api_key: None,
            max_tokens: None,
        };
        assert!(
            send_chat(&req).is_err(),
            "Gemini model `{bad_model}` must be rejected"
        );
    }
}

#[test]
fn parses_responses_over_32kib_and_skips_100_continue() {
    let big_reply = "A".repeat(48 * 1024);
    let big_clone = big_reply.clone();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let mut req_bytes = Vec::new();
        let mut req_buf = [0u8; 4096];
        let mut head_end = None;
        while head_end.is_none() {
            match stream.read(&mut req_buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    req_bytes.extend_from_slice(&req_buf[..n]);
                    if let Some(i) = req_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        head_end = Some(i + 4);
                    }
                }
            }
        }
        if let Some(he) = head_end {
            let head_str = String::from_utf8_lossy(&req_bytes[..he]);
            let content_len = head_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            while req_bytes.len() < he + content_len {
                match stream.read(&mut req_buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req_bytes.extend_from_slice(&req_buf[..n]),
                }
            }
        }
        let body = json!({
            "choices": [{ "message": { "role": "assistant", "content": big_clone } }]
        })
        .to_string();
        let raw = format!(
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(raw.as_bytes());
        let _ = stream.flush();
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        while matches!(stream.read(&mut req_buf), Ok(n) if n > 0) {}
    });

    let req = ChatRequest {
        provider: ProviderKind::OpenAiCompat,
        base_url: format!("http://{addr}/v1"),
        model: "gpt-4o-mini".into(),
        messages: vec![ChatMessage::user("large output")],
        api_key: None,
        max_tokens: Some(8192),
    };
    let resp = send_chat(&req).expect("send_chat");
    handle.join().expect("join");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.assistant_text.as_deref(), Some(big_reply.as_str()));
}

#[test]
fn gemini_filters_thought_parts_and_serializes_max_tokens() {
    let req = ChatRequest {
        provider: ProviderKind::Gemini,
        base_url: "http://127.0.0.1:9".into(),
        model: "gemini-2.5-flash".into(),
        messages: vec![ChatMessage::user("hello")],
        api_key: None,
        max_tokens: Some(512),
    };
    let encoded: Value =
        serde_json::from_str(&encode_chat_request_body(&req).expect("encode")).expect("json");
    assert_eq!(encoded["generationConfig"]["maxOutputTokens"], 512);

    let raw = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    { "thought": true, "text": "private chain of thought" },
                    { "text": "final public answer" }
                ]
            }
        }]
    })
    .to_string();
    assert_eq!(
        extract_assistant_text(ProviderKind::Gemini, &raw).as_deref(),
        Some("final public answer")
    );
}

#[test]
fn cev_skips_oversized_files_with_claim_and_attributes_claimed_line_accurately() {
    let dir = tempfile::tempdir().expect("tempdir");
    let big_file = dir.path().join("huge.txt");
    std::fs::write(&big_file, "x".repeat(2048)).expect("write");
    let mut input = CevInput::for_path(big_file.display().to_string());
    input.max_file_bytes = 1024;
    let rep = evaluate_cev(&input);
    assert_eq!(rep.verdict, CevVerdict::NeedsReview);
    assert_eq!(rep.bytes_scanned, Some(0));
    assert!(rep.claims.iter().any(|c| c.id == "cev.max_file_bytes"));
    assert!(
        rep.evidence
            .iter()
            .any(|e| e.claim_id == "cev.max_file_bytes")
    );

    let text = "line 1 has password reset info\nline 2 clean\nline 3 is Claimed and PASS\n";
    let rep2 = evaluate_cev_text("doc.md", text, &CevInput::for_path("doc.md"));
    assert_eq!(rep2.verdict, CevVerdict::NeedsReview);
    let ann = rep2
        .annotations
        .iter()
        .find(|a| a.rule_id == "cev.evidence_honesty")
        .expect("honesty annotation");
    assert_eq!(
        ann.line, 3,
        "must point to Claimed+PASS line, not password line"
    );
}

#[test]
fn cev_v1_json_contract_matches_exact_schema_across_success_action_required_and_failure() {
    // 1. Clean English text -> conclusion="success", cev_version="1", verified claims
    let clean_req = json!({
        "target_path": "docs/guide.md",
        "text": "# Guide\n\nClean English documentation.\n",
        "engine": "arks-agent-cev"
    })
    .to_string();
    let clean_out = arks_agent::evaluate_cev_v1_json(&clean_req).expect("clean v1 json");
    let clean_val: Value = serde_json::from_str(&clean_out).expect("parse v1");
    assert_eq!(clean_val["cev_version"], "1");
    assert_eq!(clean_val["conclusion"], "success");
    assert_eq!(clean_val["engine"], "arks-agent-cev");
    assert!(
        clean_val["summary"]
            .as_str()
            .unwrap_or("")
            .contains("passed")
    );
    let claims = clean_val["claims"].as_array().expect("claims array");
    assert!(claims.len() >= 2);
    assert!(claims.iter().all(|c| c["verdict"] == "verified"));
    let rt: arks_agent::CevV1Report = serde_json::from_str(&clean_out).expect("typed roundtrip");
    assert_eq!(rt.cev_version, arks_agent::CEV_V1_VERSION);
    assert_eq!(rt.conclusion, arks_agent::CevV1Conclusion::Success);

    // 2. Unverified Claimed+PASS phrasing -> conclusion="action_required", severity="warning"
    let warn_req = json!({
        "target_path": "docs/notes.md",
        "text": "line 1 ok\nline 2 Claimed and PASS without receipt\n"
    })
    .to_string();
    let warn_out = arks_agent::evaluate_cev_v1_json(&warn_req).expect("warn v1 json");
    let warn_val: Value = serde_json::from_str(&warn_out).expect("parse warn");
    assert_eq!(warn_val["cev_version"], "1");
    assert_eq!(warn_val["conclusion"], "action_required");
    let warn_claim = warn_val["claims"]
        .as_array()
        .expect("claims")
        .iter()
        .find(|c| c["id"] == "cev.evidence_honesty")
        .expect("honesty claim");
    assert_eq!(warn_claim["verdict"], "unverified");
    assert_eq!(warn_claim["severity"], "warning");
    assert_eq!(warn_claim["path"], "docs/notes.md");
    assert_eq!(warn_claim["start_line"], 2);
    assert_eq!(warn_claim["end_line"], 2);

    // 3. Hangul violation -> conclusion="failure", verdict="contradicted", severity="failure"
    let fail_req = json!({
        "target_path": "docs/bad.md",
        "text": "ok\nbad \u{AC00} line\n"
    })
    .to_string();
    let fail_out = arks_agent::evaluate_cev_v1_json(&fail_req).expect("fail v1 json");
    let fail_val: Value = serde_json::from_str(&fail_out).expect("parse fail");
    assert_eq!(fail_val["cev_version"], "1");
    assert_eq!(fail_val["conclusion"], "failure");
    let fail_claim = fail_val["claims"]
        .as_array()
        .expect("claims")
        .iter()
        .find(|c| c["id"] == "cev.english_only")
        .expect("hangul claim");
    assert_eq!(fail_claim["verdict"], "contradicted");
    assert_eq!(fail_claim["severity"], "failure");
    assert_eq!(fail_claim["path"], "docs/bad.md");
    assert_eq!(fail_claim["start_line"], 2);
    assert_eq!(fail_claim["end_line"], 2);
}

#[test]
fn cev_v1_json_rejects_oversized_payload_and_excessive_max_file_bytes() {
    let oversized_json = " ".repeat(arks_agent::MAX_CEV_INPUT_BYTES + 1);
    let err_json = arks_agent::evaluate_cev_v1_json(&oversized_json)
        .expect_err("oversized JSON payload must fail closed");
    assert!(
        err_json.contains("exceeds maximum allowed size"),
        "unexpected error: {err_json}"
    );

    let excessive_limit_req = json!({
        "target_path": "docs/huge.md",
        "text": "clean",
        "max_file_bytes": arks_agent::MAX_CEV_INPUT_BYTES + 1
    })
    .to_string();
    let err_limit = arks_agent::evaluate_cev_v1_json(&excessive_limit_req)
        .expect_err("excessive max_file_bytes must fail closed");
    assert!(
        err_limit.contains("exceeds maximum allowed size"),
        "unexpected error: {err_limit}"
    );

    let mut unbounded = CevInput::for_path("docs/clamped.md");
    unbounded.max_file_bytes = usize::MAX;
    let oversized_raw = "a".repeat(arks_agent::MAX_CEV_INPUT_BYTES + 1);
    let clamped_text = evaluate_cev_text("docs/clamped.md", &oversized_raw, &unbounded);
    assert_eq!(clamped_text.verdict, CevVerdict::NeedsReview);
    assert_eq!(clamped_text.bytes_scanned, Some(0));
    assert!(
        clamped_text
            .claims
            .iter()
            .any(|c| c.id == "cev.max_file_bytes")
    );
    assert!(
        clamped_text.findings[0].contains(&arks_agent::MAX_CEV_INPUT_BYTES.to_string()),
        "expected effective limit in finding: {:?}",
        clamped_text.findings
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let big_file = dir.path().join("clamped.txt");
    std::fs::write(&big_file, vec![b'x'; arks_agent::MAX_CEV_INPUT_BYTES + 1]).expect("write");
    let mut disk_input = CevInput::for_path(big_file.display().to_string());
    disk_input.max_file_bytes = usize::MAX;
    let clamped_disk = evaluate_cev(&disk_input);
    assert_eq!(clamped_disk.verdict, CevVerdict::NeedsReview);
    assert_eq!(clamped_disk.bytes_scanned, Some(0));
    assert!(
        clamped_disk
            .claims
            .iter()
            .any(|c| c.id == "cev.max_file_bytes")
    );
}

#[test]
fn cli_cev_check_rejects_unknown_flags_and_extra_args_and_supports_double_dash() {
    assert_eq!(
        arks_agent::run_from_args(&["cev-check".into(), "--help".into()]),
        std::process::ExitCode::SUCCESS
    );
    assert_eq!(
        arks_agent::run_from_args(&["cev-check".into(), "--bogus".into()]),
        std::process::ExitCode::from(2)
    );
    assert_eq!(
        arks_agent::run_from_args(&["cev-check".into(), "--strict".into()]),
        std::process::ExitCode::from(2)
    );
    assert_eq!(
        arks_agent::run_from_args(&["cev-check".into(), "a".into(), "b".into()]),
        std::process::ExitCode::from(2)
    );
    assert_eq!(
        arks_agent::run_from_args(&["cev-check".into(), "-dash-file.txt".into()]),
        std::process::ExitCode::from(2)
    );
    // With `--`, `-dash-file.txt` is parsed as a positional path (failing path_exists with exit 1,
    // not unknown-flag usage exit 2).
    assert_eq!(
        arks_agent::run_from_args(&["cev-check".into(), "--".into(), "-dash-file.txt".into()]),
        std::process::ExitCode::from(1)
    );
    assert_eq!(
        arks_agent::run_from_args(&[
            "cev-check".into(),
            "--json".into(),
            "--".into(),
            "-dash-file.txt".into()
        ]),
        std::process::ExitCode::from(1)
    );
}
