//! `HubAliasLayer`, `AgentLayer`, and `OpsLayer` (`help`, `version`, `completion`,
//! `shim`, `doctor`, `migrate`).

use crate::cmd;
use crate::factory::core::{
    ALL_PERSONALITIES, ARKS_ONLY, CommandDomain, CommandLayer, CommandMeta, CommandTier, FnCommand,
    HelpMode, LayerId, cli_result_to_exit, print_version,
};
use crate::factory::help_render;
use crate::factory::registry::CommandRegistryBuilder;
use std::process::ExitCode;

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
                subcommands: &["provider", "review", "chat", "cev-check", "run", "serve", "bot", "doctor", "config"],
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
                summary: "Built-in Model Context Protocol (MCP) JSON-RPC 2.0 server (`serve --stdio|--http`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit(cmd::mcp::cmd_mcp(args)),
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
                summary: "Show help for arks or a subcommand (`--json` emits machine-readable command catalog)",
                arks_summary: None,
                show_in_top_help: false,
            },
            |ctx, args| {
                if args.iter().any(|a| a == "--json") {
                    return match help_render::print_help_json(ctx.registry, ctx.personality) {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(e) => {
                            eprintln!("error: {e}");
                            ExitCode::from(1)
                        }
                    };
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
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Display version information for the active personality",
                arks_summary: None,
                show_in_top_help: false,
            },
            |ctx, _args| {
                print_version(ctx.personality);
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
                summary: "Diagnose binary, PATH, personality, SSH, TLS, repo, and Kinetic health (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit(cmd::cmd_doctor(args)),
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
                summary: "Import issues, releases, and wiki pages into local arks forge store",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit(cmd::cmd_migrate(args)),
        ));
    }
}
