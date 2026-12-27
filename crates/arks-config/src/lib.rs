//! Git config for arks: reading, and writing one file under its lock.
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

mod command_line;
mod ident;
mod include_if;
mod lock;
mod parse;
mod place;
pub mod policy;
mod set;
mod text;
mod url_match;

pub use command_line::parse_config_parameters;
pub use ident::{Ident, IdentError, IdentRole, resolve_ident};
pub use include_if::{include_if_condition, include_if_matches};
pub use lock::{ConfigLock, link_target};
pub use parse::{ParseError, RawEntry, parse_config_text};
pub use place::{ConfigError, ConfigFile, ConfigPlace};
pub use policy::{
    AgentPolicy, DraftInMainCheckoutPolicy, KineticPolicy, KineticScopeRules, OverridePolicy,
    RefsPolicy, RepoPolicy, TrunkMode, TrunkPolicy, WorktreePolicy,
};
pub use set::{
    ConfigEntry, ConfigScope, ConfigSet, cli_overrides, common_dir_for_started_in,
    in_another_repository, is_in_another_repository, name_git_dir, parse_bool, push_cli_override,
};
pub use text::{Entries, Entry, config_bool, config_number, entries};
pub use url_match::UrlParts;
