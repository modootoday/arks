//! Index parse/write errors.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum IndexError {
    #[error("index file corrupt: {0}")]
    Corrupt(String),
    #[error("unsupported index version: {0}")]
    UnsupportedVersion(u32),
    /// Not returned any more: see [`has_wrong_checksum`](crate::has_wrong_checksum).
    #[error("trailing checksum mismatch")]
    Checksum,
    #[error("I/O error: {0}")]
    Io(String),
    /// The lock file, which is there already.
    #[error("Unable to create '{0}': File exists.")]
    LockFailed(String),
    #[error("Unable to create '{lock}': {why}")]
    LockNotMade { lock: String, why: String },
    #[error("another process has changed the index in the meantime; nothing was written")]
    Changed,
    #[error("entries are not sorted by path then stage")]
    UnsortedEntries,
    #[error("arks cannot read an index with the extension {0}, yet")]
    RefusedExtension(String),
    #[error("arks cannot read an index with a name that is not UTF-8, yet")]
    NameNotUtf8,
    #[error("unknown index entry format {0:#010x}")]
    UnknownEntryFormat(u32),
    #[error("truncated index file")]
    Truncated,
    #[error("bad index signature (expected DIRC)")]
    BadSignature,
    #[error("path contains NUL byte")]
    PathNul,
    #[error("read path: {path}: {message}")]
    ReadPath { path: PathBuf, message: String },
}
