//! `arks-revset` — Ring 5 Clean-Room Revset & Fileset Engine for `arks v2.0`.
//!
//! Zero I/O side effects. Evaluates declarative DAG & provenance expressions over
//! in-memory [`PureRevsetGraph`] (pure WASM `--no-default-features` mode) as well as
//! repository-backed `arks-kinetic` / `arks-repo` contexts (`repo` feature, enabled by default).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.3.
//! License: `Apache-2.0 OR MIT`. Zero `gix`, zero CELIR, zero `git`/`gh` spawns.

#![forbid(unsafe_code)]

pub mod ast;
pub mod core_eval;
#[cfg(feature = "repo")]
pub mod error;
#[cfg(not(feature = "repo"))]
pub mod error {
    //! Pure Zero-FS error types for `arks-revset` when compiled without the `repo` feature.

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
    }
}
#[cfg(feature = "repo")]
pub mod eval;
#[cfg(not(feature = "repo"))]
pub(crate) mod eval {
    pub const MAX_EVAL_DEPTH: usize = crate::core_eval::MAX_EVAL_DEPTH;
}
pub mod fileset;
pub mod lexer;
pub mod optimizer;
pub mod parser;

pub use ast::{FilesetExpr, RevsetExpr};
pub use core_eval::{PureRevsetGraph, PureRevsetNode, evaluate_pure_expr, evaluate_pure_revset};
pub use error::RevsetError;
#[cfg(feature = "repo")]
pub use eval::{RevsetContext, evaluate, evaluate_expr};
pub use fileset::{match_glob_path, matches_fileset, parse_fileset};
pub use optimizer::optimize;
pub use parser::parse_revset;
