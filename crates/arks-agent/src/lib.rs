//! `arks-agent` — multi-provider LLM code review and Consistency/Evidence/Verify (CEV) library.
//!
//! Wired into the single release binary as **`arks agent ...`**. This crate is
//! library-only — never a separately shipped product binary.
//!
//! Native HTTP/HTTPS to LLM providers only — MUST NOT spawn `git`, `gh`,
//! or external vendor CLIs.
//!
//! Cite: [[sot:root/arks-agent-cli-surface]], [[sot:root/arks-agent-llm-providers]],
//! [[sot:root/arks-v2-frontier-scale-vfs-agent-forge]] §7

#![forbid(unsafe_code)]

pub mod cev;
pub mod client;
mod https;
pub mod provider;
mod proxy;
mod review;
pub mod skills;

use std::process::ExitCode;

pub use cev::{
    CEV_SCHEMA_VERSION, CEV_V1_VERSION, CevAnnotation, CevClaim, CevEvidence, CevInput, CevReport,
    CevSeverity, CevV1Claim, CevV1Conclusion, CevV1JsonRequest, CevV1Report, CevV1Severity,
    CevV1Verdict, CevVerdict, DEFAULT_MAX_FILE_BYTES, MAX_CEV_INPUT_BYTES, contains_hangul,
    evaluate_cev, evaluate_cev_text, evaluate_cev_v1, evaluate_cev_v1_json, evaluate_cev_v1_text,
    find_hangul_spans, inspect_path, is_hangul_char,
};
pub use client::{
    ANTHROPIC_VERSION, ChatMessage, ChatRequest, ChatResponse, DEFAULT_ANTHROPIC_MAX_TOKENS,
    ProviderKind, encode_chat_request_body, extract_assistant_text, send_chat,
};
pub use provider::{
    PRESETS, ProviderPreset, default_model_for, resolve_provider, resolve_provider_kind,
};

/// Top-level command groups shown in `arks agent --help`.
pub const GROUPS: &[&str] = &[
    "chat",
    "review",
    "cev-check",
    "provider",
    "config",
    "run",
    "serve",
    "bot",
    "skills",
    "doctor",
];

/// Print `arks agent` help to stderr.
pub fn print_help() {
    eprintln!(
        "\
arks agent — multi-provider LLM code review and CEV inspector

USAGE:
    arks agent [OPTIONS] <COMMAND>

OPTIONS:
    -h, --help       Print help
    -V, --version    Print version

COMMANDS:
    provider      list|show|test|set|smoke LLM endpoints (OpenAI, Anthropic, Gemini, xAI, Ollama)
    config        show|path agent configuration (secrets redacted)
    doctor        Configuration and TCP reachability check
    skills        list|show|install|doctor built-in Agent Skills (offline, cross-agent)
    chat          Multi-turn provider chat (`--message TEXT` repeated)
    review        Review stdin/file via configured provider (`--smoke [--mock]` diagnostic)
    cev-check     Structural CEV path/config inspection (`--json` for structured report)
    run           One-shot job: review|cev-check|doctor
    serve / bot   Loopback health and chat completions proxy (JSON + SSE streaming)

NOTES:
    For multi-agent Git workspaces, sandboxes, and swarm integration, use `arks workspace`,
    `arks sandbox`, and `arks swarm` instead.
    Local Ollama default: http://127.0.0.1:11434/v1
    Native HTTP/HTTPS only — never spawns git, gh, or external vendor CLIs.
"
    );
}

/// Run agent subcommand args (everything after `arks agent`).
pub fn run_from_args(args: &[String]) -> ExitCode {
    let Some(first) = args.first() else {
        print_help();
        return ExitCode::from(2);
    };

    match first.as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            ExitCode::SUCCESS
        }
        "-V" | "--version" | "version" => {
            println!("arks agent {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "provider" => provider::cmd_provider(&args[1..]),
        "config" => provider::cmd_config(&args[1..]),
        "doctor" => provider::cmd_doctor(&args[1..]),
        "skills" => skills::cmd_skills(&args[1..]),
        "chat" => review::cmd_chat(&args[1..]),
        "review" => review::cmd_review(&args[1..]),
        "cev-check" => cev::cmd_cev_check(&args[1..]),
        "run" => review::cmd_run(&args[1..]),
        "serve" | "bot" => proxy::cmd_serve_bot(first, &args[1..]),
        other if GROUPS.contains(&other) => {
            eprintln!("arks agent: `{other}` is not available in this build");
            ExitCode::from(2)
        }
        other => {
            eprintln!("arks agent: unknown command `{other}`");
            print_help();
            ExitCode::from(2)
        }
    }
}
