//! CLI error type (exit non-zero; honest refuse messages).

use std::fmt;

#[derive(Debug)]
pub enum CliError {
    Usage(String),
    NotImplemented(String),
    Msg(String),
    /// Peer-faithful exit: print the message verbatim to stderr (when non-empty)
    /// and exit with the given status (git uses 128 for `fatal:` and 1 for
    /// quiet boolean checks such as `merge-base --is-ancestor`).
    Exit(u8, String),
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
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(m) | Self::NotImplemented(m) | Self::Msg(m) | Self::Exit(_, m) => {
                f.write_str(m)
            }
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
