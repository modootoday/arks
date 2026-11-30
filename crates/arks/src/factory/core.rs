//! Adaptive CLI Core Interfaces (`Command`, `CommandMeta`, `FlagExtension`, `CommandLayer`).
//!
//! Single declarative contract for registering commands and personality-scoped flag
//! extensions into [`super::registry::CommandRegistry`]. Adding a new command requires
//! registering ONE [`Command`] descriptor in its owning [`CommandLayer`]; dispatch,
//! `arks kinetic <cmd>` umbrella forwarding, `--help`, `arks help --json`, shell
//! completions, and fuzzy typo suggestions are all derived automatically.
//!
//! Spec: `.spec/sot/arks-cli-personality-factory.sot.md` rules 23-30.

use super::exit_code::{ExitClass, ExitCodePolicy};
use super::global_opts::GlobalOptions;
use super::personality::Personality;
use super::registry::{CommandRegistry, CommandRegistryBuilder};
use crate::error::{CliError, CliResult};
use std::process::ExitCode;

/// Logical layer identifier for command ownership and composition order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayerId {
    HubAlias,
    Agent,
    Ops,
    Kinetic,
    Overlap,
    Forge,
    Serve,
    Git,
}

impl LayerId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HubAlias => "hub-alias",
            Self::Agent => "agent",
            Self::Ops => "ops",
            Self::Kinetic => "kinetic",
            Self::Overlap => "overlap",
            Self::Forge => "forge",
            Self::Serve => "serve",
            Self::Git => "git",
        }
    }
}

/// Consumer-facing domain grouping for `--help` and `arks help --json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandDomain {
    ClassicGit,
    KineticDaily,
    MultiAgent,
    KineticAdmin,
    Forge,
    Server,
    AgentBot,
    Ops,
}

impl CommandDomain {
    pub const fn id(self) -> &'static str {
        match self {
            Self::ClassicGit => "classic-git",
            Self::KineticDaily => "kinetic-daily",
            Self::MultiAgent => "kinetic-agents",
            Self::KineticAdmin => "kinetic-admin",
            Self::Forge | Self::Server | Self::AgentBot | Self::Ops => "forge-server-ops",
        }
    }
}

/// UX tier classification (Option C 2-tier hybrid CLI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandTier {
    Core,
    Tier1Shortcut,
    Umbrella,
    LowFreqAlias,
}

impl CommandTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Tier1Shortcut => "tier-1-shortcut",
            Self::Umbrella => "umbrella",
            Self::LowFreqAlias => "low-freq-alias",
        }
    }
}

/// Controls whether the registry intercepts `--help`/`-h` or delegates directly to the handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpMode {
    /// Handler prints its own detailed and/or nested subcommand `--help` (never overwritten).
    Delegated,
    /// Registry prints standard summary help from [`CommandMeta`].
    CatalogSummary,
}

/// Declarative metadata describing a single CLI command (Single Source of Truth).
#[derive(Debug, Clone, Copy)]
pub struct CommandMeta {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub layer: LayerId,
    pub domain: CommandDomain,
    pub tier: CommandTier,
    pub personalities: &'static [Personality],
    /// When true, `arks kinetic <name|alias>` automatically forwards to this command.
    pub umbrella_subcommand: bool,
    /// Canonical documentation path (e.g. `arks kinetic workspace` or `arks status`).
    pub canonical_path: &'static str,
    /// Whether the command supports machine-readable `--json` output.
    pub json_support: bool,
    pub help_mode: HelpMode,
    /// Preserve `-h` as a command flag instead of help (e.g. `grep -h`, `show-ref -h`).
    pub preserve_short_h: bool,
    /// Known subcommand names for introspection (`arks help --json`) and help rendering.
    pub subcommands: &'static [&'static str],
    /// Concise default summary (used across all personalities unless `arks_summary` overrides).
    pub summary: &'static str,
    /// Optional enriched summary displayed under `Personality::Arks`.
    pub arks_summary: Option<&'static str>,
    /// Show prominently in top-level `--help` listing (secondary aliases/plumbing can set false).
    pub show_in_top_help: bool,
}

impl CommandMeta {
    pub const fn effective_summary(&self, personality: Personality) -> &'static str {
        match (personality, self.arks_summary) {
            (Personality::Arks, Some(s)) => s,
            _ => self.summary,
        }
    }

    pub fn supports_personality(&self, personality: Personality) -> bool {
        self.personalities.contains(&personality)
    }
}

/// Runtime execution context passed to every [`Command`], [`FlagExtension`], and [`CommandLayer`].
pub struct CommandContext<'a> {
    pub personality: Personality,
    /// Exact verb or alias invoked by the caller (e.g. `"ws"` vs `"workspace"`).
    pub invoked_as: &'a str,
    /// True when invoked via the `arks kinetic <subcmd>` umbrella namespace.
    pub via_umbrella: bool,
    pub global_opts: &'a GlobalOptions,
    /// Live reference to the authoritative [`CommandRegistry`].
    pub registry: &'a CommandRegistry,
}

impl<'a> CommandContext<'a> {
    /// Derive a child context for forwarding (e.g., from `arks kinetic` or `arks help`).
    pub fn child(&self, invoked_as: &'a str, via_umbrella: bool) -> Self {
        Self {
            personality: self.personality,
            invoked_as,
            via_umbrella,
            global_opts: self.global_opts,
            registry: self.registry,
        }
    }
}

/// Core command interface. Implement directly for stateful commands or use [`FnCommand`].
pub trait Command: Send + Sync {
    fn meta(&self) -> &CommandMeta;
    fn execute(&self, ctx: &CommandContext<'_>, args: &[String]) -> ExitCode;
}

/// Function-backed [`Command`] implementation for ergonomic zero-boilerplate registration.
pub struct FnCommand<F>
where
    F: Fn(&CommandContext<'_>, &[String]) -> ExitCode + Send + Sync,
{
    meta: CommandMeta,
    handler: F,
}

impl<F> FnCommand<F>
where
    F: Fn(&CommandContext<'_>, &[String]) -> ExitCode + Send + Sync,
{
    pub const fn new(meta: CommandMeta, handler: F) -> Self {
        Self { meta, handler }
    }
}

impl<F> Command for FnCommand<F>
where
    F: Fn(&CommandContext<'_>, &[String]) -> ExitCode + Send + Sync,
{
    fn meta(&self) -> &CommandMeta {
        &self.meta
    }

    fn execute(&self, ctx: &CommandContext<'_>, args: &[String]) -> ExitCode {
        (self.handler)(ctx, args)
    }
}

/// Declarative metadata for a personality-scoped Git flag extension
/// (e.g., `arks init --kinetic`, `arks push --onto <branch>`).
#[derive(Debug, Clone, Copy)]
pub struct FlagExtensionMeta {
    pub target_command: &'static str,
    pub flag_syntax: &'static str,
    pub personalities: &'static [Personality],
    pub summary: &'static str,
}

/// Adaptive interceptor interface for personality-scoped flag extensions on existing commands.
pub trait FlagExtension: Send + Sync {
    fn meta(&self) -> &FlagExtensionMeta;
    fn matches(&self, args: &[String]) -> bool;
    fn execute(&self, ctx: &CommandContext<'_>, args: &[String]) -> ExitCode;
}

/// Function-backed [`FlagExtension`] implementation.
pub struct FnFlagExtension<M, F>
where
    M: Fn(&[String]) -> bool + Send + Sync,
    F: Fn(&CommandContext<'_>, &[String]) -> ExitCode + Send + Sync,
{
    meta: FlagExtensionMeta,
    matcher: M,
    handler: F,
}

impl<M, F> FnFlagExtension<M, F>
where
    M: Fn(&[String]) -> bool + Send + Sync,
    F: Fn(&CommandContext<'_>, &[String]) -> ExitCode + Send + Sync,
{
    pub const fn new(meta: FlagExtensionMeta, matcher: M, handler: F) -> Self {
        Self {
            meta,
            matcher,
            handler,
        }
    }
}

impl<M, F> FlagExtension for FnFlagExtension<M, F>
where
    M: Fn(&[String]) -> bool + Send + Sync,
    F: Fn(&CommandContext<'_>, &[String]) -> ExitCode + Send + Sync,
{
    fn meta(&self) -> &FlagExtensionMeta {
        &self.meta
    }

    fn matches(&self, args: &[String]) -> bool {
        (self.matcher)(args)
    }

    fn execute(&self, ctx: &CommandContext<'_>, args: &[String]) -> ExitCode {
        (self.handler)(ctx, args)
    }
}

/// Composable CLI command layer registered into [`CommandRegistryBuilder`] by [`super::registry::CommandFactory`].
pub trait CommandLayer: Send + Sync {
    fn id(&self) -> LayerId;
    fn register(&self, builder: &mut CommandRegistryBuilder);

    /// Optional fallback handler consulted in layer registration order when no explicit
    /// command entry matches `(cmd, personality)` (used for the 185-command Git matrix
    /// and peer-isolation diagnostics).
    fn fallback_dispatch(
        &self,
        _ctx: &CommandContext<'_>,
        _cmd: &str,
        _args: &[String],
    ) -> Option<ExitCode> {
        None
    }
}

/// Shared personality slices for concise declarative command specs.
pub const ALL_PERSONALITIES: &[Personality] =
    &[Personality::Arks, Personality::Git, Personality::Gh];
pub const ARKS_ONLY: &[Personality] = &[Personality::Arks];
pub const ARKS_AND_GIT: &[Personality] = &[Personality::Arks, Personality::Git];
pub const ARKS_AND_GH: &[Personality] = &[Personality::Arks, Personality::Gh];
pub const GIT_ONLY: &[Personality] = &[Personality::Git];
pub const GH_ONLY: &[Personality] = &[Personality::Gh];

/// Convert a standard `CliResult<()>` to a process `ExitCode` with uniform diagnostics.
pub fn cli_result_to_exit(res: CliResult<()>) -> ExitCode {
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Usage(m)) | Err(CliError::NotImplemented(m)) => {
            if !m.is_empty() {
                eprintln!("error: {m}");
            }
            ExitCodePolicy::from_class(ExitClass::StubOrUsage)
        }
        Err(CliError::Exit(code, m)) => {
            if !m.is_empty() {
                eprintln!("{m}");
            }
            ExitCode::from(code)
        }
        Err(CliError::Msg(m)) => {
            if !m.is_empty() {
                eprintln!("error: {m}");
            }
            ExitCode::from(ExitClass::GenericFailure as u8)
        }
    }
}

/// Check whether `--help` or `-h` appears before any `--` separator.
pub fn wants_help_flag(args: &[String], preserve_short_h: bool) -> bool {
    for a in args {
        if a == "--" {
            break;
        }
        if a == "--help" {
            return true;
        }
        if a == "-h" && !preserve_short_h {
            return true;
        }
    }
    false
}

/// Print personality-aware version banner (peer-compatible under `git` and `gh`).
pub fn print_version(personality: Personality) {
    match personality {
        Personality::Git => {
            println!("git version 2.39.5.arks.{}", env!("CARGO_PKG_VERSION"));
        }
        Personality::Gh => {
            println!("gh version 2.65.0-arks.{}", env!("CARGO_PKG_VERSION"));
        }
        Personality::Arks => {
            println!("arks version {}", env!("CARGO_PKG_VERSION"));
        }
    }
}
