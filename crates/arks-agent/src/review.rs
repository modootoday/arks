//! Interactive multi-turn chat, diff/file code review, and one-shot runner commands.

use std::fs;
use std::io::Read;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;

use crate::cev::cmd_cev_check;
use crate::client::{
    ChatMessage, ChatRequest, ProviderKind, classify_provider_err, failure_reason, send_chat,
};
use crate::provider::{
    cmd_doctor, config_model_for, default_model_for, effective_base_url, flag_value,
    load_config_map, non_empty_env, resolve_api_key_for, resolve_provider_kind,
    spawn_in_process_mock, stop_mock,
};

fn repeated_flag_values(args: &[String], name: &str) -> Result<Vec<String>, String> {
    let mut values = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        if args[i] == name {
            i += 1;
            values.push(
                args.get(i)
                    .cloned()
                    .ok_or_else(|| format!("{name} needs a value"))?,
            );
        } else if let Some(value) = args[i].strip_prefix(&format!("{name}=")) {
            values.push(value.to_string());
        }
        i += 1;
    }
    Ok(values)
}

fn read_review_input(args: &[String]) -> Result<String, String> {
    if let Some(path) = flag_value(args, &["--file", "-f"]) {
        return fs::read_to_string(path).map_err(|e| e.to_string());
    }
    let mut buf = String::new();
    std::io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.trim().is_empty() {
        return Err("review needs stdin text or --file PATH (never spawns git/gh)".into());
    }
    Ok(buf)
}

/// CLI handler for `arks agent chat`.
pub(crate) fn cmd_chat(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "arks agent chat --message TEXT [--message TEXT ...] [--provider ID] [--base-url URL] [--model MODEL]\n\
             Sends each turn with complete conversation history over native provider HTTP/HTTPS."
        );
        return ExitCode::SUCCESS;
    }
    let messages = match repeated_flag_values(args, "--message") {
        Ok(v) if !v.is_empty() => v,
        Ok(_) => {
            eprintln!("arks agent chat: at least one --message TEXT is required");
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("arks agent chat: {e}");
            return ExitCode::from(2);
        }
    };
    let map = load_config_map().unwrap_or_default();
    let id = flag_value(args, &["--provider"])
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| non_empty_env("ARKS_AGENT_PROVIDER"))
        .or_else(|| {
            map.get("provider")
                .filter(|s| !s.trim().is_empty())
                .cloned()
        })
        .unwrap_or_else(|| "openai-compat".into());
    let kind = resolve_provider_kind(&id);
    let base = effective_base_url(&id, flag_value(args, &["--base-url"]));
    let model = flag_value(args, &["--model"])
        .map(str::to_string)
        .or_else(|| config_model_for(&map, &id))
        .unwrap_or_else(|| {
            if id == "openai-compat" {
                "arks-fixture".to_string()
            } else {
                default_model_for(&id).to_string()
            }
        });
    let api_key = resolve_api_key_for(&id);
    let mut history: Vec<ChatMessage> = Vec::new();
    println!("provider={id}");
    println!("base_url={base}");
    println!("model={model}");
    for (turn, user) in messages.iter().enumerate() {
        history.push(ChatMessage::user(user.clone()));
        let req = ChatRequest {
            provider: kind,
            base_url: base.clone(),
            model: model.clone(),
            messages: history.clone(),
            api_key: api_key.clone(),
            max_tokens: None,
        };
        let resp = match send_chat(&req) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("arks agent chat turn {}: {e}", turn + 1);
                return ExitCode::from(1);
            }
        };
        if !(200..300).contains(&resp.status) {
            eprintln!(
                "arks agent chat turn {}: upstream HTTP {}",
                turn + 1,
                resp.status
            );
            return ExitCode::from(1);
        }
        let Some(assistant) = resp.assistant_text else {
            eprintln!(
                "arks agent chat turn {}: response has no assistant content",
                turn + 1
            );
            return ExitCode::from(1);
        };
        println!("turn_{}_http={}", turn + 1, resp.status);
        println!("assistant_{}={assistant}", turn + 1);
        history.push(ChatMessage::assistant(assistant));
    }
    println!("chat_turns_completed={}", messages.len());
    ExitCode::SUCCESS
}

/// CLI handler for `arks agent review`.
pub(crate) fn cmd_review(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "arks agent review [--file PATH] [--provider ID] [--base-url URL] [--model MODEL] [--smoke] [--mock] — \
             multi-provider LLM code review (stdin or --file; --smoke fixture diagnostic; --mock = in-process server)"
        );
        return ExitCode::SUCCESS;
    }
    let smoke = args.iter().any(|a| a == "--smoke");
    let want_mock = args.iter().any(|a| a == "--mock");
    if want_mock && !smoke {
        eprintln!("arks agent review: --mock requires --smoke");
        return ExitCode::from(2);
    }
    let map = load_config_map().unwrap_or_default();
    let explicit_provider = flag_value(args, &["--provider"]).filter(|s| !s.trim().is_empty());
    let id = explicit_provider
        .map(str::to_string)
        .or_else(|| non_empty_env("ARKS_AGENT_PROVIDER"))
        .or_else(|| {
            map.get("provider")
                .filter(|s| !s.trim().is_empty())
                .cloned()
        })
        .unwrap_or_else(|| "ollama".into());
    let kind = resolve_provider_kind(&id);
    let model = flag_value(args, &["--model"])
        .map(str::to_string)
        .or_else(|| config_model_for(&map, &id))
        .unwrap_or_else(|| default_model_for(&id).to_string());

    let mut mock_stop: Option<Arc<AtomicBool>> = None;
    let mut mock_handle: Option<thread::JoinHandle<()>> = None;
    let base = if want_mock {
        match spawn_in_process_mock() {
            Ok((addr, stop, handle)) => {
                mock_stop = Some(stop);
                mock_handle = Some(handle);
                println!("openai_compat_mock=in_process");
                let url = match kind {
                    ProviderKind::OpenAiCompat | ProviderKind::Xai => format!("http://{addr}/v1"),
                    ProviderKind::Anthropic | ProviderKind::Gemini => format!("http://{addr}"),
                };
                println!("mock_listen={url}");
                url
            }
            Err(e) => {
                eprintln!("arks agent review --smoke --mock: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        effective_base_url(&id, flag_value(args, &["--base-url"]))
    };

    if smoke {
        println!("review_smoke=fixture");
        println!("spawns_ollama_cli=never");
    }
    let input = if smoke {
        "arks agent review --smoke fixture:\n\
         - never spawn git/gh/ollama CLI\n\
         fn example() { /* empty */ }\n"
            .to_string()
    } else {
        match read_review_input(args) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("arks agent review: {e}");
                stop_mock(mock_stop, mock_handle);
                return ExitCode::from(2);
            }
        }
    };
    let prompt =
        format!("You are arks agent review. Review the following diff/text briefly:\n\n{input}");
    let display_provider = if want_mock && explicit_provider.is_none() {
        "openai-compat-mock"
    } else {
        id.as_str()
    };
    println!("provider={display_provider}");
    println!("base_url={base}");
    println!("model={model}");
    println!("input_bytes={}", input.len());

    let req = ChatRequest {
        provider: kind,
        base_url: base,
        model,
        messages: vec![ChatMessage::user(prompt)],
        api_key: resolve_api_key_for(&id),
        max_tokens: None,
    };
    let code = match send_chat(&req) {
        Ok(resp) => {
            println!("chat_http={}", resp.status);
            if smoke {
                let preview: String = resp.raw_body.chars().take(200).collect();
                if !preview.is_empty() {
                    println!("chat_preview={preview}");
                }
                if (200..300).contains(&resp.status) {
                    println!("review_smoke=ok");
                    ExitCode::SUCCESS
                } else {
                    println!("review_smoke=fail");
                    println!("reason=chat HTTP {}", resp.status);
                    ExitCode::from(1)
                }
            } else {
                println!("{}", resp.raw_body);
                if !(200..300).contains(&resp.status) {
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                }
            }
        }
        Err(e) => {
            println!("chat_http=skipped");
            eprintln!("{e}");
            if smoke {
                println!("review_smoke=fail");
                println!("reason={}", failure_reason(&e));
                println!("error_class={}", classify_provider_err(&e));
                if !want_mock {
                    eprintln!("note: provider unreachable; start it or use --mock");
                }
                ExitCode::from(1)
            } else {
                eprintln!(
                    "arks agent review: provider unreachable — start local provider or configure base_url"
                );
                ExitCode::from(2)
            }
        }
    };
    stop_mock(mock_stop, mock_handle);
    code
}

/// CLI handler for `arks agent run`.
pub(crate) fn cmd_run(args: &[String]) -> ExitCode {
    let sub = args.first().map(String::as_str).unwrap_or("");
    match sub {
        "" | "-h" | "--help" | "help" => {
            eprintln!("arks agent run — review|cev-check|doctor [args...]");
            ExitCode::SUCCESS
        }
        "review" => cmd_review(&args[1..]),
        "cev-check" => cmd_cev_check(&args[1..]),
        "doctor" => cmd_doctor(&args[1..]),
        other => {
            eprintln!("arks agent run {other}: unknown job (supported: review|cev-check|doctor)");
            ExitCode::from(2)
        }
    }
}
