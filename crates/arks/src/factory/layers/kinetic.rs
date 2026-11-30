//! `KineticLayer` — native `arks`-personality Kinetic v2.0 commands & flag extensions.
//!
//! Single declarative source of truth for all Kinetic commands, aliases (`workspace`/`ws`),
//! universal umbrella forwarding (`arks kinetic <cmd>`), unified `lease`, and Git flag
//! extensions (`init --kinetic`, `clone --profile`, `push --onto`, `log --smart`, `log -r`).
//!
//! Strictly inactive under `Personality::Git` and `Personality::Gh`.

use crate::cmd::{kinetic, lease};
use crate::factory::core::{
    ARKS_ONLY, CommandDomain, CommandLayer, CommandMeta, CommandTier, FlagExtensionMeta, FnCommand,
    FnFlagExtension, HelpMode, LayerId, cli_result_to_exit, wants_help_flag,
};
use crate::factory::registry::CommandRegistryBuilder;
use std::process::ExitCode;

pub struct KineticLayer;

fn reg_kinetic(
    builder: &mut CommandRegistryBuilder,
    meta: CommandMeta,
    f: fn(&[String]) -> crate::error::CliResult<()>,
) {
    builder.register_command(FnCommand::new(meta, move |_ctx, args| {
        cli_result_to_exit(f(args))
    }));
}

impl CommandLayer for KineticLayer {
    fn id(&self) -> LayerId {
        LayerId::Kinetic
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        // Canonical umbrella entry: `arks kinetic <subcmd>`
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "kinetic",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticAdmin,
                tier: CommandTier::Umbrella,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks kinetic",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["enable", "disable", "status", "gc-journal", "history", "compose", "converge", "fabric", "lease"],
                summary: "Umbrella entry (`enable`, `disable`, `status`, `gc-journal`, `history`, `compose`, `converge`, `fabric`, or any v2.0 verb)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::mode::cmd_kinetic,
        ));

        // Tier 1 Daily Flow & Stacks (also reachable via `arks kinetic <cmd>`)
        reg_kinetic(
            builder,
            CommandMeta {
                name: "sl",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic sl",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Compact Smartlog DAG (`--all`, `--live`, `-r <revset>`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::sl::cmd_sl,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "draft",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic draft",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Create an anonymous tracked draft revision (`-m`, `--intent`, `--task`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::draft::cmd_draft,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "next",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic next",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Move working copy `@` to the child revision (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::draft::cmd_next,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "prev",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic prev",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Move working copy `@` to the parent revision (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::draft::cmd_prev,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "amend",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic amend",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Amend `@` or ancestor (`--to <rev>`) and auto-restack descendants (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::amend::cmd_amend,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "absorb",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic absorb",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Route working-copy hunks into owning mutable ancestors (`-n`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::absorb::cmd_absorb,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "split",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic split",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Split `@` by paths into two stacked revisions (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::split_fold::cmd_split,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "fold",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic fold",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Fold `@` or `--from <rev>` into parent/`--into <rev>` (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::split_fold::cmd_fold,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "undo",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic undo",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Atomic K-Journal rollback (`[N]`, `--preview`, `-i`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::undo_op::cmd_undo,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "redo",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic redo",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Restore the state undone by the latest `arks undo` (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::undo_op::cmd_redo,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "op",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic op",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["log", "restore", "revert"],
                summary: "Inspect or travel through K-Journal history (`log`, `restore`, `revert`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::undo_op::cmd_op,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "conflict",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic conflict",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["list", "inspect", "resolve"],
                summary: "Inspect or resolve non-blocking algebraic conflicts (`list`, `inspect`, `resolve`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::conflict::cmd_conflict,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "revset",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic revset",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Evaluate declarative Revset/Fileset expressions (`<expr>`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::revset_cmd::cmd_revset,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "stack",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic stack",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["submit", "sync", "status"],
                summary: "Submit or sync Stacked PRs (`submit`, `sync`, `status`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::stack::cmd_stack,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "history",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic history",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["export", "import", "sync", "status", "reword"],
                summary: "Export, import, or sync portable Git-notes Kinetic history (`export`, `import`, `sync`, `status`, `reword`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::history::cmd_history,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "ui",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic ui",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Launch embedded Zero-Node Kinetic Graph browser UI (not terminal `gui`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::ui::cmd_ui,
        );

        // Multi-Agent Workspaces & Coordination
        reg_kinetic(
            builder,
            CommandMeta {
                name: "workspace",
                aliases: &["ws"],
                layer: LayerId::Kinetic,
                domain: CommandDomain::MultiAgent,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic workspace",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["spawn", "exec", "list", "remove", "scan"],
                summary: "Manage isolated parallel workspaces (`spawn`, `exec`, `list`, `remove`, `scan`; alias: `ws`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::ws::cmd_ws,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "sandbox",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::MultiAgent,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic sandbox",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[
                    "fork", "write", "commit", "eval", "promote", "discard", "list",
                ],
                summary: "Speculative ephemeral sandboxes & SHA-256 attestations (`fork`, `write`, `commit`, `eval`, `promote`, `discard`, `list`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::sandbox::cmd_sandbox,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "swarm",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::MultiAgent,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic swarm",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["integrate"],
                summary: "Atomic multi-agent fan-in merge (`integrate <revset|ids> --onto <target>`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::swarm::cmd_swarm,
        );
        // Unified `lease` under `arks` personality (also reachable via `arks kinetic lease`).
        // Under `git` personality, `GitPorcelainLayer` registers v1 classic `lease`.
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "lease",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::MultiAgent,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks lease",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["acquire", "grant", "check", "release", "list", "inspect", "expire"],
                summary: "Unified durable resource & v2 intent leases (`acquire`, `grant`, `check`, `release`, `list`, `inspect`, `expire`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |ctx, args| cli_result_to_exit(lease::cmd_lease_unified(args, ctx.via_umbrella)),
        ));

        // Advanced Graph & Cloud Sync (canonical under `arks kinetic <cmd>`; flat aliases preserved)
        reg_kinetic(
            builder,
            CommandMeta {
                name: "compose",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticAdmin,
                tier: CommandTier::LowFreqAlias,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic compose",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Create a multi-parent integration revision (`<rev1> <rev2>... [-m <msg>] [--json]`)",
                arks_summary: None,
                show_in_top_help: false,
            },
            kinetic::compose::cmd_compose,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "converge",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticAdmin,
                tier: CommandTier::LowFreqAlias,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic converge",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                summary: "Resolve divergent revisions of a ChangeUid (`[<uid>] [--json]`)",
                arks_summary: None,
                show_in_top_help: false,
            },
            kinetic::converge::cmd_converge,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "fabric",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticAdmin,
                tier: CommandTier::LowFreqAlias,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic fabric",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["sync", "list", "recover"],
                summary: "Mirror and recover draft changes via server namespace (`sync|list|recover`)",
                arks_summary: None,
                show_in_top_help: false,
            },
            kinetic::fabric::cmd_fabric,
        );

        // Adaptive Git Flag Extensions (`arks` personality ONLY)
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "init",
                flag_syntax: "arks init --kinetic",
                personalities: ARKS_ONLY,
                summary: "Initialize repository with Kinetic mode enabled",
            },
            |args| args.iter().any(|a| a == "--kinetic"),
            |_ctx, args| {
                if wants_help_flag(args, false) {
                    println!(
                        "Usage: arks init --kinetic [<directory>] [-b <branch>]\n\n\
                         Initialize a new Git repository and enable Kinetic v2.0 mode in `.git/arks/kinetic/`."
                    );
                    return ExitCode::SUCCESS;
                }
                cli_result_to_exit(kinetic::cmd_init_kinetic(args))
            },
        ));
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "clone",
                flag_syntax: "arks clone --profile <name>",
                personalities: ARKS_ONLY,
                summary: "Clone with declarative sparse profile (`.arks/profiles/<name>.toml`)",
            },
            |args| {
                args.iter()
                    .any(|a| a == "--profile" || a.starts_with("--profile="))
            },
            |_ctx, args| {
                if wants_help_flag(args, false) {
                    println!(
                        "Usage: arks clone --profile <name> <url> [<directory>]\n\n\
                         Clone a repository and materialize only paths declared in `.arks/profiles/<name>.toml`."
                    );
                    return ExitCode::SUCCESS;
                }
                cli_result_to_exit(kinetic::ws::cmd_clone_with_profile(args))
            },
        ));
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "push",
                flag_syntax: "arks push <remote> --onto <branch>",
                personalities: ARKS_ONLY,
                summary: "Server-side atomic push-rebase onto live trunk (K-Merge)",
            },
            |args| {
                args.iter()
                    .any(|a| a == "--onto" || a.starts_with("--onto="))
            },
            |_ctx, args| cli_result_to_exit(kinetic::push_onto::cmd_push_onto(args)),
        ));
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "log",
                flag_syntax: "arks log --smart",
                personalities: ARKS_ONLY,
                summary: "Render compact Smartlog DAG (equivalent to `arks sl`)",
            },
            |args| args.iter().any(|a| a == "--smart"),
            |_ctx, args| {
                let filtered: Vec<String> = args
                    .iter()
                    .filter(|a| a.as_str() != "--smart")
                    .cloned()
                    .collect();
                cli_result_to_exit(kinetic::sl::cmd_sl(&filtered))
            },
        ));
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "log",
                flag_syntax: "arks log -r <revset>",
                personalities: ARKS_ONLY,
                summary: "Evaluate a declarative Kinetic revset expression directly",
            },
            |args| args.iter().any(|a| a == "-r" || a == "--revset"),
            |_ctx, args| {
                if wants_help_flag(args, false) {
                    return cli_result_to_exit(kinetic::revset_cmd::cmd_revset(&[
                        "--help".to_string()
                    ]));
                }
                if let Some(pos) = args.iter().position(|a| a == "-r" || a == "--revset") {
                    if let Some(expr) = args.get(pos + 1) {
                        let mut rev_args = vec![expr.clone()];
                        if args.iter().any(|a| a == "--json") {
                            rev_args.push("--json".into());
                        }
                        return cli_result_to_exit(kinetic::revset_cmd::cmd_revset(&rev_args));
                    }
                }
                eprintln!("error: `arks log -r` requires a revset expression");
                ExitCode::from(2)
            },
        ));
    }
}
