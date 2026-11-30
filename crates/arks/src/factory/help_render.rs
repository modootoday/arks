//! Dynamic help & machine-readable introspection renderer backed by [`CommandRegistry`].
//!
//! Renders personality-aware top-level `--help`, per-command summary help, and
//! `arks help --json` (`arks-cli-help/v1`) directly from live registered
//! [`CommandMeta`] and [`FlagExtensionMeta`] entries (`v1.0` 7-layer domain).

use super::core::{CommandDomain, CommandMeta, CommandTier, LayerId};
use super::personality::Personality;
use super::registry::CommandRegistry;
use serde_json::json;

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

fn render_arks_top_help(registry: &CommandRegistry) -> String {
    let mut out = String::from(
        "arks — Git-compatible CLI, concurrency lease engine, forge client, and self-hosted Git server\n\
         \n\
         Usage:\n\
           arks [--version] [--help] [-C <path>] [-c <name>=<value>] <command> [<args>]\n\
           arks help [<command> | --json]\n\
         \n\
         Classic Git & Concurrency (100% drop-in via `alias git=arks` or `arks shim install`):\n",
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

pub fn print_subcommand_help(personality: Personality, meta: &CommandMeta) {
    let bin = personality.as_str();
    println!("usage: {bin} {} [<options>] [<args>]", meta.name);
    println!();
    println!("    {}", meta.effective_summary(personality));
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
    let commands: Vec<serde_json::Value> = registry
        .commands_for(personality)
        .filter(|m| m.tier != CommandTier::LowFreqAlias)
        .map(|m| {
            let personalities: Vec<&'static str> =
                m.personalities.iter().map(|p| p.as_str()).collect();
            json!({
                "name": m.name,
                "layer": m.layer.as_str(),
                "domain": m.domain.id(),
                "tier": m.tier.as_str(),
                "canonical_path": m.canonical_path,
                "aliases": m.aliases,
                "subcommands": m.subcommands,
                "personalities": personalities,
                "supports_json": m.json_support,
                "summary": m.effective_summary(personality),
            })
        })
        .collect();

    let flag_extensions: Vec<serde_json::Value> = registry
        .extensions_for(personality)
        .map(|e| {
            let personalities: Vec<&'static str> =
                e.personalities.iter().map(|p| p.as_str()).collect();
            json!({
                "target_command": e.target_command,
                "flag_syntax": e.flag_syntax,
                "personalities": personalities,
                "summary": e.summary,
            })
        })
        .collect();

    let domains = match personality {
        Personality::Arks => vec![
            json!({
                "id": "classic-git",
                "title": "Classic Git & Concurrency",
                "description": "100% stock-Git compatible porcelain, plumbing, LFS, and durable resource leases.",
            }),
            json!({
                "id": "forge-server-ops",
                "title": "Forge, Self-Hosted Server & Ops",
                "description": "Forge collaboration client, self-hosted Git/Forge server, git:// daemon, LLM review bot, and onboarding utilities.",
            }),
        ],
        Personality::Git => vec![
            json!({
                "id": "classic-git",
                "title": "Classic Git",
                "description": "Stock-Git drop-in porcelain, plumbing, and daemon commands.",
            }),
            json!({
                "id": "forge-server-ops",
                "title": "Server & Daemon",
                "description": "Git daemon and self-hosted server commands.",
            }),
        ],
        Personality::Gh => vec![json!({
            "id": "forge-server-ops",
            "title": "Forge Client",
            "description": "GitHub-compatible and self-hosted arks forge client commands.",
        })],
    };

    let layers: Vec<&'static str> = registry.layer_ids().map(LayerId::as_str).collect();
    let catalog = json!({
        "schema": "arks-cli-help/v1",
        "version": env!("CARGO_PKG_VERSION"),
        "personality": personality.as_str(),
        "layers": layers,
        "domains": domains,
        "commands": commands,
        "flag_extensions": flag_extensions,
    });

    serde_json::to_string_pretty(&catalog).map_err(|e| e.to_string())
}

pub fn print_help_json(registry: &CommandRegistry, personality: Personality) -> Result<(), String> {
    let out = render_help_json(registry, personality)?;
    println!("{out}");
    Ok(())
}
