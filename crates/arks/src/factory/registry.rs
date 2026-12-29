//! Adaptive `CommandFactory` and Single-Source-of-Truth `CommandRegistry` (`v1.0` 7-layer domain).
//!
//! Assembles composable [`CommandLayer`] implementations into a single indexed
//! [`CommandRegistry`] that drives O(1) command dispatch, [`FlagExtension`]
//! interception, and live `--help` / `arks help --json` / `arks completion` /
//! typo-suggestion generation.
//!
//! Spec: `.spec/sot/arks-cli-personality-factory.sot.md` rules 23-29.

use super::alias;
use super::config_check;
use super::core::{
    Command, CommandContext, CommandLayer, CommandMeta, FlagExtension, FlagExtensionMeta, HelpMode,
    LayerId, print_version, wants_help_flag,
};
use super::exit_code::{ExitClass, ExitCodePolicy};
use super::git_dispatch;
use super::global_opts::{GlobalOptions, GlobalParseAction, parse_global_options};
use super::help_render;
use super::layers;
use super::overlap;
use super::personality::{Personality, resolve_personality};
use super::work_tree_check;
use crate::error::CliResult;
use std::collections::{BTreeSet, HashMap};
use std::env;
use std::process::ExitCode;
use std::sync::OnceLock;

/// Builder passed to each [`CommandLayer::register`] during [`CommandFactory::build`].
#[derive(Default)]
pub struct CommandRegistryBuilder {
    commands: Vec<Box<dyn Command>>,
    extensions: Vec<Box<dyn FlagExtension>>,
    index: HashMap<(Personality, &'static str), usize>,
}

impl CommandRegistryBuilder {
    /// Register a [`Command`] and index its name and aliases across all declared personalities.
    pub fn register_command<C: Command + 'static>(&mut self, cmd: C) {
        let idx = self.commands.len();
        let meta = *cmd.meta();
        for &p in meta.personalities {
            self.index.entry((p, meta.name)).or_insert(idx);
            for &alias in meta.aliases {
                self.index.entry((p, alias)).or_insert(idx);
            }
        }
        self.commands.push(Box::new(cmd));
    }

    /// Register a personality-scoped [`FlagExtension`] interceptor.
    #[allow(dead_code)]
    pub fn register_flag_extension<E: FlagExtension + 'static>(&mut self, ext: E) {
        self.extensions.push(Box::new(ext));
    }

    fn finish(self, layers: Vec<Box<dyn CommandLayer>>) -> CommandRegistry {
        CommandRegistry {
            layers,
            commands: self.commands,
            extensions: self.extensions,
            index: self.index,
        }
    }
}

/// Composable factory that constructs a [`CommandRegistry`] from registered [`CommandLayer`]s.
pub struct CommandFactory {
    layers: Vec<Box<dyn CommandLayer>>,
}

impl CommandFactory {
    /// Create a new empty factory (for custom composition or unit testing).
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self { layers: Vec::new() }
    }

    /// Create a factory pre-loaded with the default 7 `v1.0` arks CLI layers.
    pub fn with_default_layers() -> Self {
        Self {
            layers: layers::default_layers(),
        }
    }

    /// Append a custom [`CommandLayer`] to the factory pipeline.
    #[allow(dead_code)]
    pub fn with_layer<L: CommandLayer + 'static>(mut self, layer: L) -> Self {
        self.layers.push(Box::new(layer));
        self
    }

    /// Build the immutable O(1) [`CommandRegistry`].
    pub fn build(self) -> CommandRegistry {
        let mut builder = CommandRegistryBuilder::default();
        for layer in &self.layers {
            layer.register(&mut builder);
        }
        builder.finish(self.layers)
    }

    /// Build the default `v1.0` arks [`CommandRegistry`].
    pub fn build_default() -> CommandRegistry {
        Self::with_default_layers().build()
    }
}

impl Default for CommandFactory {
    fn default() -> Self {
        Self::with_default_layers()
    }
}

/// Authoritative runtime registry of all CLI commands, flag extensions, and layers.
pub struct CommandRegistry {
    layers: Vec<Box<dyn CommandLayer>>,
    commands: Vec<Box<dyn Command>>,
    extensions: Vec<Box<dyn FlagExtension>>,
    index: HashMap<(Personality, &'static str), usize>,
}

impl CommandRegistry {
    /// Resolve a top-level command or alias for `personality` in O(1).
    pub fn resolve(&self, personality: Personality, verb: &str) -> Option<&dyn Command> {
        let &idx = self.index.get(&(personality, verb))?;
        self.commands.get(idx).map(|b| b.as_ref())
    }

    /// Return the owning [`LayerId`] for `(verb, personality)` in O(1).
    pub fn layer_of(&self, verb: &str, personality: Personality) -> Option<LayerId> {
        self.resolve(personality, verb).map(|c| c.meta().layer)
    }

    /// Find the first matching [`FlagExtension`] for `(personality, cmd, args)`.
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
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        scored.truncate(3);
        scored.into_iter().map(|(_, name)| name).collect()
    }

    /// The global options, and the checks of the configuration and of the work tree that the
    /// command needs.
    fn parse_checked(&self, personality: Personality, raw_args: Vec<String>) -> GlobalParseAction {
        let action = parse_global_options(personality, raw_args);
        work_tree_check::checked(personality, config_check::checked(personality, action))
    }

    /// Dispatch a parsed command invocation through the registry.
    pub fn dispatch(&self, personality: Personality, raw_args: Vec<String>) -> ExitCode {
        match self.parse_expanding_aliases(personality, raw_args) {
            GlobalParseAction::PrintHelp => {
                help_render::print_top_help(self, personality);
                ExitCode::SUCCESS
            }
            GlobalParseAction::PrintVersion => {
                print_version(personality);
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
            || git_dispatch::GIT_LEAF_CATALOG.iter().any(|leaf| {
                leaf.category != "external-refuse"
                    && (leaf.name == name || leaf.aliases.contains(&name))
            })
    }

    fn dispatch_command(
        &self,
        personality: Personality,
        cmd: &str,
        args: &[String],
        opts: &GlobalOptions,
    ) -> ExitCode {
        let ctx = CommandContext {
            personality,
            invoked_as: cmd,
            global_opts: opts,
            registry: self,
        };

        // 1. Adaptive personality-scoped flag extensions.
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

static DEFAULT_REGISTRY: OnceLock<CommandRegistry> = OnceLock::new();

/// Process-wide singleton [`CommandRegistry`] built once via [`CommandFactory::build_default`].
pub fn default_registry() -> &'static CommandRegistry {
    DEFAULT_REGISTRY.get_or_init(CommandFactory::build_default)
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
    default_registry().dispatch(personality, raw_args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::factory::core::{
        ARKS_ONLY, CommandDomain, CommandMeta, CommandTier, FlagExtensionMeta, FnCommand,
        FnFlagExtension, HelpMode, LayerId,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    /// Proof that adding ONE `Command` + ONE `FlagExtension` inside a custom `CommandLayer`
    /// automatically wires dispatch, `--help`, `help --json`, shell completions, and fuzzy typo
    /// suggestions with zero changes to `registry.rs` or `help_render.rs`.
    struct CustomDemoLayer {
        cmd_hits: Arc<AtomicUsize>,
        ext_hits: Arc<AtomicUsize>,
    }

    impl CommandLayer for CustomDemoLayer {
        fn id(&self) -> LayerId {
            LayerId::Ops
        }

        fn register(&self, builder: &mut CommandRegistryBuilder) {
            let cmd_hits = Arc::clone(&self.cmd_hits);
            builder.register_command(FnCommand::new(
                CommandMeta {
                    name: "audit-repo",
                    aliases: &["ar"],
                    layer: LayerId::Ops,
                    domain: CommandDomain::Ops,
                    tier: CommandTier::Core,
                    personalities: ARKS_ONLY,
                    canonical_path: "arks audit-repo",
                    json_support: true,
                    help_mode: HelpMode::Delegated,
                    preserve_short_h: false,
                    subcommands: &["check", "fix"],
                    summary: "Adaptive demo command proving single-point SSOT registration",
                    arks_summary: None,
                    show_in_top_help: true,
                },
                move |_ctx, _args| {
                    cmd_hits.fetch_add(1, Ordering::SeqCst);
                    ExitCode::SUCCESS
                },
            ));

            let ext_hits = Arc::clone(&self.ext_hits);
            builder.register_flag_extension(FnFlagExtension::new(
                FlagExtensionMeta {
                    target_command: "commit",
                    flag_syntax: "arks commit --adaptive-demo",
                    personalities: ARKS_ONLY,
                    summary: "Adaptive flag extension proof",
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
    fn adaptive_layer_auto_wires_dispatch_help_json_completions_and_typos() {
        let cmd_hits = Arc::new(AtomicUsize::new(0));
        let ext_hits = Arc::new(AtomicUsize::new(0));
        let reg = CommandFactory::with_default_layers()
            .with_layer(CustomDemoLayer {
                cmd_hits: Arc::clone(&cmd_hits),
                ext_hits: Arc::clone(&ext_hits),
            })
            .build();

        // 1. Direct O(1) dispatch via canonical name and alias under `arks` only.
        assert_eq!(
            reg.dispatch(Personality::Arks, vec!["audit-repo".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            reg.dispatch(Personality::Arks, vec!["ar".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(cmd_hits.load(Ordering::SeqCst), 2);
        assert!(reg.resolve(Personality::Git, "audit-repo").is_none());
        assert!(reg.resolve(Personality::Gh, "audit-repo").is_none());

        // 2. Adaptive FlagExtension intercepts only under declared personality (`arks`).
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

        // 3. Completions, typo suggestions, top help, and help --json derive live from SSOT.
        let arks_completions = reg.completion_names(Personality::Arks);
        assert!(arks_completions.contains(&"audit-repo"));
        assert!(arks_completions.contains(&"ar"));
        assert!(
            !reg.completion_names(Personality::Git)
                .contains(&"audit-repo")
        );

        let typos = reg.suggest_similar(Personality::Arks, "audit-rep");
        assert!(typos.contains(&"audit-repo"));
        assert!(
            !reg.suggest_similar(Personality::Git, "audit-rep")
                .contains(&"audit-repo")
        );

        let top_help = help_render::render_top_help(&reg, Personality::Arks);
        assert!(top_help.contains("audit-repo"));
        assert!(top_help.contains("commit --adaptive-demo"));

        let json_str = help_render::render_help_json(&reg, Personality::Arks).expect("help json");
        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid json");
        assert_eq!(parsed["schema"], "arks-cli-help/v1");
        assert!(
            parsed["commands"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["name"] == "audit-repo" && c["supports_json"] == true)
        );
        assert!(
            parsed["flag_extensions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["flag_syntax"] == "arks commit --adaptive-demo")
        );
    }

    #[test]
    fn default_v1_registry_has_seven_layers_and_zero_kinetic_commands() {
        let reg = default_registry();
        let layer_ids: Vec<&str> = reg.layer_ids().map(LayerId::as_str).collect();
        assert_eq!(
            layer_ids,
            vec![
                "hub-alias",
                "agent",
                "ops",
                "overlap",
                "forge",
                "serve",
                "git"
            ]
        );

        // Pure v1.0: zero v2.0 Kinetic commands exist under any personality.
        for verb in [
            "kinetic",
            "sl",
            "ws",
            "workspace",
            "sandbox",
            "swarm",
            "fabric",
            "stack",
            "draft",
            "absorb",
            "undo",
            "op",
            "revset",
            "compose",
            "converge",
        ] {
            for p in [Personality::Arks, Personality::Git, Personality::Gh] {
                assert!(
                    reg.resolve(p, verb).is_none(),
                    "v2.0 Kinetic verb `{verb}` must NOT be registered in v1.0 ({p:?})"
                );
            }
        }

        // Overlap leaves resolve in O(1) across all 3 personalities.
        for leaf in ["status", "config", "repo"] {
            for p in [Personality::Arks, Personality::Git, Personality::Gh] {
                assert_eq!(
                    reg.resolve(p, leaf).map(|c| c.meta().layer),
                    Some(LayerId::Overlap),
                    "overlap leaf `{leaf}` under {p:?}"
                );
            }
        }

        // Forge-exclusive leaves are absent under `git` personality.
        for leaf in ["pr", "issue", "release", "auth", "api", "search"] {
            assert!(reg.resolve(Personality::Arks, leaf).is_some());
            assert!(reg.resolve(Personality::Gh, leaf).is_some());
            assert!(reg.resolve(Personality::Git, leaf).is_none());
        }

        // `lease` maps to GitPorcelainLayer (v1 durable lease) under both `arks` and `git`.
        assert_eq!(
            reg.resolve(Personality::Arks, "lease")
                .map(|c| c.meta().layer),
            Some(LayerId::Git)
        );
        assert_eq!(
            reg.resolve(Personality::Git, "lease")
                .map(|c| c.meta().layer),
            Some(LayerId::Git)
        );
        assert!(reg.resolve(Personality::Gh, "lease").is_none());
    }
}
