//! `OverlapLayer` (`status`, `config`, `repo`) and `ForgeClientLayer` (flat `gh`-compatible leaves).

use crate::factory::core::{
    ALL_PERSONALITIES, ARKS_AND_GH, CommandContext, CommandDomain, CommandLayer, CommandMeta,
    CommandTier, FnCommand, GH_ONLY, HelpMode, LayerId,
};
use crate::factory::exit_code::{ExitClass, ExitCodePolicy};
use crate::factory::overlap::dispatch_overlap;
use crate::factory::personality::Personality;
use crate::factory::registry::CommandRegistryBuilder;
use std::process::ExitCode;

pub struct OverlapLayer;

impl CommandLayer for OverlapLayer {
    fn id(&self) -> LayerId {
        LayerId::Overlap
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        let overlap_specs: &[(&'static str, &'static str, &'static [&'static str])] = &[
            (
                "status",
                "Show the working tree status (`--short`, `--porcelain[=v1|v2]`, `--branch`, `-z`)",
                &[],
            ),
            (
                "config",
                "Get and set repository or global options (`--list`, `--get`, `--unset`, `--global`, `--local`)",
                &[],
            ),
            (
                "repo",
                "Inspect local repository metadata (`info`, `structure`) or manage forge repositories",
                &["info", "structure", "list", "view", "create", "clone"],
            ),
        ];

        for &(name, summary, subcommands) in overlap_specs {
            builder.register_command(FnCommand::new(
                CommandMeta {
                    name,
                    aliases: &[],
                    layer: LayerId::Overlap,
                    domain: CommandDomain::ClassicGit,
                    tier: CommandTier::Core,
                    personalities: ALL_PERSONALITIES,
                    umbrella_subcommand: false,
                    canonical_path: name,
                    json_support: false,
                    help_mode: HelpMode::CatalogSummary,
                    preserve_short_h: false,
                    subcommands,
                    summary,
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
        struct ForgeSpec {
            name: &'static str,
            aliases: &'static [&'static str],
            subcommands: &'static [&'static str],
            summary: &'static str,
            show_in_top_help: bool,
        }

        const SPECS: &[ForgeSpec] = &[
            ForgeSpec {
                name: "auth",
                aliases: &[],
                subcommands: &["login", "logout", "status", "token"],
                summary: "Authenticate with a forge host",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "pr",
                aliases: &[],
                subcommands: &[
                    "list", "view", "create", "checkout", "merge", "review", "diff", "checks",
                    "close", "reopen",
                ],
                summary: "Manage pull requests",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "issue",
                aliases: &[],
                subcommands: &[
                    "list", "view", "create", "edit", "comment", "close", "reopen",
                ],
                summary: "Manage issues",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "release",
                aliases: &[],
                subcommands: &["list", "view", "create", "download", "upload", "delete"],
                summary: "Manage releases",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "run",
                aliases: &[],
                subcommands: &["list", "view", "watch", "rerun", "cancel"],
                summary: "Inspect and manage workflow runs",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "workflow",
                aliases: &[],
                subcommands: &["list", "view", "run", "enable", "disable"],
                summary: "Inspect and trigger forge workflows",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "cache",
                aliases: &[],
                subcommands: &["list", "delete"],
                summary: "Manage forge action caches",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "secret",
                aliases: &[],
                subcommands: &["list", "set", "delete"],
                summary: "Manage repository and organization secrets",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "variable",
                aliases: &[],
                subcommands: &["list", "get", "set", "delete"],
                summary: "Manage repository and organization variables",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "label",
                aliases: &[],
                subcommands: &["list", "create", "edit", "delete"],
                summary: "Manage labels",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "milestone",
                aliases: &[],
                subcommands: &["list", "create", "edit", "delete"],
                summary: "Manage milestones",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "search",
                aliases: &[],
                subcommands: &["issues", "prs", "repos", "code", "commits"],
                summary: "Search issues, pull requests, repositories, code, and commits",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "api",
                aliases: &[],
                subcommands: &[],
                summary: "Make an authenticated forge API request",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "org",
                aliases: &[],
                subcommands: &["list"],
                summary: "Manage organizations",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "ruleset",
                aliases: &["rs"],
                subcommands: &["list", "view", "check"],
                summary: "Inspect repository rulesets (alias: rs)",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "ssh-key",
                aliases: &[],
                subcommands: &["list", "add", "delete"],
                summary: "Manage SSH keys",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "gpg-key",
                aliases: &[],
                subcommands: &["list", "add", "delete"],
                summary: "Manage GPG keys",
                show_in_top_help: true,
            },
            ForgeSpec {
                name: "alias",
                aliases: &[],
                subcommands: &["list", "set", "delete"],
                summary: "Manage command aliases",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "co",
                aliases: &[],
                subcommands: &[],
                summary: "Shorthand for `pr checkout`",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "browse",
                aliases: &[],
                subcommands: &[],
                summary: "Print the forge URL for the current repository",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "gist",
                aliases: &[],
                subcommands: &["list", "view", "create", "edit", "delete"],
                summary: "Manage gists",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "discussion",
                aliases: &[],
                subcommands: &["list", "view", "create"],
                summary: "Manage repository discussions",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "project",
                aliases: &[],
                subcommands: &["list", "view", "create"],
                summary: "Manage forge projects",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "skill",
                aliases: &[],
                subcommands: &["list"],
                summary: "List forge skills",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "agent-task",
                aliases: &[],
                subcommands: &["list"],
                summary: "List forge agent tasks",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "preview",
                aliases: &[],
                subcommands: &["list"],
                summary: "List forge previews",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "licenses",
                aliases: &[],
                subcommands: &["list"],
                summary: "Print common SPDX license identifiers",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "attestation",
                aliases: &[],
                subcommands: &["list"],
                summary: "List repository attestations",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "codespace",
                aliases: &[],
                subcommands: &["list"],
                summary: "Platform-specific codespaces command",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "extension",
                aliases: &[],
                subcommands: &[],
                summary: "Platform-specific extensions command",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "copilot",
                aliases: &[],
                subcommands: &[],
                summary: "Platform-specific copilot command",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "event",
                aliases: &[],
                subcommands: &["list"],
                summary: "List repository events",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "inbox",
                aliases: &[],
                subcommands: &[],
                summary: "Forge status alias",
                show_in_top_help: false,
            },
            ForgeSpec {
                name: "forge-config",
                aliases: &[],
                subcommands: &[],
                summary: "Show forge client API, token, and data paths",
                show_in_top_help: false,
            },
        ];

        for spec in SPECS {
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
