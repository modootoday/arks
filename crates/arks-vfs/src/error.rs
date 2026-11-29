//! Error types for `arks-vfs`.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum VfsError {
    #[error("vfs path not found: `{0}`")]
    NotFound(String),

    #[error("vfs invalid path or argument: {0}")]
    InvalidArgument(String),

    #[error("vfs protocol error: {0}")]
    Protocol(String),

    #[error("kinetic error: {0}")]
    Kinetic(#[from] arks_kinetic::KineticError),

    #[error("repo error: {0}")]
    Repo(#[from] arks_repo::RepoError),

    #[error("object error: {0}")]
    Object(#[from] arks_object::ObjectError),

    #[error("oid error: {0}")]
    Oid(#[from] arks_oid::OidError),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}
