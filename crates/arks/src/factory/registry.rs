//! Adaptive `CommandFactory`, `CommandRegistryBuilder`, and `CommandRegistry`.
//!
//! Single authoritative runtime registry assembled from composable [`CommandLayer`]
//! implementations. Provides O(1) dispatch by `(verb|alias, Personality)`, automatic
//! `arks kinetic <subcmd>` umbrella lookup, `FlagExtension` interception, and live
//! queries for `--help`, `arks help --json`, shell completions, and typo suggestions.
//!
//! Spec: `.spec/sot/arks-cli-personality-factory.sot.md` rules 23-30.

use super::alias;
use super::config_check;
use super::core::{
    Command, CommandContext, CommandLayer, CommandMeta, CommandTier, FlagExtension,
    FlagExtensionMeta, FlagSpec, HelpMode, LayerId, SubcommandMeta, cli_result_to_exit_with_json,
    print_version, short_flag_static, validate_declared_flags, wants_help_flag,
};
use super::exit_code::{ExitClass, ExitCodePolicy};
use super::git_dispatch;
use super::global_opts::{GlobalOptions, GlobalParseAction, parse_global_options};
use super::help_render;
use super::layers::default_layers;
use super::overlap;
use super::personality::{Personality, resolve_personality};
use super::work_tree_check;
use crate::error::{CliError, CliResult};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::process::ExitCode;
use std::sync::OnceLock;

/// Multi-level shell completion entry derived live from [`CommandRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionEntry {
    pub name: &'static str,
    pub subcommands: Vec<&'static str>,
    pub flags: Vec<&'static str>,
}

fn collect_flag_specs(flags: &[FlagSpec], out: &mut BTreeSet<&'static str>) {
    for f in flags {
        if let Some(long) = f.normalized_long() {
            out.insert(long);
        }
        if let Some(short) = f.short
            && let Some(tok) = short_flag_static(short)
        {
            out.insert(tok);
        }
    }
}

fn collect_subcommand_tree_flags(nodes: &[SubcommandMeta], out: &mut BTreeSet<&'static str>) {
    for node in nodes {
        collect_flag_specs(node.flags, out);
        collect_subcommand_tree_flags(node.subcommands, out);
    }
}

/// Fluent builder used by [`CommandLayer::register`] and [`CommandFactory`] to compose a [`CommandRegistry`].
#[derive(Default)]
pub struct CommandRegistryBuilder {
    commands: Vec<Box<dyn Command>>,
    extensions: Vec<Box<dyn FlagExtension>>,
    layers: Vec<Box<dyn CommandLayer>>,
    index: HashMap<(&'static str, Personality), usize>,
    umbrella_index: HashMap<&'static str, usize>,
}

impl CommandRegistryBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a single [`Command`] (indexes its canonical name, all aliases, all
    /// declared personalities, and optional `arks kinetic <subcmd>` umbrella slot).
    pub fn register_command<C: Command + 'static>(&mut self, command: C) -> &mut Self {
        let idx = self.commands.len();
        let meta = *command.meta();
        for &p in meta.personalities {
            self.index.entry((meta.name, p)).or_insert(idx);
            for &alias in meta.aliases {
                self.index.entry((alias, p)).or_insert(idx);
            }
        }
        if meta.umbrella_subcommand {
            self.umbrella_index.entry(meta.name).or_insert(idx);
            for &alias in meta.aliases {
                self.umbrella_index.entry(alias).or_insert(idx);
            }
        }
        self.commands.push(Box::new(command));
        self
    }

    /// Register a personality-scoped [`FlagExtension`] interceptor.
    pub fn register_flag_extension<E: FlagExtension + 'static>(&mut self, ext: E) -> &mut Self {
        self.extensions.push(Box::new(ext));
        self
    }

    /// Register an entire [`CommandLayer`], invoking its declarative registrations and
    /// preserving it in priority order for optional fallback dispatch.
    pub fn with_layer(&mut self, layer: Box<dyn CommandLayer>) -> &mut Self {
        layer.register(self);
        self.layers.push(layer);
        self
    }

    /// Finalize into an immutable [`CommandRegistry`].
    pub fn build(self) -> CommandRegistry {
        CommandRegistry {
            commands: self.commands,
            extensions: self.extensions,
            layers: self.layers,
            index: self.index,
            umbrella_index: self.umbrella_index,
        }
    }
}

/// Factory that constructs the default or custom-composed [`CommandRegistry`].
pub struct CommandFactory;

impl CommandFactory {
    /// Assemble the default production CLI registry from all standard [`CommandLayer`]s.
    pub fn build_default() -> CommandRegistry {
        Self::from_layers(default_layers())
    }

    /// Assemble a custom registry from any ordered list of [`CommandLayer`]s.
    pub fn from_layers(layers: Vec<Box<dyn CommandLayer>>) -> CommandRegistry {
        let mut builder = CommandRegistryBuilder::new();
        for layer in layers {
            builder.with_layer(layer);
        }
        builder.build()
    }
}

/// Immutable, thread-safe central CLI command registry and dispatcher.
pub struct CommandRegistry {
    commands: Vec<Box<dyn Command>>,
    extensions: Vec<Box<dyn FlagExtension>>,
    layers: Vec<Box<dyn CommandLayer>>,
    index: HashMap<(&'static str, Personality), usize>,
    umbrella_index: HashMap<&'static str, usize>,
}

impl CommandRegistry {
    /// Resolve a command by exact name or alias for the active personality (O(1)).
    pub fn resolve(&self, personality: Personality, name: &str) -> Option<&dyn Command> {
        let &idx = self.index.get(&(name, personality))?;
        self.commands.get(idx).map(|c| c.as_ref())
    }

    /// Resolve a subcommand exposed under the canonical `arks kinetic <subcmd>` umbrella (O(1)).
    pub fn resolve_umbrella(&self, name: &str) -> Option<&dyn Command> {
        let &idx = self.umbrella_index.get(name)?;
        self.commands.get(idx).map(|c| c.as_ref())
    }

    /// Query which layer owns `(name, personality)` if explicitly registered.
    pub fn layer_of(&self, name: &str, personality: Personality) -> Option<LayerId> {
        self.resolve(personality, name).map(|c| c.meta().layer)
    }

    /// Find the first registered [`FlagExtension`] matching `(personality, cmd, args)`.
    pub fn find_flag_extension(
        &self,
        personality: Personality,
        cmd: &str,
        args: &[String],
    ) -> Option<&dyn FlagExtension> {
        self.extensions.iter().find_map(|ext| {
            let meta = ext.meta();
            if meta.target_command == cmd
                && meta.personalities.contains(&personality)
                && ext.matches(args)
            {
                Some(ext.as_ref())
            } else {
                None
            }
        })
    }

    /// Iterate all command descriptors registered for `personality` in registration order.
    pub fn commands_for(&self, personality: Personality) -> impl Iterator<Item = &CommandMeta> {
        self.commands
            .iter()
            .map(|c| c.meta())
            .filter(move |m| m.supports_personality(personality))
    }

    /// Iterate all command descriptors exposed under `arks kinetic <subcmd>`.
    pub fn umbrella_commands(&self) -> impl Iterator<Item = &CommandMeta> {
        self.commands
            .iter()
            .map(|c| c.meta())
            .filter(|m| m.umbrella_subcommand)
    }

    /// Iterate registered layer IDs in composition order.
    pub fn layer_ids(&self) -> impl Iterator<Item = LayerId> + '_ {
        self.layers.iter().map(|l| l.id())
    }

    /// Iterate all flag extension descriptors registered for `personality`.
    pub fn extensions_for(
        &self,
        personality: Personality,
    ) -> impl Iterator<Item = &FlagExtensionMeta> {
        self.extensions
            .iter()
            .map(|e| e.meta())
            .filter(move |m| m.personalities.contains(&personality))
    }

    /// Sorted, deduplicated list of all registered command names and aliases for `personality`
    /// (live SSOT feeding `arks completion`).
    #[allow(dead_code)]
    pub fn completion_names(&self, personality: Personality) -> Vec<&'static str> {
        let mut names = BTreeSet::new();
        for meta in self.commands_for(personality) {
            names.insert(meta.name);
            for &alias in meta.aliases {
                names.insert(alias);
            }
        }
        names.into_iter().collect()
    }

    /// Multi-level shell completion tree deriving level-1 commands/aliases,
    /// level-2 subcommands (including `arks kinetic` umbrella commands, recursive
    /// `subcommand_tree`, and `subcommands`), and per-command flags (including
    /// `FlagSpec` longs/shorts, `HUB_COMMAND_CATALOG` flags, and `FlagExtension`s).
    pub fn completion_tree(&self, personality: Personality) -> Vec<CompletionEntry> {
        let mut by_name: BTreeMap<&'static str, (BTreeSet<&'static str>, BTreeSet<&'static str>)> =
            BTreeMap::new();

        for meta in self.commands_for(personality) {
            let mut subs = BTreeSet::new();
            for &sub in meta.subcommands {
                subs.insert(sub);
            }
            for node in meta.subcommand_tree {
                subs.insert(node.name);
                for &alias in node.aliases {
                    subs.insert(alias);
                }
            }
            if meta.tier == CommandTier::Umbrella || meta.name == "kinetic" {
                for umb in self.umbrella_commands() {
                    subs.insert(umb.name);
                    for &alias in umb.aliases {
                        subs.insert(alias);
                    }
                }
            }

            let mut flags = BTreeSet::new();
            flags.insert("--help");
            if !meta.preserve_short_h {
                flags.insert("-h");
            }
            if meta.json_support {
                flags.insert("--json");
            }
            collect_flag_specs(meta.flags, &mut flags);
            collect_subcommand_tree_flags(meta.subcommand_tree, &mut flags);
            for &raw_flag in meta.completion_flags {
                flags.insert(raw_flag);
            }
            for ext in self
                .extensions_for(personality)
                .filter(|e| e.target_command == meta.name)
            {
                for tok in ext.flag_syntax.split_whitespace() {
                    if tok.starts_with('-') {
                        flags.insert(tok);
                    }
                }
            }

            for &cmd_name in std::iter::once(&meta.name).chain(meta.aliases.iter()) {
                let entry = by_name.entry(cmd_name).or_default();
                entry.0.extend(subs.iter().copied());
                entry.1.extend(flags.iter().copied());
            }
        }

        by_name
            .into_iter()
            .map(|(name, (subs, flags))| CompletionEntry {
                name,
                subcommands: subs.into_iter().collect(),
                flags: flags.into_iter().collect(),
            })
            .collect()
    }

    /// Suggest up to 3 closest command names registered for `personality` (live SSOT feeding
    /// `Did you mean?` diagnostics).
    pub fn suggest_similar(&self, personality: Personality, unknown: &str) -> Vec<&'static str> {
        let q = unknown.trim().to_ascii_lowercase();
        if q.is_empty() || q.len() > 40 {
            return Vec::new();
        }
        let mut seen = BTreeSet::new();
        let mut scored: Vec<(usize, &'static str)> = Vec::new();
        for meta in self.commands_for(personality) {
            for &cand in std::iter::once(&meta.name).chain(meta.aliases.iter()) {
                if !seen.insert(cand) {
                    continue;
                }
                let d = crate::cmd::ergonomics::levenshtein(&q, cand);
                let max_d = if cand.len() <= 3 { 1 } else { 2 };
                if d <= max_d || (q.len() >= 3 && cand.starts_with(&q)) {
                    scored.push((d, cand));
                }
            }
        }
        if matches!(personality, Personality::Arks | Personality::Git)
            && self.layers.iter().any(|l| l.id() == LayerId::Git)
        {
            for cand in git_dispatch::known_git_leaf_names() {
                let is_refused = git_dispatch::GIT_LEAF_CATALOG.iter().any(|m| {
                    m.category == "external-refuse" && (m.name == cand || m.aliases.contains(&cand))
                });
                if is_refused || !seen.insert(cand) {
                    continue;
                }
                let d = crate::cmd::ergonomics::levenshtein(&q, cand);
                let max_d = if cand.len() <= 3 { 1 } else { 2 };
                if d <= max_d || (q.len() >= 3 && cand.starts_with(&q)) {
                    scored.push((d, cand));
                }
            }
        }
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        scored.truncate(3);
        scored.into_iter().map(|(_, name)| name).collect()
    }

    /// Dispatch a parsed command invocation through the registry.
    #[allow(dead_code)]
    pub fn dispatch(&self, personality: Personality, raw_args: Vec<String>) -> ExitCode {
        match self.parse_expanding_aliases(personality, raw_args) {
            GlobalParseAction::PrintHelp => {
                help_render::print_top_help(self, personality);
                ExitCode::SUCCESS
            }
            GlobalParseAction::PrintVersion { json } => {
                print_version(personality, json);
                ExitCode::SUCCESS
            }
            GlobalParseAction::Print(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            GlobalParseAction::Exit(code) => code,
            GlobalParseAction::Dispatch { cmd, args, opts } => {
                self.dispatch_command(personality, &cmd, &args, &opts)
            }
        }
    }

    /// The global options, and the checks of the configuration and of the work tree that the
    /// command needs.
    fn parse_checked(&self, personality: Personality, raw_args: Vec<String>) -> GlobalParseAction {
        let action = parse_global_options(personality, raw_args);
        work_tree_check::checked(personality, config_check::checked(personality, action))
    }

    /// Parse the global options and expand `alias.*` names until the command
    /// word is a command (or not an alias). A `!` alias runs here and comes
    /// back as its exit code.
    pub fn parse_expanding_aliases(
        &self,
        personality: Personality,
        mut raw_args: Vec<String>,
    ) -> GlobalParseAction {
        // Alias names already expanded in this invocation (loop detection).
        let mut expanded: Vec<String> = Vec::new();
        loop {
            let (cmd, args, opts) = match self.parse_checked(personality, raw_args) {
                GlobalParseAction::Dispatch { cmd, args, opts } => (cmd, args, opts),
                other => return other,
            };
            let value = match self.alias_value(personality, &cmd) {
                Ok(Some(value)) => value,
                Ok(None) => match expanded.first() {
                    Some(name) if !self.is_command_name(personality, &cmd) => {
                        return GlobalParseAction::Exit(alias::leads_nowhere(name, &cmd));
                    }
                    _ => return GlobalParseAction::Dispatch { cmd, args, opts },
                },
                Err(error) => {
                    eprintln!("{error}");
                    return GlobalParseAction::Exit(ExitCode::from(128));
                }
            };
            if args.first().is_some_and(|a| a == "--help") {
                match self.help_of_alias(personality, &cmd, &value) {
                    Ok(words) => {
                        raw_args = words;
                        continue;
                    }
                    Err(code) => return GlobalParseAction::Exit(code),
                }
            }
            if matches!(args.as_slice(), [only] if only == "-h") {
                eprintln!("{}", alias::described(&cmd, &value));
            }
            match alias::parse(&cmd, &value) {
                Err(msg) => {
                    eprintln!("fatal: {msg}");
                    return GlobalParseAction::Exit(ExitCode::from(128));
                }
                Ok(alias::Alias::Shell(command)) => {
                    return GlobalParseAction::Exit(alias::run_shell(&cmd, &command, &args));
                }
                Ok(alias::Alias::Words(mut words)) => {
                    let name = expanded.first().unwrap_or(&cmd);
                    let command = match alias::command_word(name, &cmd, &words) {
                        Ok(command) => command,
                        Err(code) => return GlobalParseAction::Exit(code),
                    };
                    if *command == cmd {
                        eprintln!("fatal: recursive alias: {cmd}");
                        return GlobalParseAction::Exit(ExitCode::from(128));
                    }
                    if expanded.contains(&cmd) {
                        // Git marks where the loop is entered and where it closes.
                        let last = expanded.len() - 1;
                        let chain: Vec<String> = expanded
                            .iter()
                            .enumerate()
                            .map(|(i, name)| {
                                let enter = if *name == cmd { " <==" } else { "" };
                                let close = if i == last { " ==>" } else { "" };
                                format!("  {name}{enter}{close}")
                            })
                            .collect();
                        eprintln!(
                            "fatal: alias loop detected: expansion of '{}' does not terminate:\n{}",
                            expanded[0],
                            chain.join("\n")
                        );
                        return GlobalParseAction::Exit(ExitCode::from(128));
                    }
                    expanded.push(cmd);
                    words.extend(args);
                    raw_args = words;
                }
            }
        }
    }

    /// The value of the alias `name`; a command always wins over an alias of the same name.
    pub fn alias_value(&self, personality: Personality, name: &str) -> CliResult<Option<String>> {
        if self.is_command_name(personality, name) {
            return Ok(None);
        }
        alias::value_of(name)
    }

    /// `<alias> --help`: the help of the command that the alias begins with.
    fn help_of_alias(
        &self,
        personality: Personality,
        name: &str,
        value: &str,
    ) -> Result<Vec<String>, ExitCode> {
        let words = alias::help_words(name, value)?;
        let Some(first) = words.into_iter().next() else {
            return Ok(vec!["help".into()]);
        };
        if self.is_command_name(personality, &first) {
            return Ok(vec!["help".into(), first]);
        }
        // git leaves this to `man`, which ends with 16.
        eprintln!("No manual entry for git{first}");
        Err(ExitCode::from(16))
    }

    /// Whether `name` is a command of this personality or of the Git matrix.
    fn is_command_name(&self, personality: Personality, name: &str) -> bool {
        self.resolve(personality, name).is_some()
            || git_dispatch::known_git_leaf_names().any(|n| n == name)
    }

    fn dispatch_command(
        &self,
        personality: Personality,
        cmd: &str,
        args: &[String],
        opts: &GlobalOptions,
    ) -> ExitCode {
        struct AtOpResetGuard;
        impl Drop for AtOpResetGuard {
            fn drop(&mut self) {
                crate::cmd::kinetic::set_at_op_override(None);
            }
        }
        crate::cmd::kinetic::set_at_op_override(opts.at_op.clone());
        let _at_op_guard = AtOpResetGuard;

        if let Some(ref at_op) = opts.at_op {
            let is_flag_ext = self.find_flag_extension(personality, cmd, args).is_some();
            if matches!(cmd, "log" | "show" | "diff" | "status")
                && !is_flag_ext
                && !wants_help_flag(args, false)
            {
                return cli_result_to_exit_with_json(
                    args,
                    false,
                    crate::cmd::kinetic::dispatch_at_op_classic(cmd, args, at_op),
                );
            }
            if !is_read_only_at_op_invocation(cmd, args) {
                let json_capable = self
                    .resolve(personality, cmd)
                    .map(|c| c.meta().json_support)
                    .unwrap_or(false);
                return cli_result_to_exit_with_json(
                    args,
                    json_capable,
                    Err(CliError::Usage(format!(
                        "`--at-op` is read-only and cannot be used with `{cmd}`"
                    ))),
                );
            }
        }

        if let Ok(cwd) = std::env::current_dir()
            && let Err(err) = crate::cmd::policy::enforce_active_policy(cmd, args, &cwd)
        {
            let json_capable = self
                .resolve(personality, cmd)
                .map(|c| c.meta().json_support)
                .unwrap_or(false);
            return cli_result_to_exit_with_json(args, json_capable, Err(err));
        }

        let ctx = CommandContext {
            personality,
            invoked_as: cmd,
            via_umbrella: false,
            global_opts: opts,
            registry: self,
        };

        // 1. Adaptive personality-scoped flag extensions (e.g. `init --kinetic`, `push --onto`).
        if let Some(ext) = self.find_flag_extension(personality, cmd, args) {
            return ext.execute(&ctx, args);
        }

        // 2. Direct O(1) lookup in the registered command table.
        if let Some(command) = self.resolve(personality, cmd) {
            let meta = command.meta();
            let delegate_repo_forge_help = meta.name == "repo"
                && (personality == Personality::Gh
                    || args
                        .iter()
                        .find(|a| !a.starts_with('-'))
                        .is_some_and(|sub| !matches!(sub.as_str(), "info" | "structure")));
            let options = match meta.name {
                "config" if personality != Personality::Gh => overlap::config_options(args),
                _ => args,
            };
            if meta.help_mode == HelpMode::CatalogSummary
                && !delegate_repo_forge_help
                && wants_help_flag(options, meta.preserve_short_h)
            {
                help_render::print_subcommand_help(personality, meta);
                return ExitCode::SUCCESS;
            }
            if meta.strict_flags
                && let Err(err) = validate_declared_flags(meta, args)
            {
                return cli_result_to_exit_with_json(args, meta.json_support, Err(err));
            }
            return command.execute(&ctx, args);
        }

        // 3. Ordered layer fallback dispatch (peer-isolation errors + 185-command Git matrix).
        for layer in &self.layers {
            if let Some(code) = layer.fallback_dispatch(&ctx, cmd, args) {
                return code;
            }
        }

        eprintln!("error: unknown command `{cmd}`");
        ExitCodePolicy::from_class(ExitClass::StubOrUsage)
    }
}

fn is_read_only_at_op_invocation(cmd: &str, args: &[String]) -> bool {
    if wants_help_flag(args, false) {
        return true;
    }
    let first_sub = args.first().map(String::as_str);
    match cmd {
        "sl" => !args.iter().any(|a| a == "--snapshot"),
        "revset" | "help" | "version" | "log" | "show" | "diff" | "status" => true,
        "conflict" => matches!(first_sub, None | Some("list" | "inspect" | "help")),
        "op" => matches!(first_sub, None | Some("log" | "help")),
        "kinetic" => match first_sub {
            None | Some("status" | "help" | "revset") => true,
            Some("sl") => !args.iter().any(|a| a == "--snapshot"),
            Some("conflict") => matches!(
                args.get(1).map(String::as_str),
                None | Some("list" | "inspect" | "help")
            ),
            Some("op") => matches!(args.get(1).map(String::as_str), None | Some("log" | "help")),
            _ => false,
        },
        _ => false,
    }
}

static DEFAULT_REGISTRY: OnceLock<CommandRegistry> = OnceLock::new();

/// Process-wide singleton [`CommandRegistry`] built once via [`CommandFactory::build_default`].
pub fn default_registry() -> &'static CommandRegistry {
    DEFAULT_REGISTRY.get_or_init(CommandFactory::build_default)
}

/// Verified pure classic Git leaves with no `FlagExtension`, no `OverlapLayer`,
/// no `KineticLayer` split, and no `OpsLayer`/`ForgeClientLayer` override.
/// Direct dispatch skips initializing the full `DEFAULT_REGISTRY`.
#[inline]
fn is_fast_path_git_leaf(cmd: &str) -> bool {
    matches!(
        cmd,
        "show"
            | "blame"
            | "repack"
            | "rev-list"
            | "diff"
            | "diff-tree"
            | "cat-file"
            | "ls-files"
            | "ls-tree"
            | "grep"
            | "fsck"
            | "pack-objects"
            | "rev-parse"
            | "multi-pack-index"
            | "sparse-checkout"
            | "diff-files"
            | "diff-index"
            | "write-tree"
            | "read-tree"
            | "update-index"
            | "hash-object"
    )
}

fn run_fast_git_leaf(personality: Personality, cmd: &str, args: &[String]) -> ExitCode {
    match git_dispatch::dispatch_git_leaf(cmd, args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Exit(code, m)) => {
            if !m.is_empty() {
                eprintln!("{m}");
            }
            if (m.contains("not a git command") || m.contains("unknown command"))
                && !m.contains("most similar")
            {
                let suggestions = default_registry().suggest_similar(personality, cmd);
                if !suggestions.is_empty() {
                    eprintln!("\nThe most similar command is");
                    for s in suggestions {
                        eprintln!("\t{s}");
                    }
                }
            }
            ExitCode::from(code)
        }
        Err(e) => {
            let msg = e.to_string();
            eprintln!("error: {msg}");
            if (msg.contains("not a git command")
                || msg.contains("unknown command")
                || msg.contains("command not implemented"))
                && !msg.contains("most similar")
            {
                let suggestions = default_registry().suggest_similar(personality, cmd);
                if !suggestions.is_empty() {
                    eprintln!("\nThe most similar command is");
                    for s in suggestions {
                        eprintln!("\t{s}");
                    }
                }
            }
            ExitCode::from(ExitClass::GenericFailure as u8)
        }
    }
}

fn can_fast_path_git_invocation(personality: Personality, cmd: &str, args: &[String]) -> bool {
    if !matches!(personality, Personality::Git | Personality::Arks) {
        return false;
    }
    if wants_help_flag(args, matches!(cmd, "grep" | "show-ref")) {
        return false;
    }
    if is_fast_path_git_leaf(cmd) {
        return true;
    }
    if cmd == "log" {
        return personality == Personality::Git
            || !args
                .iter()
                .any(|a| matches!(a.as_str(), "--smart" | "-r" | "--revset"));
    }
    false
}

/// Top-level CLI entry point invoked by `main.rs`.
pub fn dispatch_argv() -> ExitCode {
    let argv0 = env::args_os()
        .next()
        .map(|a| a.to_string_lossy().into_owned());
    let personality = match resolve_personality(argv0.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCodePolicy::from_class(ExitClass::StubOrUsage);
        }
    };
    arks_hub::set_gh_faithful_exit(personality == Personality::Gh);

    let raw_args = match crate::cmd::other_names::arguments() {
        Ok(args) => args,
        Err(why) => return crate::factory::core::cli_result_to_exit(Err(why)),
    };
    match default_registry().parse_expanding_aliases(personality, raw_args) {
        GlobalParseAction::PrintHelp => {
            help_render::print_top_help(default_registry(), personality);
            ExitCode::SUCCESS
        }
        GlobalParseAction::PrintVersion { json } => {
            print_version(personality, json);
            ExitCode::SUCCESS
        }
        GlobalParseAction::Print(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        GlobalParseAction::Exit(code) => code,
        GlobalParseAction::Dispatch { cmd, args, opts } => {
            let git_verb = crate::cmd::kinetic::git_verb_journal::GitVerbJournal::begin(
                personality == Personality::Arks && opts.at_op.is_none(),
                &cmd,
            );
            let code =
                if opts.at_op.is_none() && can_fast_path_git_invocation(personality, &cmd, &args) {
                    run_fast_git_leaf(personality, &cmd, &args)
                } else {
                    default_registry().dispatch_command(personality, &cmd, &args, &opts)
                };
            if code == ExitCode::SUCCESS {
                git_verb.finish();
            }
            crate::gap_log::maybe_record_failure(&cmd, &args, code);
            code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::factory::core::{
        ARKS_ONLY, CommandDomain, CommandTier, FlagExtensionMeta, FnCommand, FnFlagExtension,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CustomDemoLayer {
        hits: Arc<AtomicUsize>,
        umbrella_hits: Arc<AtomicUsize>,
        ext_hits: Arc<AtomicUsize>,
    }

    impl CommandLayer for CustomDemoLayer {
        fn id(&self) -> LayerId {
            LayerId::Kinetic
        }

        fn register(&self, builder: &mut CommandRegistryBuilder) {
            let hits = Arc::clone(&self.hits);
            let umbrella_hits = Arc::clone(&self.umbrella_hits);
            builder.register_command(FnCommand::new(
                CommandMeta {
                    name: "sync-stack",
                    aliases: &["ss"],
                    layer: LayerId::Kinetic,
                    domain: CommandDomain::KineticDaily,
                    tier: CommandTier::Tier1Shortcut,
                    personalities: ARKS_ONLY,
                    umbrella_subcommand: true,
                    canonical_path: "arks kinetic sync-stack",
                    json_support: true,
                    help_mode: HelpMode::Delegated,
                    preserve_short_h: false,
                    subcommands: &["all", "dry-run"],
                    flags: &[],
                    completion_flags: &[],
                    subcommand_tree: &[],
                    strict_flags: true,
                    summary: "Adaptive demo command registered via custom layer",
                    arks_summary: None,
                    show_in_top_help: true,
                },
                move |ctx, _args| {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if ctx.via_umbrella {
                        umbrella_hits.fetch_add(1, Ordering::SeqCst);
                    }
                    ExitCode::SUCCESS
                },
            ));

            let ext_hits = Arc::clone(&self.ext_hits);
            builder.register_flag_extension(FnFlagExtension::new(
                FlagExtensionMeta {
                    target_command: "commit",
                    flag_syntax: "arks commit --adaptive-demo",
                    personalities: ARKS_ONLY,
                    summary: "Demo adaptive flag extension",
                },
                |args| args.iter().any(|a| a == "--adaptive-demo"),
                move |_ctx, _args| {
                    ext_hits.fetch_add(1, Ordering::SeqCst);
                    ExitCode::SUCCESS
                },
            ));
        }
    }

    #[test]
    fn adaptive_single_registration_wires_dispatch_umbrella_help_completions_and_typos() {
        let hits = Arc::new(AtomicUsize::new(0));
        let umbrella_hits = Arc::new(AtomicUsize::new(0));
        let ext_hits = Arc::new(AtomicUsize::new(0));

        let reg = CommandFactory::from_layers(vec![Box::new(CustomDemoLayer {
            hits: Arc::clone(&hits),
            umbrella_hits: Arc::clone(&umbrella_hits),
            ext_hits: Arc::clone(&ext_hits),
        })]);

        // 1. Direct & alias resolution under `arks`, strict isolation under `git`/`gh`.
        assert!(reg.resolve(Personality::Arks, "sync-stack").is_some());
        assert!(reg.resolve(Personality::Arks, "ss").is_some());
        assert!(reg.resolve(Personality::Git, "sync-stack").is_none());
        assert!(reg.resolve(Personality::Gh, "sync-stack").is_none());

        // 2. Umbrella auto-discovery (`arks kinetic sync-stack` and `arks kinetic ss`).
        let umb = reg.resolve_umbrella("sync-stack").expect("umbrella lookup");
        let umb_alias = reg.resolve_umbrella("ss").expect("umbrella alias lookup");
        assert_eq!(umb.meta().name, "sync-stack");
        assert_eq!(umb_alias.meta().name, "sync-stack");

        // 3. Direct dispatch & umbrella dispatch update context accurately.
        assert_eq!(
            reg.dispatch(Personality::Arks, vec!["ss".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(umbrella_hits.load(Ordering::SeqCst), 0);

        let opts = GlobalOptions::default();
        let ctx = CommandContext {
            personality: Personality::Arks,
            invoked_as: "ss",
            via_umbrella: true,
            global_opts: &opts,
            registry: &reg,
        };
        assert_eq!(umb_alias.execute(&ctx, &[]), ExitCode::SUCCESS);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(umbrella_hits.load(Ordering::SeqCst), 1);

        // 4. Adaptive FlagExtension fires under `arks` and stays inactive under `git`.
        assert_eq!(
            reg.dispatch(
                Personality::Arks,
                vec!["commit".into(), "--adaptive-demo".into()]
            ),
            ExitCode::SUCCESS
        );
        assert_eq!(ext_hits.load(Ordering::SeqCst), 1);
        assert!(
            reg.find_flag_extension(Personality::Git, "commit", &["--adaptive-demo".into()])
                .is_none()
        );

        // 5. Completions, typo suggestions, top help, kinetic help, and help --json derive live.
        let arks_completions = reg.completion_names(Personality::Arks);
        assert!(arks_completions.contains(&"sync-stack"));
        assert!(arks_completions.contains(&"ss"));
        assert!(
            !reg.completion_names(Personality::Git)
                .contains(&"sync-stack")
        );

        let typos = reg.suggest_similar(Personality::Arks, "sync-stak");
        assert!(typos.contains(&"sync-stack"));
        assert!(
            reg.suggest_similar(Personality::Git, "sync-stak")
                .is_empty()
        );

        let top_help = help_render::render_top_help(&reg, Personality::Arks);
        assert!(top_help.contains("sync-stack"));
        assert!(top_help.contains("commit --adaptive-demo"));

        let kinetic_help = help_render::render_kinetic_help(&reg);
        assert!(kinetic_help.contains("sync-stack"));
        assert!(kinetic_help.contains("arks commit --adaptive-demo"));

        let json_str = help_render::render_help_json(&reg, Personality::Arks).expect("json");
        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid json");
        assert_eq!(parsed["schema"], "arks-cli-help/v1");
        assert_eq!(parsed["commands"][0]["name"], "sync-stack");
        assert_eq!(parsed["commands"][0]["umbrella_subcommand"], true);
        assert_eq!(
            parsed["flag_extensions"][0]["flag_syntax"],
            "arks commit --adaptive-demo"
        );
    }

    #[test]
    fn default_factory_enforces_personality_isolation_and_umbrella_completeness() {
        let reg = CommandFactory::build_default();

        // Every Kinetic Tier-1 verb is reachable both flat and via umbrella, and hidden from git/gh.
        for verb in [
            "sl",
            "draft",
            "next",
            "prev",
            "amend",
            "absorb",
            "split",
            "fold",
            "compose",
            "converge",
            "undo",
            "redo",
            "op",
            "conflict",
            "revset",
            "stack",
            "history",
            "ui",
            "workspace",
            "ws",
            "sandbox",
            "swarm",
            "fabric",
            "lease",
        ] {
            assert!(
                reg.resolve(Personality::Arks, verb).is_some(),
                "arks missing {verb}"
            );
            assert!(
                reg.resolve_umbrella(verb).is_some(),
                "umbrella missing {verb}"
            );
            assert!(
                reg.resolve(Personality::Gh, verb).is_none(),
                "gh leaked {verb}"
            );
            if !matches!(verb, "lease" | "history") {
                assert!(
                    reg.resolve(Personality::Git, verb).is_none(),
                    "git leaked {verb}"
                );
            }
        }

        // `lease` maps to KineticLayer (unified) under `arks` and GitPorcelainLayer (v1) under `git`.
        assert_eq!(
            reg.layer_of("lease", Personality::Arks),
            Some(LayerId::Kinetic)
        );
        assert_eq!(reg.layer_of("lease", Personality::Git), Some(LayerId::Git));
        assert_eq!(reg.layer_of("lease", Personality::Gh), None);

        // `history` maps to KineticLayer (unified) under `arks`, GitPorcelainLayer (v1) under `git`,
        // and is hidden under `gh`.
        assert_eq!(
            reg.layer_of("history", Personality::Arks),
            Some(LayerId::Kinetic)
        );
        assert_eq!(
            reg.layer_of("history", Personality::Git),
            Some(LayerId::Git)
        );
        assert_eq!(reg.layer_of("history", Personality::Gh), None);

        // `completion` maps to OpsLayer under `arks` and ForgeClientLayer under `gh`.
        assert_eq!(
            reg.layer_of("completion", Personality::Arks),
            Some(LayerId::Ops)
        );
        assert_eq!(
            reg.layer_of("completion", Personality::Gh),
            Some(LayerId::Forge)
        );
    }

    #[test]
    fn fast_path_git_leaves_match_registry_isolation_and_no_overrides() {
        let reg = CommandFactory::build_default();
        let fast_leaves = [
            "show",
            "blame",
            "repack",
            "rev-list",
            "diff",
            "diff-tree",
            "cat-file",
            "ls-files",
            "ls-tree",
            "grep",
            "fsck",
            "pack-objects",
            "rev-parse",
            "multi-pack-index",
            "sparse-checkout",
            "diff-files",
            "diff-index",
            "write-tree",
            "read-tree",
            "update-index",
            "hash-object",
        ];

        for leaf in fast_leaves {
            assert!(is_fast_path_git_leaf(leaf), "expected fast path for {leaf}");
            for p in [Personality::Arks, Personality::Git] {
                if let Some(cmd) = reg.resolve(p, leaf) {
                    assert_eq!(
                        cmd.meta().layer,
                        LayerId::Git,
                        "{leaf} under {p:?} must be owned exclusively by LayerId::Git"
                    );
                    assert_eq!(
                        cmd.meta().help_mode,
                        HelpMode::CatalogSummary,
                        "{leaf} under {p:?} must use CatalogSummary help mode"
                    );
                    assert_eq!(
                        cmd.meta().preserve_short_h,
                        matches!(leaf, "grep" | "show-ref"),
                        "{leaf} preserve_short_h mismatch"
                    );
                }
                assert!(
                    !reg.extensions_for(p).any(|e| e.target_command == leaf),
                    "{leaf} under {p:?} must not have any registered FlagExtension"
                );
            }
            assert!(
                reg.resolve(Personality::Gh, leaf).is_none(),
                "{leaf} must remain hidden under gh personality"
            );
        }

        // Commands with FlagExtensions, OverlapLayer, KineticLayer, OpsLayer, or ServeLayer
        // must never bypass the registry.
        for non_fast in [
            "init",
            "clone",
            "push",
            "log",
            "status",
            "config",
            "repo",
            "lease",
            "history",
            "sl",
            "draft",
            "serve",
            "daemon",
            "help",
            "version",
            "completion",
            "pr",
            "issue",
            "hub",
            "agent",
        ] {
            assert!(
                !is_fast_path_git_leaf(non_fast),
                "{non_fast} must NOT be on the zero-registry fast path"
            );
        }

        // `log` uses a conditional fast path that MUST match its exact FlagExtensions.
        let log_exts: Vec<&str> = reg
            .extensions_for(Personality::Arks)
            .filter(|e| e.target_command == "log")
            .map(|e| e.flag_syntax)
            .collect();
        assert_eq!(log_exts, vec!["arks log --smart", "arks log -r <revset>"]);
        assert!(
            !reg.extensions_for(Personality::Git)
                .any(|e| e.target_command == "log"),
            "log under git personality must have no FlagExtensions"
        );
        assert!(can_fast_path_git_invocation(
            Personality::Arks,
            "log",
            &["--oneline".into()]
        ));
        assert!(!can_fast_path_git_invocation(
            Personality::Arks,
            "log",
            &["--smart".into()]
        ));
        assert!(!can_fast_path_git_invocation(
            Personality::Arks,
            "log",
            &["-r".into(), "all()".into()]
        ));
        assert!(!can_fast_path_git_invocation(
            Personality::Arks,
            "log",
            &["--revset".into(), "all()".into()]
        ));
        assert!(!can_fast_path_git_invocation(
            Personality::Arks,
            "log",
            &["--help".into()]
        ));
        assert!(can_fast_path_git_invocation(
            Personality::Git,
            "log",
            &["--smart".into()]
        ));
    }

    #[test]
    fn default_registry_completion_tree_and_strict_flags() {
        let reg = CommandFactory::build_default();
        let tree = reg.completion_tree(Personality::Arks);
        let find = |name: &str| {
            tree.iter()
                .find(|e| e.name == name)
                .unwrap_or_else(|| panic!("completion_tree missing `{name}`"))
        };

        let ws = find("ws");
        assert!(ws.subcommands.contains(&"spawn"));
        assert!(ws.subcommands.contains(&"list"));
        assert!(ws.flags.contains(&"--json"));
        assert!(ws.flags.contains(&"--in-memory"));

        let pr = find("pr");
        assert!(pr.subcommands.contains(&"list"));
        assert!(pr.subcommands.contains(&"create"));
        assert!(pr.flags.contains(&"--repo"));
        assert!(pr.flags.contains(&"--draft"));

        let kinetic = find("kinetic");
        assert!(kinetic.subcommands.contains(&"enable"));
        assert!(kinetic.subcommands.contains(&"sl"));
        assert!(kinetic.subcommands.contains(&"draft"));
        assert!(kinetic.subcommands.contains(&"ws"));

        let completion = find("completion");
        for sh in ["bash", "zsh", "fish", "powershell"] {
            assert!(completion.subcommands.contains(&sh));
        }
        assert!(completion.flags.contains(&"--install"));
        assert!(completion.flags.contains(&"--dest"));

        let doctor = find("doctor");
        assert!(doctor.flags.contains(&"--json"));
        assert!(doctor.flags.contains(&"--fix"));
        assert!(doctor.flags.contains(&"--self-host"));

        // `strict_flags` rejects unknown options with exit code 2 without reaching handlers.
        assert_eq!(
            reg.dispatch(Personality::Arks, vec!["doctor".into(), "--bogus".into()]),
            ExitCode::from(2)
        );
        assert_eq!(
            reg.dispatch(Personality::Arks, vec!["version".into(), "--bogus".into()]),
            ExitCode::from(2)
        );
    }
}
