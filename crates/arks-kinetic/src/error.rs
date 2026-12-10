//! Error types for the `arks-kinetic` Ring 4-5 engine.

use thiserror::Error;

/// Unified error type for Kinetic storage, algebraic conflict resolution,
/// lock-free MVCC operation journal, and deterministic resolvers.
#[derive(Debug, Error)]
pub enum KineticError {
    #[error("I/O error: {0}")]
    Io(String),
    #[error("object store error: {0}")]
    Store(#[from] arks_store::StoreError),
    #[error("ref store error: {0}")]
    Refs(#[from] arks_refs::RefsError),
    #[error("repository error: {0}")]
    Repo(#[from] arks_repo::RepoError),
    #[error("object codec error: {0}")]
    Object(#[from] arks_object::ObjectError),
    #[error("OID error: {0}")]
    Oid(#[from] arks_oid::OidError),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid kinetic format: {0}")]
    InvalidFormat(String),
    #[error("invalid conflict expression: {0}")]
    InvalidConflict(String),
    /// A virtual-lane ownership, overlap, or projection refusal. Distinct from
    /// [`KineticError::InvalidConflict`], which reports a malformed algebraic
    /// `ConflictExpr` term and never describes user input to `arks lane`.
    #[error("lane conflict: {0}")]
    LaneConflict(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("ambiguous prefix `{prefix}` matched {matches} candidates")]
    AmbiguousPrefix { prefix: String, matches: usize },
    #[error(
        "push blocked by conflict fence: {count} revision(s) carry unresolved conflicts ({commits})"
    )]
    PushConflictFence { count: usize, commits: String },
    #[error("invalid operation: {0}")]
    InvalidOp(String),
    #[error("invalid resolver rule: {0}")]
    InvalidResolver(String),
}

impl From<std::io::Error> for KineticError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}
