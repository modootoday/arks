//! Client errors for the claimed smart HTTP subset.

use crate::url::HttpRemoteUrl;
use arks_oid::Oid;

/// Failure while speaking the claimed remote-client subset.
#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    /// Caller asked for a behavior this slice does not implement.
    #[error("{0}")]
    NotImplemented(String),
    /// URL scheme is outside the claimed `http://` / `https://` subset.
    #[error("{0}")]
    UnsupportedUrl(String),
    /// `.git/config` remote section could not be read or updated.
    #[error("remote config: {0}")]
    Config(String),
    /// HTTP transport failure.
    #[error("http: {0}")]
    Http(String),
    /// The server answered, but not with a success.
    #[error("http: HTTP {code}: {text}")]
    Status { code: u16, text: String },
    /// The connection ended before the whole answer had come.
    #[error("transfer closed with {left} bytes remaining to read")]
    CutShort { left: usize },
    /// The list of refs did not come.
    #[error("unable to access '{url}/': {why}")]
    NoRefs { url: String, why: Box<RemoteError> },
    /// An object did not come from a server that gives out files only.
    #[error("Unable to find {id} under {url}\nCannot obtain needed object {id}")]
    NoObject { url: String, id: Oid },
    /// Smart HTTP / pkt-line / pack response was not a claimed shape.
    #[error("protocol: {0}")]
    Protocol(String),
    /// Push `report-status` rejected a ref or unpack.
    #[error("push rejected: {0}")]
    Rejected(String),
    /// The other side ended before it said anything.
    #[error(
        "Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists."
    )]
    NoAnswer,
    /// Object, ref, or work-tree failure with context.
    #[error("{0}")]
    Msg(String),
}

impl RemoteError {
    /// The status of an answer that was no success.
    pub(crate) fn status(&self) -> Option<u16> {
        match self {
            Self::Status { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// What an answer that was cut short means when `url` was asked for its refs.
    pub(crate) fn for_refs(self, url: &str) -> Self {
        match self {
            Self::CutShort { .. } => Self::NoRefs {
                url: without_login(url),
                why: Box::new(self),
            },
            other => other,
        }
    }

    /// What an answer that was cut short means when it was to bring the object `id`.
    pub(crate) fn for_object(self, url: &str, id: &Oid) -> Self {
        match self {
            Self::CutShort { .. } => Self::NoObject {
                url: without_login(url),
                id: *id,
            },
            other => other,
        }
    }
}

fn without_login(url: &str) -> String {
    let url = HttpRemoteUrl::parse(url).map_or_else(|_| String::new(), |u| u.url);
    url.trim_end_matches('/').to_string()
}
