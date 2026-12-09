//! Error types for `arks-revset`.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum RevsetError {
    #[error("revset syntax error at byte {pos}: {message}")]
    Syntax { pos: usize, message: String },

    #[error("unknown revset function `{0}()`")]
    UnknownFunction(String),

    #[error("invalid arguments to `{func}()`: {message}")]
    InvalidArgs { func: String, message: String },

    #[error("unknown revision symbol `{0}`")]
    UnknownSymbol(String),

    #[error("ambiguous prefix `{0}` matches multiple revisions")]
    AmbiguousPrefix(String),

    #[error("kinetic error: {0}")]
    Kinetic(#[from] arks_kinetic::KineticError),

    #[error("repo error: {0}")]
    Repo(#[from] arks_repo::RepoError),

    #[error("object error: {0}")]
    Object(#[from] arks_object::ObjectError),

    #[error("oid error: {0}")]
    Oid(#[from] arks_oid::OidError),
}
