//! Adaptive CLI Core Interface, Personality Resolver, and CommandLayer Factory.
//!
//! Spec: `.spec/sot/arks-cli-personality-factory.sot.md`,
//! `.spec/sot/arks-cli-output-exit-contract.sot.md`.

pub(crate) mod alias;
mod config_check;
pub mod core;
pub mod effects;
mod exit_code;
pub(crate) mod git_dispatch;
pub mod global_opts;
pub mod help_render;
pub mod layers;
mod overlap;
pub mod personality;
pub mod registry;
mod work_tree_check;

#[cfg(all(test, unix))]
pub(crate) use git_dispatch::dispatch_git_leaf;
pub use personality::Personality;
pub use registry::{default_registry, dispatch_argv};
