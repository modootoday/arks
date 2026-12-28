//! CLI error type (exit non-zero; honest refuse messages).

use serde::Serialize;
use std::fmt;

#[derive(Debug)]
pub enum CliError {
    Usage(String),
    NotFound(String),
    NotImplemented(String),
    Msg(String),
    /// Peer-faithful exit: print the message verbatim to stderr (when non-empty)
    /// and exit with the given status (git uses 128 for `fatal:` and 1 for
    /// quiet boolean checks such as `merge-base --is-ancestor`).
    Exit(u8, String),
}

/// Structured error payload for `--json` command failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JsonErrorDetail {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Standardized top-level JSON error envelope (`{"ok": false, "error": {...}}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JsonErrorEnvelope {
    pub ok: bool,
    pub error: JsonErrorDetail,
}

impl CliError {
    /// git `die()` shape: `fatal: <msg>` on stderr, exit status 128.
    /// Cite: https://git-scm.com/docs/api-error-handling (die → 128).
    pub fn fatal(msg: impl Into<String>) -> Self {
        Self::Exit(128, format!("fatal: {}", msg.into()))
    }

    /// Silent non-zero exit (boolean query answered "no").
    pub fn silent(code: u8) -> Self {
        Self::Exit(code, String::new())
    }

    /// Map this CLI error into the standardized machine-readable JSON error envelope.
    pub fn to_json_envelope(&self) -> JsonErrorEnvelope {
        let (code, raw_message) = match self {
            Self::Usage(m) => ("usage_error", m.as_str()),
            Self::NotFound(m) => ("not_found", m.as_str()),
            Self::NotImplemented(m) => ("unsupported", m.as_str()),
            Self::Exit(status, m) => {
                let code = if *status == 2 || *status == 129 {
                    "usage_error"
                } else if *status == 3 {
                    "conflict"
                } else {
                    let classified = classify_msg_error(m);
                    if classified == "error" {
                        "command_failed"
                    } else {
                        classified
                    }
                };
                (code, m.as_str())
            }
            Self::Msg(m) => (classify_msg_error(m), m.as_str()),
        };
        let hint = extract_error_hint(raw_message).or_else(|| default_hint_for_code(code));
        JsonErrorEnvelope {
            ok: false,
            error: JsonErrorDetail {
                code,
                message: raw_message.to_string(),
                hint,
            },
        }
    }
}

fn classify_msg_error(raw: &str) -> &'static str {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("not a git repository")
        || lower.contains("not a repository")
        || lower.contains("repository not found")
        || lower.contains("not inside a git")
    {
        "not_a_repo"
    } else if lower.contains("not_holder")
        || lower.contains("not holder")
        || (lower.contains("is held by") && lower.contains("not by"))
        || lower.contains("not held by")
    {
        "not_holder"
    } else if lower.contains("require_lease denied")
        || lower.contains("already held by")
        || (lower.contains("lease ") && lower.contains("is held by"))
    {
        "lease_held"
    } else if lower.contains("policy denied")
        || lower.contains(".arks/policy.toml")
        || lower.contains("--read-only")
    {
        "policy_denied"
    } else if lower.contains("--confinement strict") {
        "confinement_failed"
    } else if lower.contains("timed out")
        || lower.contains("lock timeout")
        || lower.contains("unable to create")
        || lower.contains("lockfailed")
    {
        "lock_timeout"
    } else if lower.contains("would be overwritten")
        || lower.contains("dirty worktree")
        || lower.contains("contains modified or untracked")
        || lower.contains("uncommitted")
    {
        "dirty_worktree"
    } else if lower.contains("conflict") {
        "conflict"
    } else if lower.contains("not found")
        || lower.contains("does not exist")
        || lower.contains("unknown revision")
        || lower.contains("ambiguous argument")
        || lower.contains("could not resolve")
    {
        "not_found"
    } else if lower.contains("usage:")
        || lower.contains("unexpected argument")
        || lower.contains("unsupported option")
        || lower.contains("unknown flag")
        || lower.contains("missing value")
    {
        "usage_error"
    } else {
        "error"
    }
}

fn default_hint_for_code(code: &str) -> Option<String> {
    match code {
        "not_a_repo" => Some("run inside a Git repository or pass `-C <path>`".to_string()),
        _ => None,
    }
}

/// Classify a raw CLI or MCP error message into a stable machine-readable error code.
pub fn classify_error_code(raw: &str) -> &'static str {
    classify_msg_error(raw)
}

/// Extract an actionable hint from `raw` or fall back to a default hint for `code`.
pub fn error_hint_for(raw: &str, code: &str) -> Option<String> {
    extract_error_hint(raw).or_else(|| default_hint_for_code(code))
}

/// Serialize a [`CliError`] as a single-line JSON error envelope using `serde_json`.
pub fn format_json_error(err: &CliError) -> String {
    let envelope = err.to_json_envelope();
    serde_json::to_string(&envelope).unwrap_or_else(|_| {
        let fallback = JsonErrorEnvelope {
            ok: false,
            error: JsonErrorDetail {
                code: "error",
                message: "failed to serialize error envelope".to_string(),
                hint: None,
            },
        };
        serde_json::to_string(&fallback).unwrap_or_default()
    })
}

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let n = needle.as_bytes();
    if n.is_empty() || haystack.len() < n.len() {
        return None;
    }
    haystack
        .as_bytes()
        .windows(n.len())
        .position(|w| w.eq_ignore_ascii_case(n))
}

fn extract_error_hint(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pos) = find_ascii_ci(trimmed, "hint:") {
        let rest = trimmed[pos + "hint:".len()..].trim();
        let cleaned = rest.trim_end_matches(')').trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_string());
        }
    }
    if let Some((_, rhs)) = trimmed.split_once("; ") {
        let candidate = rhs.trim();
        if !candidate.is_empty() {
            return Some(candidate.to_string());
        }
    }
    if let Some(pos) = find_ascii_ci(trimmed, "run `") {
        let rest = trimmed[pos..].trim();
        let cleaned = rest.trim_end_matches(')').trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_string());
        }
    }
    None
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(m)
            | Self::NotFound(m)
            | Self::NotImplemented(m)
            | Self::Msg(m)
            | Self::Exit(_, m) => f.write_str(m),
        }
    }
}

impl std::error::Error for CliError {}

impl From<arks_repo::RepoError> for CliError {
    fn from(e: arks_repo::RepoError) -> Self {
        match e {
            arks_repo::RepoError::Fatal(m) => Self::fatal(m),
            arks_repo::RepoError::Refs(why @ arks_refs::RefsError::Unreadable { .. }) => why.into(),
            other => Self::Msg(other.to_string()),
        }
    }
}

impl From<arks_refs::RefsError> for CliError {
    fn from(e: arks_refs::RefsError) -> Self {
        match e {
            arks_refs::RefsError::LockFailed(m) => Self::Msg(format!(
                "{m}; wait and retry with jitter (consider coordinating writers with `arks lease`)"
            )),
            arks_refs::RefsError::TooLarge | arks_refs::RefsError::Unreadable { .. } => {
                Self::fatal(e.to_string())
            }
            other => Self::Msg(other.to_string()),
        }
    }
}

impl From<arks_store::StoreError> for CliError {
    fn from(e: arks_store::StoreError) -> Self {
        Self::Msg(e.to_string())
    }
}

impl From<arks_object::ObjectError> for CliError {
    fn from(e: arks_object::ObjectError) -> Self {
        Self::Msg(e.to_string())
    }
}

impl From<arks_index::IndexError> for CliError {
    fn from(e: arks_index::IndexError) -> Self {
        match e {
            arks_index::IndexError::LockFailed(lock) => {
                crate::index_lock::refusal(crate::index_lock::is_there(lock))
            }
            arks_index::IndexError::LockNotMade { lock, why } => {
                let lock = crate::cmd::pathspec_args::shown(std::path::Path::new(&lock));
                crate::index_lock::refusal(format!("Unable to create '{lock}': {why}"))
            }
            // These have words of their own; most of them are about a sound index.
            e @ (arks_index::IndexError::Changed
            | arks_index::IndexError::Io(_)
            | arks_index::IndexError::RefusedExtension(_)
            | arks_index::IndexError::NameNotUtf8
            | arks_index::IndexError::UnknownEntryFormat(_)) => Self::fatal(e.to_string()),
            other => {
                let text = format!("error: {other}\nfatal: index file corrupt");
                Self::Exit(128, text)
            }
        }
    }
}

impl From<arks_oid::OidError> for CliError {
    fn from(e: arks_oid::OidError) -> Self {
        Self::Msg(e.to_string())
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            return Self::Exit(0, String::new());
        }
        Self::Msg(e.to_string())
    }
}

impl From<arks_pack::PackError> for CliError {
    fn from(e: arks_pack::PackError) -> Self {
        Self::Msg(e.to_string())
    }
}

impl From<arks_remote::RemoteError> for CliError {
    fn from(e: arks_remote::RemoteError) -> Self {
        match e {
            arks_remote::RemoteError::NotImplemented(m) => Self::NotImplemented(m),
            arks_remote::RemoteError::UnsupportedUrl(u) => Self::NotImplemented(format!(
                "unsupported remote URL (supported: http(s)://, ssh://, git://, user@host:path, local/file://): {u}"
            )),
            e @ arks_remote::RemoteError::NoRefs { .. } => Self::fatal(e.to_string()),
            e @ arks_remote::RemoteError::NoObject { .. } => {
                Self::Exit(128, format!("error: {e}\nerror: fetch failed."))
            }
            e @ arks_remote::RemoteError::CutShort { .. } => Self::Exit(
                128,
                format!(
                    "error: RPC failed; curl 18 {e}\nfatal: the remote end hung up unexpectedly"
                ),
            ),
            // Failures at which Git dies.
            e @ arks_remote::RemoteError::NoAnswer => Self::fatal(e.to_string()),
            arks_remote::RemoteError::Msg(m) if m.starts_with("fatal: ") => Self::Exit(128, m),
            other => Self::Msg(other.to_string()),
        }
    }
}

impl From<arks_lease::LeaseError> for CliError {
    fn from(e: arks_lease::LeaseError) -> Self {
        match e {
            arks_lease::LeaseError::AlreadyHeld {
                resource_id,
                holder,
            } => Self::Msg(format!(
                "lease already held by {holder} on {resource_id}; wait and retry with jitter"
            )),
            other => Self::Msg(other.to_string()),
        }
    }
}

pub type CliResult<T> = Result<T, CliError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_error_envelope_maps_variants_and_exit_codes() {
        let u = CliError::Usage(
            "unknown option `--bad` for `doctor`; run `arks doctor --help` for valid options"
                .into(),
        );
        let env_u = u.to_json_envelope();
        assert!(!env_u.ok);
        assert_eq!(env_u.error.code, "usage_error");
        assert_eq!(
            env_u.error.hint.as_deref(),
            Some("run `arks doctor --help` for valid options")
        );

        let ni = CliError::NotImplemented("feature disabled".into());
        let env_ni = ni.to_json_envelope();
        assert_eq!(env_ni.error.code, "unsupported");
        assert_eq!(env_ni.error.hint, None);

        let e2 = CliError::Exit(2, "bad flag".into()).to_json_envelope();
        assert_eq!(e2.error.code, "usage_error");
        let e129 = CliError::Exit(129, "invalid option".into()).to_json_envelope();
        assert_eq!(e129.error.code, "usage_error");
        let e1 = CliError::Exit(1, "merge failed".into()).to_json_envelope();
        assert_eq!(e1.error.code, "command_failed");
        let e128_repo = CliError::fatal("not a git repository").to_json_envelope();
        assert_eq!(e128_repo.error.code, "not_a_repo");
        assert!(e128_repo.error.hint.is_some());
        let e128_generic = CliError::fatal("transport closed").to_json_envelope();
        assert_eq!(e128_generic.error.code, "command_failed");

        assert_eq!(
            CliError::Msg("lane 'x' does not exist".into())
                .to_json_envelope()
                .error
                .code,
            "not_found"
        );
        assert_eq!(
            CliError::Msg("lease for path:a is held by b (epoch 1)".into())
                .to_json_envelope()
                .error
                .code,
            "lease_held"
        );
        assert_eq!(
            CliError::Msg("lease path:a is held by h, not by intruder".into())
                .to_json_envelope()
                .error
                .code,
            "not_holder"
        );
        assert_eq!(
            CliError::Msg("lock timed out after 30s".into())
                .to_json_envelope()
                .error
                .code,
            "lock_timeout"
        );
        assert_eq!(
            CliError::Msg("merge conflict on file a".into())
                .to_json_envelope()
                .error
                .code,
            "conflict"
        );
        assert_eq!(
            CliError::Msg("Your local changes would be overwritten".into())
                .to_json_envelope()
                .error
                .code,
            "dirty_worktree"
        );

        let m = CliError::Msg("something broke".into()).to_json_envelope();
        assert_eq!(m.error.code, "error");
        assert_eq!(m.error.hint, None);
    }

    #[test]
    fn json_error_hint_extraction_and_serialization() {
        let with_hint = CliError::Msg("kinetic disabled (hint: run `arks kinetic enable`)".into());
        let json_str = format_json_error(&with_hint);
        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid json");
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["error"]["code"], "error");
        assert_eq!(parsed["error"]["hint"], "run `arks kinetic enable`");

        let with_run = CliError::Msg(
            "repository missing kinetic metadata; try to run `arks kinetic enable`".into(),
        );
        let parsed_run: serde_json::Value =
            serde_json::from_str(&format_json_error(&with_run)).expect("valid json");
        assert_eq!(
            parsed_run["error"]["hint"],
            "try to run `arks kinetic enable`"
        );

        let run_only = CliError::Msg("not initialized (run `arks init`)".into());
        let env_run = run_only.to_json_envelope();
        assert_eq!(env_run.error.hint.as_deref(), Some("run `arks init`"));

        let no_hint = CliError::Msg("plain failure".into());
        let no_hint_json = format_json_error(&no_hint);
        let parsed_no_hint: serde_json::Value =
            serde_json::from_str(&no_hint_json).expect("valid json");
        assert!(parsed_no_hint["error"].get("hint").is_none());
    }
}
