//! `OverlapLayer` (`status`, `config`, `repo`) and `ForgeClientLayer` (flat `gh`-compatible leaves).

use crate::factory::core::{
    ALL_PERSONALITIES, ARKS_AND_GH, CommandContext, CommandDomain, CommandLayer, CommandMeta,
    CommandTier, FlagArity, FlagSpec, FnCommand, GH_ONLY, HelpMode, LayerId, SubcommandMeta,
};
use crate::factory::exit_code::{ExitClass, ExitCodePolicy};
use crate::factory::overlap::dispatch_overlap;
use crate::factory::personality::Personality;
use crate::factory::registry::CommandRegistryBuilder;
use std::process::ExitCode;

const STATUS_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--short",
        short: Some('s'),
        arity: FlagArity::Bool,
        summary: "Give output in short format",
    },
    FlagSpec {
        long: "--porcelain",
        short: None,
        arity: FlagArity::OptionalValue("v1|v2"),
        summary: "Machine-parseable working tree status",
    },
    FlagSpec {
        long: "--branch",
        short: Some('b'),
        arity: FlagArity::Bool,
        summary: "Show branch and tracking info in short format",
    },
    FlagSpec {
        long: "",
        short: Some('z'),
        arity: FlagArity::Bool,
        summary: "Terminate entries with NUL instead of LF",
    },
    FlagSpec {
        long: "--git-only",
        short: None,
        arity: FlagArity::Bool,
        summary: "Query local Git working tree only",
    },
    FlagSpec {
        long: "--forge-only",
        short: None,
        arity: FlagArity::Bool,
        summary: "Query forge status only",
    },
];

const CONFIG_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--list",
        short: Some('l'),
        arity: FlagArity::Bool,
        summary: "List all configuration variables",
    },
    FlagSpec {
        long: "--get",
        short: None,
        arity: FlagArity::Value("key"),
        summary: "Get value for a configuration key",
    },
    FlagSpec {
        long: "--unset",
        short: None,
        arity: FlagArity::Value("key"),
        summary: "Remove a configuration key",
    },
    FlagSpec {
        long: "--global",
        short: None,
        arity: FlagArity::Bool,
        summary: "Use global configuration file",
    },
    FlagSpec {
        long: "--local",
        short: None,
        arity: FlagArity::Bool,
        summary: "Use repository configuration file",
    },
    FlagSpec {
        long: "--git-only",
        short: None,
        arity: FlagArity::Bool,
        summary: "Operate on Git configuration only",
    },
    FlagSpec {
        long: "--forge-only",
        short: None,
        arity: FlagArity::Bool,
        summary: "Operate on forge client configuration only",
    },
];

const REPO_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--git-only",
        short: None,
        arity: FlagArity::Bool,
        summary: "Run local Git repository inspection only",
    },
    FlagSpec {
        long: "--forge-only",
        short: None,
        arity: FlagArity::Bool,
        summary: "Run forge repository management only",
    },
];

const REPO_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "info",
        aliases: &[],
        summary: "Inspect local Git repository key/value info",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "structure",
        aliases: &[],
        summary: "Inspect local Git repository object and ref structure",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "list",
        aliases: &[],
        summary: "List forge repositories",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "view",
        aliases: &[],
        summary: "View forge repository details",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "create",
        aliases: &[],
        summary: "Create a forge repository",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "clone",
        aliases: &[],
        summary: "Clone a forge repository",
        flags: &[],
        subcommands: &[],
    },
];

const GH_COMPLETION_FLAGS: &[FlagSpec] = &[FlagSpec {
    long: "--shell",
    short: Some('s'),
    arity: FlagArity::Value("shell"),
    summary: "Target shell type (bash|zsh|fish|powershell)",
}];

pub struct OverlapLayer;

impl CommandLayer for OverlapLayer {
    fn id(&self) -> LayerId {
        LayerId::Overlap
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        struct OverlapSpec {
            name: &'static str,
            summary: &'static str,
            subcommands: &'static [&'static str],
            flags: &'static [FlagSpec],
            subcommand_tree: &'static [SubcommandMeta],
        }

        const OVERLAP_SPECS: &[OverlapSpec] = &[
            OverlapSpec {
                name: "status",
                summary: "Show the working tree status (`--short`, `--porcelain[=v1|v2]`, `--branch`, `-z`)",
                subcommands: &[],
                flags: STATUS_FLAGS,
                subcommand_tree: &[],
            },
            OverlapSpec {
                name: "config",
                summary: "Get and set repository or global options (`--list`, `--get`, `--unset`, `--global`, `--local`)",
                subcommands: &[],
                flags: CONFIG_FLAGS,
                subcommand_tree: &[],
            },
            OverlapSpec {
                name: "repo",
                summary: "Inspect local repository metadata (`info`, `structure`) or manage forge repositories",
                subcommands: &["info", "structure", "list", "view", "create", "clone"],
                flags: REPO_FLAGS,
                subcommand_tree: REPO_SUBCOMMANDS,
            },
        ];

        for spec in OVERLAP_SPECS {
            builder.register_command(FnCommand::new(
                CommandMeta {
                    name: spec.name,
                    aliases: &[],
                    layer: LayerId::Overlap,
                    domain: CommandDomain::ClassicGit,
                    tier: CommandTier::Core,
                    personalities: ALL_PERSONALITIES,
                    umbrella_subcommand: false,
                    canonical_path: spec.name,
                    json_support: false,
                    help_mode: HelpMode::CatalogSummary,
                    preserve_short_h: false,
                    subcommands: spec.subcommands,
                    flags: spec.flags,
                    completion_flags: &[],
                    subcommand_tree: spec.subcommand_tree,
                    strict_flags: false,
                    summary: spec.summary,
                    arks_summary: None,
                    show_in_top_help: true,
                },
                |ctx, args| dispatch_overlap(ctx.personality, ctx.invoked_as, args).exit,
            ));
        }
    }
}

pub struct ForgeClientLayer;

fn dispatch_hub_leaf(leaf: &str, args: &[String]) -> ExitCode {
    let mut hub_argv = Vec::with_capacity(args.len() + 1);
    hub_argv.push(leaf.to_string());
    hub_argv.extend(args.iter().cloned());
    arks_hub::run_from_args(&hub_argv)
}

impl CommandLayer for ForgeClientLayer {
    fn id(&self) -> LayerId {
        LayerId::Forge
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        // Unified single source of truth from `arks_hub::HUB_COMMAND_CATALOG`.
        for spec in arks_hub::HUB_COMMAND_CATALOG {
            let canonical = spec.name;
            builder.register_command(FnCommand::new(
                CommandMeta {
                    name: spec.name,
                    aliases: spec.aliases,
                    layer: LayerId::Forge,
                    domain: CommandDomain::Forge,
                    tier: CommandTier::Core,
                    personalities: ARKS_AND_GH,
                    umbrella_subcommand: false,
                    canonical_path: canonical,
                    json_support: false,
                    help_mode: HelpMode::Delegated,
                    preserve_short_h: false,
                    subcommands: spec.subcommands,
                    flags: &[],
                    completion_flags: spec.flags,
                    subcommand_tree: &[],
                    strict_flags: false,
                    summary: spec.summary,
                    arks_summary: None,
                    show_in_top_help: spec.show_in_top_help,
                },
                |ctx, args| dispatch_hub_leaf(ctx.invoked_as, args),
            ));
        }

        // Under `gh` personality, `completion` routes to `arks-hub`'s gh-compatible generator.
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "completion",
                aliases: &[],
                layer: LayerId::Forge,
                domain: CommandDomain::Forge,
                tier: CommandTier::Core,
                personalities: GH_ONLY,
                umbrella_subcommand: false,
                canonical_path: "gh completion",
                json_support: false,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: GH_COMPLETION_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Generate shell completion scripts",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| dispatch_hub_leaf("completion", args),
        ));
    }

    fn fallback_dispatch(
        &self,
        ctx: &CommandContext<'_>,
        cmd: &str,
        _args: &[String],
    ) -> Option<ExitCode> {
        // Under `git` personality, clearly reject exclusive forge leaves instead of falling into Git.
        if ctx.personality == Personality::Git
            && ctx.registry.layer_of(cmd, Personality::Gh) == Some(LayerId::Forge)
        {
            eprintln!(
                "error: `{cmd}` is a forge leaf; not available under git personality \
                 (set ARKS_PERSONALITY=arks|gh or invoke flat under arks)"
            );
            return Some(ExitCodePolicy::from_class(ExitClass::StubOrUsage));
        }

        // Under `gh` personality, reject any verb not registered for `gh`.
        if ctx.personality == Personality::Gh {
            eprintln!(
                "error: `{cmd}` is not a gh-personality command; use `ARKS_PERSONALITY=git|arks` or a forge command (`gh --help`)"
            );
            return Some(ExitCodePolicy::from_class(ExitClass::StubOrUsage));
        }

        None
    }
}
