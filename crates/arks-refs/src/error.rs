//! Ref store errors.

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RefsError {
    #[error("invalid refname: {0}")]
    InvalidRefname(String),
    #[error("ref not found: {0}")]
    NotFound(String),
    #[error("ref lock failed: {0}")]
    LockFailed(String),
    #[error("ref update rejected: expected {expected}, found {actual}")]
    UpdateRejected { expected: String, actual: String },
    #[error("symbolic ref loop or too deep while resolving: {0}")]
    SymbolicLoop(String),
    #[error("corrupt ref file: {0}")]
    Corrupt(String),
    #[error("I/O error: {0}")]
    Io(String),
    #[error("reftable: transaction failure: entry too large")]
    TooLarge,
    /// The list of a reftable stack, or one of its tables, cannot be read, so nothing can be
    /// changed. `code` is the exit code of `git pack-refs` and `git fetch` then.
    #[error("reftable: transaction prepare: {said}")]
    Unreadable {
        said: &'static str,
        code: u8,
        detail: String,
    },
    /// The refs are as they should be; only the tables of a reftable stack stay apart.
    #[error("unable to compact stack: {0}")]
    NotJoined(String),
}

impl RefsError {
    pub(crate) fn unreadable_list(path: &std::path::Path, why: &std::io::Error) -> Self {
        Self::Unreadable {
            said: "I/O error",
            code: 254,
            detail: format!("{}: {why}", path.display()),
        }
    }

    pub(crate) fn unreadable_table(path: &std::path::Path, why: &std::io::Error) -> Self {
        let (said, code) = match why.kind() {
            std::io::ErrorKind::NotFound => ("file does not exist", 252),
            _ => ("general error", 255),
        };
        let detail = format!("{}: {why}", path.display());
        Self::Unreadable { said, code, detail }
    }

    pub(crate) fn damaged_table(path: &std::path::Path, why: &Self) -> Self {
        Self::Unreadable {
            said: "corrupt reftable file",
            code: 253,
            detail: format!("{}: {why}", path.display()),
        }
    }
}

impl From<std::io::Error> for RefsError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            Self::LockFailed(e.to_string())
        } else {
            Self::Io(e.to_string())
        }
    }
}
