//! `HubAliasLayer`, `AgentLayer`, and `OpsLayer` (`help`, `version`, `completion`,
//! `shim`, `doctor`, `migrate`, `update`, `mcp`).

use crate::cmd;
use crate::error::CliError;
use crate::factory::alias;
use crate::factory::core::{
    ALL_PERSONALITIES, ARKS_ONLY, CommandDomain, CommandLayer, CommandMeta, CommandTier, FlagArity,
    FlagSpec, FnCommand, HelpMode, LayerId, SubcommandMeta, cli_result_to_exit,
    cli_result_to_exit_with_json, print_version, wants_json_flag,
};
use crate::factory::effects;
use crate::factory::help_render;
use crate::factory::registry::CommandRegistryBuilder;
use std::process::ExitCode;

const MCP_SERVE_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--stdio",
        short: None,
        arity: FlagArity::Bool,
        summary: "Serve MCP JSON-RPC 2.0 over stdin/stdout (default)",
    },
    FlagSpec {
        long: "--http",
        short: None,
        arity: FlagArity::OptionalValue("addr"),
        summary: "Serve MCP JSON-RPC 2.0 over HTTP (default 127.0.0.1:3931)",
    },
    FlagSpec {
        long: "--repo",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Target repository root directory",
    },
    FlagSpec {
        long: "--read-only",
        short: None,
        arity: FlagArity::Bool,
        summary: "Allow read-only MCP tools and resources only (default)",
    },
    FlagSpec {
        long: "--allow-write",
        short: None,
        arity: FlagArity::Bool,
        summary: "Enable mutating MCP tools",
    },
    FlagSpec {
        long: "--auth-token",
        short: None,
        arity: FlagArity::Value("token"),
        summary: "Bearer authentication token for HTTP transport",
    },
    FlagSpec {
        long: "--once",
        short: None,
        arity: FlagArity::Bool,
        summary: "Handle a single MCP request and exit",
    },
];

const MCP_SUBCOMMANDS: &[SubcommandMeta] = &[SubcommandMeta {
    name: "serve",
    aliases: &[],
    summary: "Start the built-in MCP JSON-RPC 2.0 server",
    flags: MCP_SERVE_FLAGS,
    subcommands: &[],
}];

const POLICY_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "show",
        aliases: &[],
        summary: "Display active .arks/policy.toml rules",
        flags: HELP_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "check",
        aliases: &[],
        summary: "Evaluate a concrete command against .arks/policy.toml",
        flags: HELP_FLAGS,
        subcommands: &[],
    },
];

const HELP_FLAGS: &[FlagSpec] = &[FlagSpec {
    long: "--json",
    short: None,
    arity: FlagArity::Bool,
    summary: "Emit machine-readable command catalog JSON",
}];

const HELP_COMMAND_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--json",
        short: None,
        arity: FlagArity::Bool,
        summary: "Emit machine-readable command catalog JSON",
    },
    FlagSpec {
        long: "--all",
        short: Some('a'),
        arity: FlagArity::Bool,
        summary: "List all available commands",
    },
    FlagSpec {
        long: "--guides",
        short: Some('g'),
        arity: FlagArity::Bool,
        summary: "List concept guides",
    },
    FlagSpec {
        long: "--config",
        short: Some('c'),
        arity: FlagArity::Bool,
        summary: "List configuration variables",
    },
];

const COMPLETION_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--install",
        short: None,
        arity: FlagArity::Bool,
        summary: "Append completion script to shell profile idempotently",
    },
    FlagSpec {
        long: "--dest",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Destination shell profile path for --install",
    },
];

const COMPLETION_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "bash",
        aliases: &[],
        summary: "Generate Bash completion script",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "zsh",
        aliases: &[],
        summary: "Generate Zsh completion script",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "fish",
        aliases: &[],
        summary: "Generate Fish completion script",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "powershell",
        aliases: &["pwsh"],
        summary: "Generate PowerShell completion script",
        flags: &[],
        subcommands: &[],
    },
];

const SHIM_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--dir",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Target directory for git/gh drop-in symlinks",
    },
    FlagSpec {
        long: "--only",
        short: None,
        arity: FlagArity::Value("git|gh|both"),
        summary: "Manage only git, only gh, or both symlinks",
    },
    FlagSpec {
        long: "--force",
        short: Some('f'),
        arity: FlagArity::Bool,
        summary: "Overwrite or remove non-arks files in the target directory",
    },
];

const SHIM_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "install",
        aliases: &[],
        summary: "Create drop-in git/gh symlinks pointing to arks",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "uninstall",
        aliases: &["remove"],
        summary: "Remove drop-in git/gh symlinks",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "status",
        aliases: &[],
        summary: "Inspect installed shims and PATH precedence",
        flags: &[],
        subcommands: &[],
    },
];

const DOCTOR_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--json",
        short: None,
        arity: FlagArity::Bool,
        summary: "Emit structured JSON diagnostics",
    },
    FlagSpec {
        long: "--fix",
        short: None,
        arity: FlagArity::Bool,
        summary: "Automatically refresh drop-in shims",
    },
    FlagSpec {
        long: "--self-host",
        short: None,
        arity: FlagArity::Value("url"),
        summary: "Probe a self-hosted arks server /healthz endpoint",
    },
];

const MIGRATE_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--from",
        short: None,
        arity: FlagArity::Value("file"),
        summary: "Path to exported issues/releases/wiki JSON file",
    },
    FlagSpec {
        long: "--from-url",
        short: None,
        arity: FlagArity::Value("url"),
        summary: "REST API endpoint returning issues JSON",
    },
    FlagSpec {
        long: "--token",
        short: None,
        arity: FlagArity::Value("token"),
        summary: "Bearer token for authenticated --from-url requests",
    },
    FlagSpec {
        long: "--to",
        short: None,
        arity: FlagArity::Value("repo"),
        summary: "Destination local arks repository directory",
    },
];

const UPDATE_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--check",
        short: None,
        arity: FlagArity::Bool,
        summary: "Check for an available update and print the verified plan without installing",
    },
    FlagSpec {
        long: "--version",
        short: None,
        arity: FlagArity::Value("ver"),
        summary: "Pin a specific target release version",
    },
    FlagSpec {
        long: "--feed-url",
        short: None,
        arity: FlagArity::Value("url"),
        summary: "Override the release manifest URL",
    },
    FlagSpec {
        long: "--target",
        short: None,
        arity: FlagArity::Value("triple"),
        summary: "Override target platform triple",
    },
    FlagSpec {
        long: "--verify-key",
        short: None,
        arity: FlagArity::Value("key"),
        summary: "Override Ed25519 verifying key (hex or base64)",
    },
    FlagSpec {
        long: "--install-path",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Override binary destination path to replace",
    },
    FlagSpec {
        long: "--allow-downgrade",
        short: None,
        arity: FlagArity::Bool,
        summary: "Allow installing the same or an older version",
    },
    FlagSpec {
        long: "--force",
        short: Some('f'),
        arity: FlagArity::Bool,
        summary: "Force reinstallation even when already up to date",
    },
    FlagSpec {
        long: "--yes",
        short: Some('y'),
        arity: FlagArity::Bool,
        summary: "Confirm update non-interactively",
    },
    FlagSpec {
        long: "--json",
        short: None,
        arity: FlagArity::Bool,
        summary: "Emit structured JSON output and error envelope",
    },
];

pub struct HubAliasLayer;

impl CommandLayer for HubAliasLayer {
    fn id(&self) -> LayerId {
        LayerId::HubAlias
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "hub",
                aliases: &[],
                layer: LayerId::HubAlias,
                domain: CommandDomain::Forge,
                tier: CommandTier::LowFreqAlias,
                personalities: ALL_PERSONALITIES,
                umbrella_subcommand: false,
                canonical_path: "arks hub",
                json_support: false,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["auth", "pr", "issue", "repo", "release", "api", "search"],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Transitional forge client namespace (same commands available flat: `arks pr`, `arks issue`, ...)",
                arks_summary: None,
                show_in_top_help: false,
            },
            |_ctx, args| arks_hub::run_from_args(args),
        ));
    }
}

pub struct AgentLayer;

impl CommandLayer for AgentLayer {
    fn id(&self) -> LayerId {
        LayerId::Agent
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "agent",
                aliases: &[],
                layer: LayerId::Agent,
                domain: CommandDomain::AgentBot,
                tier: CommandTier::Core,
                personalities: ALL_PERSONALITIES,
                umbrella_subcommand: false,
                canonical_path: "arks agent",
                json_support: false,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[
                    "provider",
                    "review",
                    "chat",
                    "cev-check",
                    "run",
                    "serve",
                    "bot",
                    "skills",
                    "doctor",
                    "config",
                ],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "OpenAI-compatible / Ollama review & CEV bot (distinct from `sandbox`/`swarm`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| arks_agent::run_from_args(args),
        ));
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "mcp",
                aliases: &[],
                layer: LayerId::Agent,
                domain: CommandDomain::AgentBot,
                tier: CommandTier::Core,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks mcp",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["serve"],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: MCP_SUBCOMMANDS,
                strict_flags: true,
                summary: "Built-in Model Context Protocol (MCP) JSON-RPC 2.0 server (`serve --stdio|--http`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit_with_json(args, true, cmd::mcp::cmd_mcp(args)),
        ));
    }
}

pub struct OpsLayer;

impl CommandLayer for OpsLayer {
    fn id(&self) -> LayerId {
        LayerId::Ops
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "help",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ALL_PERSONALITIES,
                umbrella_subcommand: false,
                canonical_path: "arks help",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: HELP_COMMAND_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: true,
                summary: "Show help for arks or a subcommand (`--json` emits machine-readable command catalog)",
                arks_summary: None,
                show_in_top_help: false,
            },
            |ctx, args| {
                if wants_json_flag(args) {
                    return cli_result_to_exit_with_json(
                        args,
                        true,
                        help_render::print_help_json(ctx.registry, ctx.personality)
                            .map_err(CliError::Msg),
                    );
                }
                if args.iter().any(|a| matches!(a.as_str(), "--all" | "-a")) {
                    help_render::print_all_commands(ctx.registry, ctx.personality);
                    return ExitCode::SUCCESS;
                }
                if args
                    .iter()
                    .any(|a| matches!(a.as_str(), "--guides" | "-g" | "--config" | "-c"))
                {
                    help_render::print_top_help(ctx.registry, ctx.personality);
                    return ExitCode::SUCCESS;
                }
                if let Some(target) = args.iter().find(|a| !a.starts_with('-')) {
                    if let Some(cmd) = ctx.registry.resolve(ctx.personality, target) {
                        if cmd.meta().help_mode == HelpMode::Delegated {
                            let child = ctx.child(target, false);
                            return cmd.execute(&child, &["--help".to_string()]);
                        }
                        help_render::print_subcommand_help(ctx.personality, cmd.meta());
                        return ExitCode::SUCCESS;
                    }
                    if let Ok(Some(value)) = ctx.registry.alias_value(ctx.personality, target) {
                        println!("{}", alias::described(target, &value));
                        return ExitCode::SUCCESS;
                    }
                    help_render::print_generic_git_subcommand_help(ctx.personality, target);
                } else {
                    help_render::print_top_help(ctx.registry, ctx.personality);
                }
                ExitCode::SUCCESS
            },
        ));

        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "version",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ALL_PERSONALITIES,
                umbrella_subcommand: false,
                canonical_path: "arks version",
                json_support: false,
                help_mode: HelpMode::CatalogSummary,
                preserve_short_h: false,
                subcommands: &[],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: true,
                summary: "Display version information for the active personality",
                arks_summary: None,
                show_in_top_help: false,
            },
            |ctx, args| {
                let json = args.iter().any(|a| a == "--json");
                print_version(ctx.personality, json);
                ExitCode::SUCCESS
            },
        ));

        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "completion",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks completion",
                json_support: false,
                help_mode: HelpMode::CatalogSummary,
                preserve_short_h: false,
                subcommands: &["bash", "zsh", "fish", "powershell"],
                flags: COMPLETION_FLAGS,
                completion_flags: &[],
                subcommand_tree: COMPLETION_SUBCOMMANDS,
                strict_flags: true,
                summary: "Generate shell completions (`bash | zsh | fish | powershell`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit(cmd::cmd_completion(args)),
        ));

        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "shim",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks shim",
                json_support: false,
                help_mode: HelpMode::CatalogSummary,
                preserve_short_h: false,
                subcommands: &["install", "uninstall", "remove", "status"],
                flags: SHIM_FLAGS,
                completion_flags: &[],
                subcommand_tree: SHIM_SUBCOMMANDS,
                strict_flags: true,
                summary: "Install or remove `git` / `gh` drop-in symlinks (`install`, `uninstall`|`remove`, `status`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit(cmd::cmd_shim(args)),
        ));

        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "doctor",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks doctor",
                json_support: true,
                help_mode: HelpMode::CatalogSummary,
                preserve_short_h: false,
                subcommands: &[],
                flags: DOCTOR_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: true,
                summary: "Diagnose binary, PATH, personality, SSH, TLS, repo, and Kinetic health (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit_with_json(args, true, cmd::cmd_doctor(args)),
        ));

        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "migrate",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks migrate",
                json_support: false,
                help_mode: HelpMode::CatalogSummary,
                preserve_short_h: false,
                subcommands: &[],
                flags: MIGRATE_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: true,
                summary: "Import issues, releases, and wiki pages into local arks forge store",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit(cmd::cmd_migrate(args)),
        ));

        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "update",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks update",
                json_support: true,
                help_mode: HelpMode::CatalogSummary,
                preserve_short_h: false,
                subcommands: &[],
                flags: UPDATE_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: true,
                summary: "Cryptographically verified self-updater (arks-only; verifies SHA256SUMS + DSSE provenance with automatic rollback)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| {
                cli_result_to_exit_with_json(args, true, cmd::update_self::cmd_update(args))
            },
        ));

        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "explain-effects",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks explain-effects",
                json_support: true,
                help_mode: HelpMode::CatalogSummary,
                preserve_short_h: false,
                subcommands: &[],
                flags: HELP_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Classify command effect classes, target refs, remote, and force flags without mutating state",
                arks_summary: None,
                show_in_top_help: false,
            },
            |_ctx, args| {
                cli_result_to_exit_with_json(args, true, effects::cmd_explain_effects(args))
            },
        ));
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "policy",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks policy",
                json_support: true,
                help_mode: HelpMode::CatalogSummary,
                preserve_short_h: false,
                subcommands: &["show", "check"],
                flags: HELP_FLAGS,
                completion_flags: &[],
                subcommand_tree: POLICY_SUBCOMMANDS,
                strict_flags: false,
                summary: "Inspect and evaluate repository workflow policy (.arks/policy.toml)",
                arks_summary: None,
                show_in_top_help: false,
            },
            |_ctx, args| cli_result_to_exit_with_json(args, true, cmd::cmd_policy(args)),
        ));
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "land",
                aliases: &[],
                layer: LayerId::Ops,
                domain: CommandDomain::Ops,
                tier: CommandTier::Core,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks land",
                json_support: false,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: HELP_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Run configured trunk.land_command with ARKS_LAND=1",
                arks_summary: None,
                show_in_top_help: false,
            },
            |_ctx, args| cli_result_to_exit(cmd::cmd_land(args)),
        ));
    }
}
