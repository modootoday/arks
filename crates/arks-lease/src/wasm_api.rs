//! Pure, deterministic JSON and path-glob entrypoints for WebAssembly and
//! embedded host runtimes.
//!
//! Zero filesystem, network, process, or wall-clock dependencies. Every JSON
//! entrypoint enforces a strict input size bound ([`MAX_WASM_JSON_INPUT_BYTES`])
//! and fails closed with a descriptive `Err(String)` on malformed or oversized input.

use crate::github_app_rules::{
    LeaseGuardInput, PolicyGateConfig, PolicyGateInput, evaluate_lease_guard, evaluate_policy_gate,
    matches_glob_pattern,
};
use crate::trailers::parse_clone_free_trailers;
use serde::{Deserialize, Serialize};

/// Maximum accepted payload size (4 MiB) for JSON and text WASM entrypoints.
pub const MAX_WASM_JSON_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// JSON request envelope accepted by [`evaluate_policy_gate_json`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyGateJsonRequest {
    pub input: PolicyGateInput,
    #[serde(default)]
    pub config: PolicyGateConfig,
}

fn check_input_size(payload: &str) -> Result<(), String> {
    if payload.len() > MAX_WASM_JSON_INPUT_BYTES {
        return Err(format!(
            "input payload length ({} bytes) exceeds maximum allowed size ({MAX_WASM_JSON_INPUT_BYTES} bytes)",
            payload.len()
        ));
    }
    Ok(())
}

/// Evaluate pull-request file contention and merge ordering from a JSON-encoded
/// [`LeaseGuardInput`], returning a JSON-encoded `LeaseGuardResult`.
///
/// Fails closed with `Err(String)` on oversized (> 4 MiB) or malformed JSON input.
pub fn evaluate_lease_guard_json(input_json: &str) -> Result<String, String> {
    check_input_size(input_json)?;
    let input: LeaseGuardInput = serde_json::from_str(input_json)
        .map_err(|err| format!("invalid lease guard JSON input: {err}"))?;
    let result = evaluate_lease_guard(&input);
    serde_json::to_string(&result)
        .map_err(|err| format!("failed to serialize lease guard result: {err}"))
}

/// Match a repository-relative `path` against a glob `pattern` (`**`, `*`, `?`,
/// and bare or trailing `/` directory prefixes), normalizing `\` to `/` and
/// stripping leading `./` and `/`.
///
/// Fails closed (`false`) on empty, root-only (`"/"`, `"///"`), or
/// current-directory (`"."`, `"./"`) patterns or paths.
pub fn match_glob_path(path: &str, pattern: &str) -> bool {
    matches_glob_pattern(path, pattern)
}

/// Evaluate pull-request policy and evidence checks from a JSON-encoded
/// [`PolicyGateJsonRequest`] (`{ "input": ..., "config"?: ... }`), returning a
/// JSON-encoded `PolicyGateResult`.
///
/// Fails closed with `Err(String)` on oversized (> 4 MiB) or malformed JSON input.
pub fn evaluate_policy_gate_json(input_json: &str) -> Result<String, String> {
    check_input_size(input_json)?;
    let req: PolicyGateJsonRequest = serde_json::from_str(input_json)
        .map_err(|err| format!("invalid policy gate JSON input: {err}"))?;
    let result = evaluate_policy_gate(&req.input, &req.config);
    serde_json::to_string(&result)
        .map_err(|err| format!("failed to serialize policy gate result: {err}"))
}

/// Parse clone-free change and stack trailers from commit message or pull-request
/// body prose, returning a JSON-encoded [`crate::trailers::CloneFreeTrailers`].
///
/// Fails closed with `Err(String)` on oversized (> 4 MiB) input.
pub fn parse_clone_free_trailers_json(text: &str) -> Result<String, String> {
    check_input_size(text)?;
    let parsed = parse_clone_free_trailers(text);
    serde_json::to_string(&parsed)
        .map_err(|err| format!("failed to serialize clone-free trailers: {err}"))
}
