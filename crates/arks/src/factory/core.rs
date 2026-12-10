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

/// Argument arity for a declarative CLI flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagArity {
    Bool,
    Value(&'static str),
    OptionalValue(&'static str),
}

/// Declarative metadata describing a single CLI flag for validation, `--help`,
/// machine introspection (`arks help --json`), and multi-level completions.
#[derive(Debug, Clone, Copy)]
pub struct FlagSpec {
    pub long: &'static str,
    pub short: Option<char>,
    pub arity: FlagArity,
    pub summary: &'static str,
}

impl FlagSpec {
    /// Return the canonical `--`-prefixed long name when present.
    pub fn normalized_long(&self) -> Option<&'static str> {
        if self.long.is_empty() {
            None
        } else {
            Some(self.long)
        }
    }

    /// Match a `--flag` token against this spec (tolerating specs with or without leading `--`).
    pub fn matches_long(&self, token: &str) -> bool {
        if self.long.is_empty() {
            return false;
        }
        let spec_bare = self.long.strip_prefix("--").unwrap_or(self.long);
        let tok_bare = token.strip_prefix("--").unwrap_or(token);
        spec_bare == tok_bare
    }
}

/// Map an ASCII letter short flag (`'a'..='z'` / `'A'..='Z'`) to its static `"-x"` token.
pub const fn short_flag_static(c: char) -> Option<&'static str> {
    match c {
        'a' => Some("-a"),
        'b' => Some("-b"),
        'c' => Some("-c"),
        'd' => Some("-d"),
        'e' => Some("-e"),
        'f' => Some("-f"),
        'g' => Some("-g"),
        'h' => Some("-h"),
        'i' => Some("-i"),
        'j' => Some("-j"),
        'k' => Some("-k"),
        'l' => Some("-l"),
        'm' => Some("-m"),
        'n' => Some("-n"),
        'o' => Some("-o"),
        'p' => Some("-p"),
        'q' => Some("-q"),
        'r' => Some("-r"),
        's' => Some("-s"),
        't' => Some("-t"),
        'u' => Some("-u"),
        'v' => Some("-v"),
        'w' => Some("-w"),
        'x' => Some("-x"),
        'y' => Some("-y"),
        'z' => Some("-z"),
        'A' => Some("-A"),
        'B' => Some("-B"),
        'C' => Some("-C"),
        'D' => Some("-D"),
        'E' => Some("-E"),
        'F' => Some("-F"),
        'G' => Some("-G"),
        'H' => Some("-H"),
        'I' => Some("-I"),
        'J' => Some("-J"),
        'K' => Some("-K"),
        'L' => Some("-L"),
        'M' => Some("-M"),
        'N' => Some("-N"),
        'O' => Some("-O"),
        'P' => Some("-P"),
        'Q' => Some("-Q"),
        'R' => Some("-R"),
        'S' => Some("-S"),
        'T' => Some("-T"),
        'U' => Some("-U"),
        'V' => Some("-V"),
        'W' => Some("-W"),
        'X' => Some("-X"),
        'Y' => Some("-Y"),
        'Z' => Some("-Z"),
        _ => None,
    }
}

/// Recursive declarative metadata describing a nested subcommand and its flags.
#[derive(Debug, Clone, Copy)]
pub struct SubcommandMeta {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub summary: &'static str,
    pub flags: &'static [FlagSpec],
    pub subcommands: &'static [SubcommandMeta],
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
    /// Declarative top-level flags accepted by this command.
    pub flags: &'static [FlagSpec],
    /// Additional raw flag tokens forwarded from external catalogs (e.g. `HUB_COMMAND_CATALOG`)
    /// for shell completions and help introspection.
    pub completion_flags: &'static [&'static str],
    /// Recursive nested subcommand tree with per-subcommand flags and aliases.
    pub subcommand_tree: &'static [SubcommandMeta],
    /// When true, [`validate_declared_flags`] runs fail-closed before command execution.
    pub strict_flags: bool,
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

fn is_known_long_flag(allowed: &[&FlagSpec], meta: &CommandMeta, tok: &str) -> bool {
    let bare = tok.split_once('=').map_or(tok, |(k, _)| k);
    if bare == "--help" || (bare == "--json" && meta.json_support) {
        return true;
    }
    allowed.iter().any(|spec| spec.matches_long(bare))
}

fn is_known_short_flag(allowed: &[&FlagSpec], meta: &CommandMeta, tok: &str) -> bool {
    if !tok.starts_with('-') || tok.starts_with("--") || tok.len() <= 1 {
        return false;
    }
    for ch in tok[1..].chars() {
        let matched = allowed.iter().copied().find(|s| s.short == Some(ch));
        let arity = if let Some(spec) = matched {
            spec.arity
        } else if ch == 'h' && !meta.preserve_short_h {
            FlagArity::Bool
        } else {
            return false;
        };
        if !matches!(arity, FlagArity::Bool) {
            return true;
        }
    }
    true
}

fn is_missing_required_value(
    allowed: &[&FlagSpec],
    meta: &CommandMeta,
    next: Option<&str>,
) -> bool {
    match next {
        None | Some("") | Some("--") => true,
        Some(n) if n.starts_with("--") && is_known_long_flag(allowed, meta, n) => true,
        Some(n) if is_known_short_flag(allowed, meta, n) => true,
        _ => false,
    }
}

fn format_cmd_path(path: &[&str]) -> String {
    path.join(" ")
}

/// Fail-closed declarative flag validator walking `meta.flags` and recursive `meta.subcommand_tree`.
///
/// Always permits `--help`, permits `-h` unless `meta.preserve_short_h`, permits `--json`
/// when `meta.json_support`, and stops scanning after `--`. Rejects unknown flags and
/// missing flag values with [`CliError::Usage`] (zero silent flag drops).
pub fn validate_declared_flags(meta: &CommandMeta, args: &[String]) -> CliResult<()> {
    let mut allowed: Vec<&FlagSpec> = meta.flags.iter().collect();
    let mut current_tree: &[SubcommandMeta] = meta.subcommand_tree;
    let mut can_match_sub = true;
    let mut cmd_path: Vec<&str> = vec![meta.name];

    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "--" {
            break;
        }
        if tok.starts_with("--") && tok.len() > 2 {
            let (flag_name, inline_val) = match tok.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (tok, None),
            };
            let cmd_display = format_cmd_path(&cmd_path);

            let matched_spec = allowed.iter().copied().find(|s| s.matches_long(flag_name));
            let arity = if let Some(spec) = matched_spec {
                spec.arity
            } else if flag_name == "--help" || (flag_name == "--json" && meta.json_support) {
                FlagArity::Bool
            } else {
                return Err(CliError::Usage(format!(
                    "unknown option `{flag_name}` for `{cmd_display}`; run `arks {cmd_display} --help` for valid options"
                )));
            };

            match arity {
                FlagArity::Bool => {
                    if inline_val.is_some() {
                        return Err(CliError::Usage(format!(
                            "option `{flag_name}` does not take a value for `{cmd_display}`; run `arks {cmd_display} --help` for valid options"
                        )));
                    }
                    i += 1;
                }
                FlagArity::Value(val_name) => {
                    if let Some(v) = inline_val {
                        if v.is_empty() {
                            return Err(CliError::Usage(format!(
                                "option `{flag_name}` requires a value `<{val_name}>` for `{cmd_display}`; run `arks {cmd_display} --help` for valid options"
                            )));
                        }
                        i += 1;
                    } else {
                        let next = args.get(i + 1).map(String::as_str);
                        if is_missing_required_value(&allowed, meta, next) {
                            return Err(CliError::Usage(format!(
                                "option `{flag_name}` requires a value `<{val_name}>` for `{cmd_display}`; run `arks {cmd_display} --help` for valid options"
                            )));
                        }
                        i += 2;
                    }
                }
                FlagArity::OptionalValue(val_name) => {
                    if let Some(v) = inline_val {
                        if v.is_empty() {
                            return Err(CliError::Usage(format!(
                                "option `{flag_name}` received an empty value for `<{val_name}>` on `{cmd_display}`; run `arks {cmd_display} --help` for valid options"
                            )));
                        }
                        i += 1;
                    } else if args.get(i + 1).is_some_and(|v| !v.starts_with('-')) {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            continue;
        }

        if tok.starts_with('-') && tok.len() > 1 {
            let cmd_display = format_cmd_path(&cmd_path);
            let chars: Vec<char> = tok[1..].chars().collect();
            let mut consumed_next = false;
            let mut ci = 0;
            while ci < chars.len() {
                let ch = chars[ci];
                let matched_spec = allowed.iter().copied().find(|s| s.short == Some(ch));
                let arity = if let Some(spec) = matched_spec {
                    spec.arity
                } else if ch == 'h' && !meta.preserve_short_h {
                    FlagArity::Bool
                } else {
                    return Err(CliError::Usage(format!(
                        "unknown option `-{ch}` for `{cmd_display}`; run `arks {cmd_display} --help` for valid options"
                    )));
                };

                match arity {
                    FlagArity::Bool => {
                        ci += 1;
                    }
                    FlagArity::Value(val_name) => {
                        if ci + 1 < chars.len() {
                            // Remaining characters in this token form the attached value.
                            break;
                        }
                        let next = args.get(i + 1).map(String::as_str);
                        if is_missing_required_value(&allowed, meta, next) {
                            return Err(CliError::Usage(format!(
                                "option `-{ch}` requires a value `<{val_name}>` for `{cmd_display}`; run `arks {cmd_display} --help` for valid options"
                            )));
                        }
                        consumed_next = true;
                        break;
                    }
                    FlagArity::OptionalValue(_) => {
                        if ci + 1 < chars.len() {
                            break;
                        }
                        if args.get(i + 1).is_some_and(|v| !v.starts_with('-')) {
                            consumed_next = true;
                        }
                        break;
                    }
                }
            }
            i += if consumed_next { 2 } else { 1 };
            continue;
        }

        // Positional token: descend recursive subcommand_tree when a child name/alias matches.
        if can_match_sub && !current_tree.is_empty() {
            if let Some(sub) = current_tree
                .iter()
                .find(|s| s.name == tok || s.aliases.contains(&tok))
            {
                cmd_path.push(sub.name);
                allowed.extend(sub.flags.iter());
                current_tree = sub.subcommands;
            } else {
                can_match_sub = false;
            }
        }
        i += 1;
    }

    Ok(())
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

/// Check whether `--json` appears before any `--` end-of-options separator.
pub fn wants_json_flag(args: &[String]) -> bool {
    for a in args {
        if a == "--" {
            break;
        }
        if a == "--json" {
            return true;
        }
    }
    false
}

/// Convert a standard `CliResult<()>` to a process `ExitCode` with uniform diagnostics.
pub fn cli_result_to_exit(res: CliResult<()>) -> ExitCode {
    cli_result_to_exit_inner(res, true)
}

/// Map a `CliResult<()>` to its `ExitCode`, printing the plain-text diagnostic
/// on stderr only when `print_text` is set.
fn cli_result_to_exit_inner(res: CliResult<()>, print_text: bool) -> ExitCode {
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Usage(m)) | Err(CliError::NotImplemented(m)) => {
            if print_text && !m.is_empty() {
                eprintln!("error: {m}");
            }
            ExitCodePolicy::from_class(ExitClass::StubOrUsage)
        }
        Err(CliError::Exit(code, m)) => {
            if print_text && !m.is_empty() {
                eprintln!("{m}");
            }
            ExitCode::from(code)
        }
        Err(CliError::NotFound(m)) | Err(CliError::Msg(m)) => {
            if m.contains("Broken pipe") || m.contains("The pipe is being closed") {
                return ExitCode::SUCCESS;
            }
            if print_text && !m.is_empty() {
                eprintln!("error: {m}");
            }
            ExitCode::from(ExitClass::GenericFailure as u8)
        }
    }
}

/// Convert a `CliResult<()>` to a process `ExitCode`, emitting the standardized
/// machine-readable JSON error envelope (`{"ok":false,"error":{...}}`) to stdout
/// whenever `json_capable` is true and `--json` is present in `args`.
///
/// The failure is reported exactly once: when the envelope is written to
/// stdout, the plain-text `error: ...` line is not repeated on stderr, so a
/// caller capturing both streams together still parses one JSON document.
pub fn cli_result_to_exit_with_json(
    args: &[String],
    json_capable: bool,
    res: CliResult<()>,
) -> ExitCode {
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Exit(code, m)) if m.is_empty() => ExitCode::from(code),
        Err(err) => {
            let emit_json = json_capable && wants_json_flag(args);
            if emit_json {
                if let CliError::NotFound(m) | CliError::Msg(m) = &err
                    && (m.contains("Broken pipe") || m.contains("The pipe is being closed"))
                {
                    return ExitCode::SUCCESS;
                }
                println!("{}", crate::error::format_json_error(&err));
            }
            cli_result_to_exit_inner(Err(err), !emit_json)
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
pub fn print_version(personality: Personality, json: bool) {
    let ver = env!("CARGO_PKG_VERSION");
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "personality": match personality {
                    Personality::Git => "git",
                    Personality::Gh => "gh",
                    Personality::Arks => "arks",
                },
                "version": ver,
            })
        );
        return;
    }
    match personality {
        Personality::Git => {
            println!("git version 2.39.5.arks.{ver}");
        }
        Personality::Gh => {
            println!("gh version 2.65.0-arks.{ver}");
        }
        Personality::Arks => {
            println!("arks version {ver}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_FLAGS: &[FlagSpec] = &[
        FlagSpec {
            long: "--force",
            short: Some('f'),
            arity: FlagArity::Bool,
            summary: "Force action",
        },
        FlagSpec {
            long: "--verbose",
            short: Some('v'),
            arity: FlagArity::Bool,
            summary: "Verbose output",
        },
        FlagSpec {
            long: "--dir",
            short: Some('d'),
            arity: FlagArity::Value("path"),
            summary: "Target directory",
        },
        FlagSpec {
            long: "--http",
            short: None,
            arity: FlagArity::OptionalValue("addr"),
            summary: "Optional HTTP listen address",
        },
    ];

    const CHILD_SUB_FLAGS: &[FlagSpec] = &[FlagSpec {
        long: "--once",
        short: None,
        arity: FlagArity::Bool,
        summary: "Run once",
    }];

    const SAMPLE_TREE: &[SubcommandMeta] = &[SubcommandMeta {
        name: "serve",
        aliases: &["s"],
        summary: "Run server",
        flags: CHILD_SUB_FLAGS,
        subcommands: &[],
    }];

    fn sample_meta(json_support: bool, preserve_short_h: bool) -> CommandMeta {
        CommandMeta {
            name: "sample",
            aliases: &[],
            layer: LayerId::Ops,
            domain: CommandDomain::Ops,
            tier: CommandTier::Core,
            personalities: ARKS_ONLY,
            umbrella_subcommand: false,
            canonical_path: "arks sample",
            json_support,
            help_mode: HelpMode::CatalogSummary,
            preserve_short_h,
            subcommands: &["serve"],
            flags: SAMPLE_FLAGS,
            completion_flags: &[],
            subcommand_tree: SAMPLE_TREE,
            strict_flags: true,
            summary: "Sample command",
            arks_summary: None,
            show_in_top_help: false,
        }
    }

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn validate_declared_flags_accepts_valid_forms_and_subcommand_chain() {
        let meta = sample_meta(true, false);
        assert!(validate_declared_flags(&meta, &sv(&["--force", "--dir", "/tmp"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["--dir=/tmp", "-fv", "--json"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["-d", "/tmp", "-h"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["-d/tmp", "--help"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["--http", "--force"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["--http", "127.0.0.1:8080"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["--http=127.0.0.1:8080"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["serve", "--once", "--force"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["s", "--once"])).is_ok());
        // Undeclared negative numbers and bare `-` remain valid values for FlagArity::Value.
        assert!(validate_declared_flags(&meta, &sv(&["--dir", "-1"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["-d", "-42"])).is_ok());
        assert!(validate_declared_flags(&meta, &sv(&["--dir", "-"])).is_ok());
        // Everything after `--` is ignored by flag validation.
        assert!(validate_declared_flags(&meta, &sv(&["--", "--unknown", "-z"])).is_ok());
    }

    #[test]
    fn validate_declared_flags_rejects_unknown_and_missing_values() {
        let meta = sample_meta(false, true);
        assert!(validate_declared_flags(&meta, &sv(&["--bogus"])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["-x"])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["-fx"])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["--dir"])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["--dir="])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["--dir", ""])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["--dir", "--force"])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["--dir", "-f"])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["--dir", "-fv"])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["-d"])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["-d", ""])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["-d", "-f"])).is_err());
        assert!(validate_declared_flags(&meta, &sv(&["--force=true"])).is_err());
        // `--once` only belongs to `serve`, not top-level `sample`.
        assert!(validate_declared_flags(&meta, &sv(&["--once"])).is_err());
        // `--json` disallowed when json_support is false.
        assert!(validate_declared_flags(&meta, &sv(&["--json"])).is_err());
        // `-h` disallowed when preserve_short_h is true and not declared.
        assert!(validate_declared_flags(&meta, &sv(&["-h"])).is_err());
    }
}
