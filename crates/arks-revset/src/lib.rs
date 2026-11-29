//! `arks-revset` — Ring 5 Clean-Room Revset & Fileset Engine for `arks v2.0`.
//!
//! Zero I/O side effects. Evaluates declarative DAG & provenance expressions over
//! `arks-kinetic` (`K-DAG`, `K-Store`, `K-Journal`, attestations) and `arks-repo`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.3.
//! License: `Apache-2.0 OR MIT`. Zero `gix`, zero CELIR, zero `git`/`gh` spawns.

#![forbid(unsafe_code)]

pub mod ast;
pub mod error;
pub mod eval;
pub mod fileset;
pub mod lexer;
pub mod optimizer;
pub mod parser;

pub use ast::{FilesetExpr, RevsetExpr};
pub use error::RevsetError;
pub use eval::{RevsetContext, evaluate, evaluate_expr};
pub use fileset::{matches_fileset, parse_fileset};
pub use optimizer::optimize;
pub use parser::parse_revset;
