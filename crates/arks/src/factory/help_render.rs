//! Dynamic help & machine-readable introspection renderer backed by [`CommandRegistry`].
//!
//! Renders personality-aware top-level `--help`, `arks kinetic --help`, per-command
//! summary help, and `arks help --json` (`arks-cli-help/v1`) directly from live
//! registered [`CommandMeta`] and [`FlagExtensionMeta`] entries.

use super::core::{
    CommandDomain, CommandMeta, CommandTier, FlagArity, FlagExtensionMeta, FlagSpec, LayerId,
    SubcommandMeta,
};
use super::effects::{EffectFlagSpec, command_effect_flags, command_effects, subcommand_effects};
use super::personality::Personality;
use super::registry::CommandRegistry;
use serde::Serialize;

#[derive(Debug, Serialize)]
struct HelpCatalogJson {
    schema: &'static str,
    version: &'static str,
    personality: &'static str,
    layers: Vec<&'static str>,
    domains: Vec<DomainJson>,
    commands: Vec<CommandJson>,
    flag_extensions: Vec<FlagExtensionJson>,
}

#[derive(Debug, Serialize)]
struct DomainJson {
    id: &'static str,
    title: &'static str,
    description: &'static str,
}

#[derive(Debug, Serialize)]
struct FlagJson {
    long: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    short: Option<char>,
    arity: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    value_name: Option<&'static str>,
    summary: &'static str,
}

#[derive(Debug, Serialize)]
struct EffectFlagJson {
    flag: &'static str,
    adds: &'static [&'static str],
    summary: &'static str,
}

#[derive(Debug, Serialize)]
struct SubcommandJson {
    name: &'static str,
    aliases: &'static [&'static str],
    summary: &'static str,
    effects: &'static [&'static str],
    flags: Vec<FlagJson>,
    subcommands: Vec<SubcommandJson>,
}

#[derive(Debug, Serialize)]
struct CommandJson {
    name: &'static str,
    layer: &'static str,
    domain: &'static str,
    tier: &'static str,
    canonical_path: &'static str,
    umbrella_subcommand: bool,
    aliases: &'static [&'static str],
    subcommands: &'static [&'static str],
    effects: &'static [&'static str],
    effect_flags: Vec<EffectFlagJson>,
    flags: Vec<FlagJson>,
    subcommand_tree: Vec<SubcommandJson>,
    strict_flags: bool,
    personalities: Vec<&'static str>,
    supports_json: bool,
    summary: &'static str,
}

#[derive(Debug, Serialize)]
struct FlagExtensionJson {
    target_command: &'static str,
    flag_syntax: &'static str,
    personalities: Vec<&'static str>,
    summary: &'static str,
}

fn flag_spec_to_json(spec: &FlagSpec) -> FlagJson {
    let (arity, value_name) = match spec.arity {
        FlagArity::Bool => ("bool", None),
        FlagArity::Value(v) => ("value", Some(v)),
        FlagArity::OptionalValue(v) => ("optional_value", Some(v)),
    };
    FlagJson {
        long: spec.normalized_long().unwrap_or(""),
        short: spec.short,
        arity,
        value_name,
        summary: spec.summary,
    }
}

fn effect_flag_to_json(spec: &EffectFlagSpec) -> EffectFlagJson {
    EffectFlagJson {
        flag: spec.flag,
        adds: spec.adds,
        summary: spec.summary,
    }
}

fn subcommand_meta_to_json(parent: &str, sub: &SubcommandMeta) -> SubcommandJson {
    SubcommandJson {
        name: sub.name,
        aliases: sub.aliases,
        summary: sub.summary,
        effects: subcommand_effects(parent, sub.name),
        flags: sub.flags.iter().map(flag_spec_to_json).collect(),
        subcommands: sub
            .subcommands
            .iter()
            .map(|child| subcommand_meta_to_json(parent, child))
            .collect(),
    }
}

fn format_flag_spec(spec: &FlagSpec) -> String {
    let mut label = match (spec.short, spec.normalized_long()) {
        (Some(s), Some(l)) => format!("-{s}, {l}"),
        (Some(s), None) => format!("-{s}"),
        (None, Some(l)) => l.to_string(),
        (None, None) => String::new(),
    };
    match spec.arity {
        FlagArity::Bool => {}
        FlagArity::Value(v) => {
            let trimmed = v.trim_start_matches('<').trim_end_matches('>');
            label.push_str(&format!(" <{trimmed}>"));
        }
        FlagArity::OptionalValue(v) => {
            let trimmed = v.trim_start_matches('<').trim_end_matches('>');
            label.push_str(&format!(" [<{trimmed}>]"));
        }
    }
    label
}

fn format_wrapped_csv(names: &[&str], indent: &str, max_width: usize) -> String {
    let mut out = String::new();
    let mut line = String::from(indent);
    for (idx, name) in names.iter().enumerate() {
        let sep = if idx + 1 < names.len() { ", " } else { "" };
        let piece_len = name.len() + sep.len();
        if line.len() > indent.len() && line.len() + piece_len > max_width {
            out.push_str(line.trim_end());
            out.push('\n');
            line.clear();
            line.push_str(indent);
        }
        line.push_str(name);
        line.push_str(sep);
    }
    if line.len() > indent.len() {
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Render personality-aware top-level help dynamically from registered commands.
pub fn render_top_help(registry: &CommandRegistry, personality: Personality) -> String {
    match personality {
        Personality::Arks => render_arks_top_help(registry),
        Personality::Git => render_git_top_help(registry),
        Personality::Gh => render_gh_top_help(registry),
    }
}

pub fn print_top_help(registry: &CommandRegistry, personality: Personality) {
    print!("{}", render_top_help(registry, personality));
}

/// Render an alphabetical listing of all commands visible under `personality`.
pub fn render_all_commands(registry: &CommandRegistry, personality: Personality) -> String {
    let mut cmds: Vec<_> = registry.commands_for(personality).collect();
    cmds.sort_by_key(|m| m.name);
    let mut out = String::from("Available commands:\n");
    for m in cmds {
        out.push_str(&format!(
            "  {:<20}{}\n",
            m.name,
            m.effective_summary(personality)
        ));
    }
    out
}

pub fn print_all_commands(registry: &CommandRegistry, personality: Personality) {
    print!("{}", render_all_commands(registry, personality));
}

fn render_arks_top_help(registry: &CommandRegistry) -> String {
    let mut out = String::from(
        "arks — Git-compatible CLI, Kinetic VCS engine, forge client, and self-hosted Git server\n\
         \n\
         Usage:\n\
           arks [--version] [--help] [-C <path>] [-c <name>=<value>] [--at-op <op>] <command> [<args>]\n\
           arks help [<command> | --json]\n\
         \n\
         Classic Git (100% drop-in via `alias git=arks` or `arks shim install`):\n",
    );

    let git_names: Vec<&str> = registry
        .commands_for(Personality::Arks)
        .filter(|m| m.domain == CommandDomain::ClassicGit && m.show_in_top_help)
        .map(|m| {
            if m.name == "gui" {
                "gui (terminal git-gui)"
            } else {
                m.name
            }
        })
        .collect();
    out.push_str(&format_wrapped_csv(&git_names, "  ", 84));

    out.push_str(
        "\nKinetic Daily Flow & Stacks (v2.0; also reachable via `arks kinetic <cmd>`):\n",
    );
    for m in registry
        .commands_for(Personality::Arks)
        .filter(|m| m.domain == CommandDomain::KineticDaily && m.show_in_top_help)
    {
        out.push_str(&format!(
            "  {:<12}{}\n",
            m.name,
            m.effective_summary(Personality::Arks)
        ));
    }
    let ext_flags: Vec<&str> = registry
        .extensions_for(Personality::Arks)
        .map(|e| e.flag_syntax.strip_prefix("arks ").unwrap_or(e.flag_syntax))
        .collect();
    if !ext_flags.is_empty() {
        out.push_str(&format!(
            "  (Git extensions under `arks`: {})\n",
            ext_flags.join(", ")
        ));
    }

    out.push_str(
        "\nMulti-Agent Workspaces & Coordination (v2.0; also under `arks kinetic <cmd>`):\n",
    );
    for m in registry
        .commands_for(Personality::Arks)
        .filter(|m| m.domain == CommandDomain::MultiAgent && m.show_in_top_help)
    {
        out.push_str(&format!(
            "  {:<12}{}\n",
            m.name,
            m.effective_summary(Personality::Arks)
        ));
    }

    out.push_str("\nKinetic Admin & Advanced (`arks kinetic --help` lists all v2.0 commands):\n");
    for m in registry
        .commands_for(Personality::Arks)
        .filter(|m| m.domain == CommandDomain::KineticAdmin && m.show_in_top_help)
    {
        out.push_str(&format!(
            "  {:<12}{}\n",
            m.name,
            m.effective_summary(Personality::Arks)
        ));
    }

    out.push_str("\nForge, Self-Hosted Server & Ops:\n");
    let forge_names: Vec<&str> = registry
        .commands_for(Personality::Arks)
        .filter(|m| m.domain == CommandDomain::Forge && m.show_in_top_help)
        .map(|m| m.name)
        .collect();
    if !forge_names.is_empty() {
        out.push_str(&format!("  Forge:      {}\n", forge_names.join(", ")));
    }
    let server_parts: Vec<String> = registry
        .commands_for(Personality::Arks)
        .filter(|m| m.domain == CommandDomain::Server && m.show_in_top_help)
        .map(|m| match m.name {
            "serve" => "serve (HTTP/TLS, SSH, LFS, REST API & Web UI)".to_string(),
            "daemon" => "daemon (git://)".to_string(),
            other => other.to_string(),
        })
        .collect();
    if !server_parts.is_empty() {
        out.push_str(&format!("  Server:     {}\n", server_parts.join(", ")));
    }
    for m in registry
        .commands_for(Personality::Arks)
        .filter(|m| m.domain == CommandDomain::AgentBot && m.show_in_top_help)
    {
        out.push_str(&format!("  LLM Bot:    {} ({})\n", m.name, m.summary));
    }
    let ops_names: Vec<&str> = registry
        .commands_for(Personality::Arks)
        .filter(|m| m.domain == CommandDomain::Ops && m.show_in_top_help)
        .map(|m| m.name)
        .collect();
    if !ops_names.is_empty() {
        out.push_str(&format!("  Ops:        {}\n", ops_names.join(", ")));
    }

    out.push_str(
        "\nPersonality (drop-in compatibility):\n\
           ARKS_PERSONALITY=git|gh|arks (or symlink basename `git` / `gh` / `arks`)\n",
    );
    out
}

fn render_git_top_help(registry: &CommandRegistry) -> String {
    let mut out = String::from(
        "usage: git [--version] [--help] [-C <path>] [-c <name>=<value>]\n\
                    [--git-dir=<path>] [--work-tree=<path>] [--bare] [--no-pager]\n\
                    <command> [<args>]\n\
         \n\
         Everyday Git commands:\n",
    );
    let git_names: Vec<&str> = registry
        .commands_for(Personality::Git)
        .filter(|m| m.domain == CommandDomain::ClassicGit && m.show_in_top_help)
        .map(|m| m.name)
        .collect();
    out.push_str(&format_wrapped_csv(&git_names, "  ", 84));
    out.push_str(
        "\nDaemon & server helpers:\n\
           daemon, serve, http-backend, upload-pack, receive-pack\n\
         \n\
         Run `git <command> --help` for subcommand usage.\n",
    );
    out
}

fn render_gh_top_help(registry: &CommandRegistry) -> String {
    let mut out = String::from(
        "Work seamlessly with your Git forge from the command line.\n\
         \n\
         USAGE\n\
           gh <command> <subcommand> [flags]\n\
         \n\
         CORE COMMANDS\n",
    );
    for m in registry
        .commands_for(Personality::Gh)
        .filter(|m| m.layer == LayerId::Forge && m.show_in_top_help)
    {
        out.push_str(&format!("  {:<12}{}\n", m.name, m.summary));
    }
    out.push_str("\nADDITIONAL COMMANDS\n");
    for m in registry
        .commands_for(Personality::Gh)
        .filter(|m| m.layer == LayerId::Overlap && m.show_in_top_help)
    {
        out.push_str(&format!("  {:<12}{}\n", m.name, m.summary));
    }
    out
}

/// Render `arks kinetic --help` dynamically from registered umbrella commands & flag extensions.
pub fn render_kinetic_help(registry: &CommandRegistry) -> String {
    let mut out = String::from(
        "arks kinetic — Kinetic VCS v2.0 canonical umbrella (all v2.0 workflows in one namespace)\n\
         \n\
         Usage:\n\
           arks kinetic <subcommand> [<args>]\n\
           arks kinetic --help\n\
         \n\
         Lifecycle & Admin:\n\
           enable        Initialize `.git/arks/kinetic/` Kinetic mode in this repository (`--json`)\n\
           disable       Materialize stack & return cleanly to pure Git (`--branch`, `--detach`, `--purge`, `--json`)\n\
           status        Show Kinetic mode status, `@`, journal heads, K-DAG, leases (`--json`)\n\
           gc-journal    Compact K-Journal & prune unreachable metadata/keep-refs (`--retain <N>`, `--json`)\n",
    );

    let admin_cmds: Vec<&CommandMeta> = registry
        .umbrella_commands()
        .filter(|m| m.domain == CommandDomain::KineticAdmin)
        .collect();
    if !admin_cmds.is_empty() {
        out.push_str("\nAdvanced Graph & Cloud Sync (flat aliases also preserved):\n");
        for m in admin_cmds {
            out.push_str(&format!("  {:<14}{}\n", m.name, m.summary));
        }
    }

    let daily_cmds: Vec<&CommandMeta> = registry
        .umbrella_commands()
        .filter(|m| m.domain == CommandDomain::KineticDaily)
        .collect();
    if !daily_cmds.is_empty() {
        out.push_str(
            "\nDaily Flow & Stacks (1st-class shortcuts: `arks <cmd>` or `arks kinetic <cmd>`):\n",
        );
        for m in daily_cmds {
            out.push_str(&format!("  {:<14}{}\n", m.name, m.summary));
        }
    }

    let agent_cmds: Vec<&CommandMeta> = registry
        .umbrella_commands()
        .filter(|m| m.domain == CommandDomain::MultiAgent)
        .collect();
    if !agent_cmds.is_empty() {
        out.push_str("\nMulti-Agent Workspaces & Coordination (1st-class shortcuts: `arks <cmd>` or `arks kinetic <cmd>`):\n");
        for m in agent_cmds {
            out.push_str(&format!("  {:<14}{}\n", m.name, m.summary));
        }
    }

    let exts: Vec<&FlagExtensionMeta> = registry.extensions_for(Personality::Arks).collect();
    if !exts.is_empty() {
        out.push_str("\nGit Extension Flags (native `arks` personality only):\n");
        for e in exts {
            out.push_str(&format!("  {:<34} {}\n", e.flag_syntax, e.summary));
        }
    }

    out
}

pub fn print_kinetic_help(registry: &CommandRegistry) {
    print!("{}", render_kinetic_help(registry));
}

pub fn render_subcommand_help(personality: Personality, meta: &CommandMeta) -> String {
    let bin = personality.as_str();
    let mut out = format!(
        "usage: {bin} {} [<options>] [<args>]\n\n    {}\n",
        meta.name,
        meta.effective_summary(personality)
    );
    if !meta.subcommand_tree.is_empty() {
        out.push_str("\nSubcommands:\n");
        for sub in meta.subcommand_tree {
            out.push_str(&format!("  {:<16}{}\n", sub.name, sub.summary));
        }
    }
    if !meta.flags.is_empty() {
        out.push_str("\nOptions:\n");
        for f in meta.flags {
            let label = format_flag_spec(f);
            out.push_str(&format!("  {:<26}{}\n", label, f.summary));
        }
    }
    out
}

pub fn print_subcommand_help(personality: Personality, meta: &CommandMeta) {
    print!("{}", render_subcommand_help(personality, meta));
}

pub fn print_generic_git_subcommand_help(personality: Personality, cmd: &str) {
    let bin = personality.as_str();
    println!("usage: {bin} {cmd} [<options>] [<args>]");
    println!();
    println!("    Git-compatible subcommand (see `git-{cmd}(1)` / https://git-scm.com/docs)");
}

/// Build the `arks-cli-help/v1` JSON string dynamically from live `CommandRegistry` state.
pub fn render_help_json(
    registry: &CommandRegistry,
    personality: Personality,
) -> Result<String, String> {
    let commands: Vec<CommandJson> = registry
        .commands_for(personality)
        .filter(|m| m.tier != CommandTier::LowFreqAlias || m.layer == LayerId::Kinetic)
        .map(|m| {
            let flags = if !m.flags.is_empty() {
                m.flags.iter().map(flag_spec_to_json).collect()
            } else {
                m.completion_flags
                    .iter()
                    .map(|&f| FlagJson {
                        long: f,
                        short: None,
                        arity: "option",
                        value_name: None,
                        summary: "",
                    })
                    .collect()
            };
            CommandJson {
                name: m.name,
                layer: m.layer.as_str(),
                domain: m.domain.id(),
                tier: m.tier.as_str(),
                canonical_path: m.canonical_path,
                umbrella_subcommand: m.umbrella_subcommand,
                aliases: m.aliases,
                subcommands: m.subcommands,
                effects: command_effects(m.name),
                effect_flags: command_effect_flags(m.name)
                    .iter()
                    .map(effect_flag_to_json)
                    .collect(),
                flags,
                subcommand_tree: m
                    .subcommand_tree
                    .iter()
                    .map(|sub| subcommand_meta_to_json(m.name, sub))
                    .collect(),
                strict_flags: m.strict_flags,
                personalities: m.personalities.iter().map(|p| p.as_str()).collect(),
                supports_json: m.json_support,
                summary: m.effective_summary(personality),
            }
        })
        .collect();

    let flag_extensions: Vec<FlagExtensionJson> = registry
        .extensions_for(personality)
        .map(|e| FlagExtensionJson {
            target_command: e.target_command,
            flag_syntax: e.flag_syntax,
            personalities: e.personalities.iter().map(|p| p.as_str()).collect(),
            summary: e.summary,
        })
        .collect();

    let domains = match personality {
        Personality::Arks => vec![
            DomainJson {
                id: "classic-git",
                title: "Classic Git",
                description: "100% stock-Git compatible porcelain, plumbing, and LFS commands.",
            },
            DomainJson {
                id: "kinetic-daily",
                title: "Kinetic Daily Flow & Stacks",
                description: "First-class v2.0 stacked-commit, undo, revset, and interactive graph commands (also under `arks kinetic <cmd>`).",
            },
            DomainJson {
                id: "kinetic-agents",
                title: "Multi-Agent Workspaces & Coordination",
                description: "Isolated workspaces, speculative attested sandboxes, atomic swarm fan-in, and unified leases.",
            },
            DomainJson {
                id: "kinetic-admin",
                title: "Kinetic Admin & Advanced",
                description: "Kinetic lifecycle, journal compaction, megamerge composition, divergence convergence, and Commit Fabric sync.",
            },
            DomainJson {
                id: "forge-server-ops",
                title: "Forge, Self-Hosted Server & Ops",
                description: "Forge collaboration client, self-hosted Git/Forge server, git:// daemon, LLM review bot, and onboarding utilities.",
            },
        ],
        Personality::Git => vec![
            DomainJson {
                id: "classic-git",
                title: "Classic Git",
                description: "Stock-Git drop-in porcelain, plumbing, and daemon commands.",
            },
            DomainJson {
                id: "forge-server-ops",
                title: "Server & Daemon",
                description: "Git daemon and self-hosted server commands.",
            },
        ],
        Personality::Gh => vec![DomainJson {
            id: "forge-server-ops",
            title: "Forge Client",
            description: "GitHub-compatible and self-hosted arks forge client commands.",
        }],
    };

    let catalog = HelpCatalogJson {
        schema: "arks-cli-help/v1",
        version: env!("CARGO_PKG_VERSION"),
        personality: personality.as_str(),
        layers: registry.layer_ids().map(LayerId::as_str).collect(),
        domains,
        commands,
        flag_extensions,
    };

    serde_json::to_string_pretty(&catalog).map_err(|e| e.to_string())
}

pub fn print_help_json(registry: &CommandRegistry, personality: Personality) -> Result<(), String> {
    let out = render_help_json(registry, personality)?;
    println!("{out}");
    Ok(())
}
