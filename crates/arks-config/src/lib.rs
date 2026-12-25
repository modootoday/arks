//! Git config read-side for arks.
//!
//! Parses git-config files and merges them in stock precedence order
//! (system → global → repository → `GIT_CONFIG_COUNT` env → `GIT_CONFIG_PARAMETERS`),
//! last value wins. Also resolves author / committer identity.
//!
//! Primary: <https://git-scm.com/docs/git-config> (§SYNTAX, §FILES, §ENVIRONMENT),
//! <https://git-scm.com/docs/git-commit-tree> (§COMMIT INFORMATION).
//! Cite: `.spec/sot/cloud-agent-dropin.sot.md` §C.
//!
//! Supports unconditional `[include]` and conditional `[includeIf]` (`gitdir:`, `gitdir/i:`, `onbranch:`).

#![forbid(unsafe_code)]

mod ident;
mod include_if;
mod parse;
pub mod policy;
mod set;
mod text;

pub use ident::{Ident, IdentError, IdentRole, resolve_ident};
pub use include_if::{include_if_condition, include_if_matches};
pub use parse::{ParseError, parse_config_text};
pub use policy::{
    AgentPolicy, DraftInMainCheckoutPolicy, KineticPolicy, KineticScopeRules, OverridePolicy,
    RefsPolicy, RepoPolicy, TrunkMode, TrunkPolicy, WorktreePolicy,
};
pub use set::{
    ConfigEntry, ConfigScope, ConfigSet, cli_overrides, common_dir_for_started_in, parse_bool,
    parse_config_parameters, push_cli_override,
};
pub use text::{Entries, Entry, config_bool, config_number, entries};
