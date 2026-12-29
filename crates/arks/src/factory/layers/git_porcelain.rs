//! `ServeLayer` (`serve`, `serve-http`, `daemon`) and `GitPorcelainLayer` (primary Git commands,
//! classic v1 `lease` under `git` personality, and 185-command Git matrix fallback).

use crate::cmd;
use crate::error::CliError;
use crate::factory::core::{
    ALL_PERSONALITIES, ARKS_AND_GIT, CommandContext, CommandDomain, CommandLayer, CommandMeta,
    CommandTier, FlagArity, FlagSpec, FnCommand, GIT_ONLY, HelpMode, LayerId, SubcommandMeta,
    cli_result_to_exit, wants_help_flag,
};
use crate::factory::exit_code::{ExitClass, LayerOutcome};
use crate::factory::git_dispatch::dispatch_git_leaf;
use crate::factory::help_render;
use crate::factory::registry::CommandRegistryBuilder;
use std::process::ExitCode;

const SERVE_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--root",
        short: None,
        arity: FlagArity::Value("dir"),
        summary: "Host multiple repositories under a root directory",
    },
    FlagSpec {
        long: "--listen",
        short: None,
        arity: FlagArity::Value("addr"),
        summary: "HTTP/HTTPS bind address (default 127.0.0.1:8080)",
    },
    FlagSpec {
        long: "--no-http",
        short: None,
        arity: FlagArity::Bool,
        summary: "Disable HTTP/HTTPS listener",
    },
    FlagSpec {
        long: "--no-ssh",
        short: None,
        arity: FlagArity::Bool,
        summary: "Disable in-process SSH listener",
    },
    FlagSpec {
        long: "--no-forge",
        short: None,
        arity: FlagArity::Bool,
        summary: "Disable JSON Forge API listener",
    },
    FlagSpec {
        long: "--no-web-ui",
        short: None,
        arity: FlagArity::Bool,
        summary: "Disable embedded SSR Forge Web UI",
    },
    FlagSpec {
        long: "--no-lfs",
        short: None,
        arity: FlagArity::Bool,
        summary: "Disable Git LFS Batch/object endpoint",
    },
    FlagSpec {
        long: "--allow-local-actions",
        short: None,
        arity: FlagArity::Bool,
        summary: "Enable opt-in local execution for .arks/workflows/*.yml",
    },
    FlagSpec {
        long: "--dumb-only",
        short: None,
        arity: FlagArity::Bool,
        summary: "Serve dumb HTTP only",
    },
    FlagSpec {
        long: "--basic-auth",
        short: None,
        arity: FlagArity::Value("user:pass"),
        summary: "Protect HTTP endpoints with Basic authentication",
    },
    FlagSpec {
        long: "--basic-auth-file",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Load Basic authentication credentials from file",
    },
    FlagSpec {
        long: "--tls-cert",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Enable in-process TLS with PEM certificate",
    },
    FlagSpec {
        long: "--tls-key",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "PEM private key for in-process TLS",
    },
    FlagSpec {
        long: "--ssh-host-key",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Operator Ed25519 SSH host key path",
    },
    FlagSpec {
        long: "--authorized-keys",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Operator SSH authorized_keys file path",
    },
    FlagSpec {
        long: "--forge-listen",
        short: None,
        arity: FlagArity::Value("addr"),
        summary: "JSON Forge API bind address (default 127.0.0.1:3920)",
    },
    FlagSpec {
        long: "--forge-data",
        short: None,
        arity: FlagArity::Value("dir"),
        summary: "JSON Forge API data directory",
    },
];

const SERVE_CONFIG_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "show",
        aliases: &[],
        summary: "Display active serve configuration",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "set",
        aliases: &[],
        summary: "Persist a serve configuration key",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "path",
        aliases: &[],
        summary: "Print the serve configuration file path",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "validate",
        aliases: &[],
        summary: "Validate serve configuration syntax and TLS/SSH settings",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "sync",
        aliases: &[],
        summary: "Synchronize serve configuration settings",
        flags: &[],
        subcommands: &[],
    },
];

const SERVE_SSH_SMOKE_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--listen",
        short: None,
        arity: FlagArity::Value("addr"),
        summary: "Bind address for SSH smoke probe",
    },
    FlagSpec {
        long: "--git-pack",
        short: None,
        arity: FlagArity::Bool,
        summary: "Exercise Git pack protocol over SSH during smoke probe",
    },
];

const SERVE_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "config",
        aliases: &[],
        summary: "Manage persisted serve configuration",
        flags: &[],
        subcommands: SERVE_CONFIG_SUBCOMMANDS,
    },
    SubcommandMeta {
        name: "ssh-smoke",
        aliases: &[],
        summary: "Run loopback SSH transport smoke check",
        flags: SERVE_SSH_SMOKE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "backup",
        aliases: &[],
        summary: "Create a backup archive of hosted repositories and forge state",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "restore",
        aliases: &[],
        summary: "Restore hosted repositories and forge state from backup",
        flags: &[],
        subcommands: &[],
    },
    SubcommandMeta {
        name: "openapi",
        aliases: &[],
        summary: "Print OpenAPI JSON specification for the embedded REST API",
        flags: &[],
        subcommands: &[],
    },
];

const SERVE_HTTP_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--listen",
        short: None,
        arity: FlagArity::Value("addr"),
        summary: "HTTP/HTTPS bind address",
    },
    FlagSpec {
        long: "--root",
        short: None,
        arity: FlagArity::Value("dir"),
        summary: "Host multiple repositories under a root directory",
    },
    FlagSpec {
        long: "--dumb-only",
        short: None,
        arity: FlagArity::Bool,
        summary: "Serve dumb HTTP only",
    },
    FlagSpec {
        long: "--basic-auth",
        short: None,
        arity: FlagArity::Value("user:pass"),
        summary: "Protect HTTP endpoints with Basic authentication",
    },
    FlagSpec {
        long: "--basic-auth-file",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Load Basic authentication credentials from file",
    },
    FlagSpec {
        long: "--tls-cert",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "PEM certificate path for HTTPS",
    },
    FlagSpec {
        long: "--tls-key",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "PEM private key path for HTTPS",
    },
];

const DAEMON_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        long: "--listen",
        short: None,
        arity: FlagArity::Value("host"),
        summary: "Listen on a specific IP address or hostname",
    },
    FlagSpec {
        long: "--port",
        short: None,
        arity: FlagArity::Value("n"),
        summary: "Listen on an alternative TCP port (default 9418)",
    },
    FlagSpec {
        long: "--base-path",
        short: None,
        arity: FlagArity::Value("path"),
        summary: "Remap all path requests relative to base path",
    },
    FlagSpec {
        long: "--export-all",
        short: None,
        arity: FlagArity::Bool,
        summary: "Allow pulling from all directories without git-daemon-export-ok",
    },
    FlagSpec {
        long: "--strict-paths",
        short: None,
        arity: FlagArity::Bool,
        summary: "Match paths strictly against the allowlist",
    },
    FlagSpec {
        long: "--verbose",
        short: None,
        arity: FlagArity::Bool,
        summary: "Log details about incoming connections and requested files",
    },
    FlagSpec {
        long: "--syslog",
        short: None,
        arity: FlagArity::Bool,
        summary: "Log to syslog instead of stderr",
    },
    FlagSpec {
        long: "--log-destination",
        short: None,
        arity: FlagArity::Value("dest"),
        summary: "Select log destination (stderr|syslog|none)",
    },
    FlagSpec {
        long: "--inetd",
        short: None,
        arity: FlagArity::Bool,
        summary: "Serve a single connection on stdin/stdout",
    },
    FlagSpec {
        long: "--detach",
        short: None,
        arity: FlagArity::Bool,
        summary: "Detach from shell and run in background",
    },
    FlagSpec {
        long: "--pid-file",
        short: None,
        arity: FlagArity::Value("file"),
        summary: "Write daemon process ID to file",
    },
    FlagSpec {
        long: "--reuseaddr",
        short: None,
        arity: FlagArity::Bool,
        summary: "Set SO_REUSEADDR before binding",
    },
    FlagSpec {
        long: "--max-connections",
        short: None,
        arity: FlagArity::Value("n"),
        summary: "Maximum concurrent client connections",
    },
    FlagSpec {
        long: "--timeout",
        short: None,
        arity: FlagArity::Value("n"),
        summary: "Timeout for individual sub-requests in seconds",
    },
    FlagSpec {
        long: "--init-timeout",
        short: None,
        arity: FlagArity::Value("n"),
        summary: "Timeout before initial client request in seconds",
    },
    FlagSpec {
        long: "--enable",
        short: None,
        arity: FlagArity::Value("service"),
        summary: "Enable site-wide service (upload-pack|upload-archive|receive-pack)",
    },
    FlagSpec {
        long: "--disable",
        short: None,
        arity: FlagArity::Value("service"),
        summary: "Disable site-wide service",
    },
    FlagSpec {
        long: "--user",
        short: None,
        arity: FlagArity::Value("user"),
        summary: "Drop privileges to user after binding",
    },
    FlagSpec {
        long: "--group",
        short: None,
        arity: FlagArity::Value("group"),
        summary: "Drop privileges to group after binding",
    },
];

pub struct ServeLayer;

impl CommandLayer for ServeLayer {
    fn id(&self) -> LayerId {
        LayerId::Serve
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "serve",
                aliases: &[],
                layer: LayerId::Serve,
                domain: CommandDomain::Server,
                tier: CommandTier::Core,
                personalities: ALL_PERSONALITIES,
                umbrella_subcommand: false,
                canonical_path: "arks serve",
                json_support: false,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["config", "ssh-smoke", "backup", "restore", "openapi"],
                flags: SERVE_FLAGS,
                completion_flags: &[],
                subcommand_tree: SERVE_SUBCOMMANDS,
                strict_flags: false,
                summary: "Self-hosted HTTP/TLS, SSH, LFS, REST API, and embedded Forge Web UI",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit(cmd::cmd_serve(args)),
        ));

        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "serve-http",
                aliases: &[],
                layer: LayerId::Serve,
                domain: CommandDomain::Server,
                tier: CommandTier::LowFreqAlias,
                personalities: ALL_PERSONALITIES,
                umbrella_subcommand: false,
                canonical_path: "arks serve-http",
                json_support: false,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: SERVE_HTTP_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Transitional HTTP-only Git server alias (prefer `arks serve --no-ssh --no-forge`)",
                arks_summary: None,
                show_in_top_help: false,
            },
            |_ctx, args| cli_result_to_exit(cmd::cmd_serve_http(args)),
        ));

        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "daemon",
                aliases: &[],
                layer: LayerId::Serve,
                domain: CommandDomain::Server,
                tier: CommandTier::Core,
                personalities: ARKS_AND_GIT,
                umbrella_subcommand: false,
                canonical_path: "arks daemon",
                json_support: false,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: DAEMON_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "A really simple server for Git repositories (`--listen`, `--port`, `--base-path`, `--export-all`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |_ctx, args| cli_result_to_exit(cmd::cmd_daemon(args)),
        ));
    }
}

pub struct GitPorcelainLayer;

fn run_git_leaf_with_suggestions(ctx: &CommandContext<'_>, cmd: &str, args: &[String]) -> ExitCode {
    match dispatch_git_leaf(cmd, args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Exit(code, m)) => {
            if !m.is_empty() {
                eprintln!("{m}");
            }
            if (m.contains("not a git command") || m.contains("unknown command"))
                && !m.contains("most similar")
            {
                emit_suggestions(ctx, cmd);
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
                emit_suggestions(ctx, cmd);
            }
            let _ = LayerOutcome::Failed;
            ExitCode::from(ExitClass::GenericFailure as u8)
        }
    }
}

fn emit_suggestions(ctx: &CommandContext<'_>, typo: &str) {
    let suggestions = ctx.registry.suggest_similar(ctx.personality, typo);
    // A command that exists has printed the error of its own arguments.
    if !suggestions.is_empty() && !suggestions.contains(&typo) {
        eprintln!("\nThe most similar command is");
        for s in suggestions {
            eprintln!("\t{s}");
        }
    }
}

struct GitSpec {
    name: &'static str,
    aliases: &'static [&'static str],
    summary: &'static str,
    arks_summary: Option<&'static str>,
    preserve_short_h: bool,
    show_in_top_help: bool,
}

const PRIMARY_GIT_SPECS: &[GitSpec] = &[
    GitSpec {
        name: "init",
        aliases: &["init-db"],
        summary: "Create an empty Git repository or reinitialize an existing one",
        arks_summary: Some(
            "Create an empty Git repository or reinitialize an existing one (`--kinetic` opts into Kinetic v2.0)",
        ),
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "clone",
        aliases: &[],
        summary: "Clone a repository into a new directory",
        arks_summary: Some(
            "Clone a repository into a new directory (`--profile <name>` applies `.arks/profiles/<name>.toml`)",
        ),
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "add",
        aliases: &["stage"],
        summary: "Add file contents to the index (`-A`, `-u`, `-p`, `-f`, `--chmod=+x|-x`, `-N`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "commit",
        aliases: &[],
        summary: "Record changes to the repository (`-m`, `-a`, `--amend`, `--no-edit`, `--allow-empty`, `-S`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "diff",
        aliases: &[],
        summary: "Show changes between commits, commit and working tree, etc. (`--cached`, `--stat`, `--name-only`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "log",
        aliases: &[],
        summary: "Show commit logs (`--oneline`, `--graph`, `--decorate`, `-n`, `--stat`, `--format`)",
        arks_summary: Some(
            "Show commit logs (`--oneline`, `--graph`, `--decorate`, `-n`, `--stat`, `--format`; Kinetic: `--smart`, `-r <revset>`)",
        ),
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "show",
        aliases: &[],
        summary: "Show various types of objects (`--stat`, `--name-only`, `--format`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "branch",
        aliases: &[],
        summary: "List, create, or delete branches (`-a`, `-r`, `-d`, `-D`, `-m`, `-M`, `-vv`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "switch",
        aliases: &[],
        summary: "Switch branches (`-c`, `-C`, `--orphan`, `--detach`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "checkout",
        aliases: &[],
        summary: "Switch branches or restore working tree files (`-b`, `-B`, `--orphan`, `--detach`, `-- <paths>`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "restore",
        aliases: &[],
        summary: "Restore working tree files (`--staged`, `--worktree`, `--source=<tree>`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "reset",
        aliases: &[],
        summary: "Reset current HEAD to the specified state (`--soft`, `--mixed`, `--hard`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "merge",
        aliases: &[],
        summary: "Join two or more development histories together (`--ff-only`, `--no-ff`, `--squash`, `--abort`, `--continue`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "rebase",
        aliases: &[],
        summary: "Reapply commits on top of another base tip (`-i`, `--onto`, `--abort`, `--continue`, `--skip`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "replay",
        aliases: &["replay-exp"],
        summary: "Replay commits on a new base without touching the working tree",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "cherry-pick",
        aliases: &[],
        summary: "Apply the changes introduced by some existing commits (`--no-commit`, `--abort`, `--continue`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "revert",
        aliases: &[],
        summary: "Revert some existing commits (`--no-commit`, `--abort`, `--continue`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "stash",
        aliases: &[],
        summary: "Stash the changes in a dirty working directory away (`push`, `pop`, `apply`, `list`, `drop`, `clear`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "tag",
        aliases: &[],
        summary: "Create, list, delete or verify a tag object (`-a`, `-s`, `-d`, `-l`, `-v`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "fetch",
        aliases: &[],
        summary: "Download objects and refs from another repository (`--all`, `--prune`, `--tags`, `--depth`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "pull",
        aliases: &[],
        summary: "Fetch from and integrate with another repository or a local branch (`--rebase`, `--ff-only`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "push",
        aliases: &[],
        summary: "Update remote refs along with associated objects (`-u`, `--force`, `--force-with-lease`, `--tags`, `--delete`)",
        arks_summary: Some(
            "Update remote refs (`-u`, `--force`, `--force-with-lease`, `--tags`, `--delete`; Kinetic: `--onto <branch>`)",
        ),
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "remote",
        aliases: &[],
        summary: "Manage set of tracked repositories (`add`, `remove`, `rename`, `get-url`, `set-url`, `-v`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "worktree",
        aliases: &[],
        summary: "Manage multiple working trees (`add`, `list`, `remove`, `prune`, `move`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "submodule",
        aliases: &[],
        summary: "Initialize, update or inspect submodules (`add`, `status`, `init`, `update`, `deinit`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "subtree",
        aliases: &[],
        summary: "Merge subtrees together and split repository into subtrees",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "maintenance",
        aliases: &[],
        summary: "Run tasks to optimize Git repository data",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "refs",
        aliases: &[],
        summary: "Low-level access to repository refs",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "lfs",
        aliases: &[],
        summary: "Manage large files with native Git LFS (`track`, `untrack`, `ls-files`, `pointer`, `clean`, `smudge`, `fetch`, `push`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: true,
    },
    GitSpec {
        name: "gui",
        aliases: &["gui.tcl"],
        summary: "Terminal interactive git-gui",
        arks_summary: Some(
            "Terminal interactive git-gui (use `arks ui` for the browser Kinetic Graph UI)",
        ),
        preserve_short_h: false,
        show_in_top_help: true,
    },
    // Secondary porcelain & plumbing (in catalog, completions, typo suggestions, and `--help`)
    GitSpec {
        name: "am",
        aliases: &[],
        summary: "Apply a series of patches from a mailbox",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "apply",
        aliases: &[],
        summary: "Apply a patch to files and/or to the index",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "archive",
        aliases: &[],
        summary: "Create an archive of files from a named tree (`--format=tar|zip`, `--prefix`, `-o`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "bisect",
        aliases: &[],
        summary: "Use binary search to find the commit that introduced a bug",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "blame",
        aliases: &["annotate"],
        summary: "Show what revision and author last modified each line of a file",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "bundle",
        aliases: &[],
        summary: "Move objects and refs by archive",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "cat-file",
        aliases: &[],
        summary: "Provide content or type and size information for repository objects (`-t`, `-s`, `-p`, `-e`, `--batch`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "clean",
        aliases: &[],
        summary: "Remove untracked files from the working tree",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "describe",
        aliases: &[],
        summary: "Give an object a human readable name based on an available ref",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "format-patch",
        aliases: &[],
        summary: "Prepare patches for e-mail submission",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "fsck",
        aliases: &["fsck-objects"],
        summary: "Verify the connectivity and validity of the objects in the database (`--full`, `--strict`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "gc",
        aliases: &[],
        summary: "Cleanup unnecessary files and optimize the local repository (`--aggressive`, `--prune`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "grep",
        aliases: &[],
        summary: "Print lines matching a pattern (`-n`, `-i`, `-l`, `-c`, `-h`, `-E`, `-F`)",
        arks_summary: None,
        preserve_short_h: true,
        show_in_top_help: false,
    },
    GitSpec {
        name: "hash-object",
        aliases: &[],
        summary: "Compute object ID and optionally create an object (`-w`, `-t`, `--stdin`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "ls-files",
        aliases: &[],
        summary: "Show information about files in the index and the working tree (`-s`, `-o`, `-m`, `-d`, `-z`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "ls-remote",
        aliases: &[],
        summary: "List references in a remote repository",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "ls-tree",
        aliases: &[],
        summary: "List the contents of a tree object (`-r`, `-t`, `--name-only`, `--full-tree`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "mv",
        aliases: &[],
        summary: "Move or rename a file, a directory, or a symlink",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "notes",
        aliases: &[],
        summary: "Add or inspect object notes",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "reflog",
        aliases: &[],
        summary: "Manage reflog information",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "repack",
        aliases: &[],
        summary: "Pack unpacked objects in a repository (`-a`, `-d`, `-f`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "rev-list",
        aliases: &[],
        summary: "Lists commit objects in reverse chronological order",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "rev-parse",
        aliases: &[],
        summary: "Pick out and massage parameters (`--show-toplevel`, `--git-dir`, `--abbrev-ref`, `--verify`)",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "rm",
        aliases: &[],
        summary: "Remove files from the working tree and from the index",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "shortlog",
        aliases: &[],
        summary: "Summarize git log output",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "show-ref",
        aliases: &[],
        summary: "List references in a local repository",
        arks_summary: None,
        preserve_short_h: true,
        show_in_top_help: false,
    },
    GitSpec {
        name: "sparse-checkout",
        aliases: &[],
        summary: "Reduce your working tree to a subset of tracked files",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
    GitSpec {
        name: "lock",
        aliases: &[],
        summary: "Manage advisory path and ref lock state",
        arks_summary: None,
        preserve_short_h: false,
        show_in_top_help: false,
    },
];

fn git_completion_flags(name: &str) -> &'static [&'static str] {
    match name {
        "init" => &[
            "--bare",
            "--initial-branch",
            "-b",
            "--object-format",
            "--ref-format",
        ],
        "clone" => &[
            "--bare",
            "--branch",
            "--depth",
            "--no-checkout",
            "--origin",
            "--recursive",
        ],
        "add" => &[
            "--all",
            "-A",
            "--update",
            "-u",
            "--patch",
            "-p",
            "--force",
            "-f",
            "--intent-to-add",
            "-N",
        ],
        "commit" => &[
            "--message",
            "-m",
            "--all",
            "-a",
            "--amend",
            "--no-edit",
            "--allow-empty",
            "--signoff",
            "-s",
            "-S",
        ],
        "diff" => &[
            "--cached",
            "--staged",
            "--stat",
            "--name-only",
            "--name-status",
            "--color",
        ],
        "log" => &[
            "--oneline",
            "--graph",
            "--decorate",
            "--stat",
            "--format",
            "--all",
            "-n",
        ],
        "branch" => &[
            "--all",
            "-a",
            "--remotes",
            "-r",
            "--delete",
            "-d",
            "-D",
            "--move",
            "-m",
            "-M",
            "-vv",
        ],
        "switch" => &["--create", "-c", "-C", "--detach", "--orphan"],
        "checkout" => &["-b", "-B", "--detach", "--orphan", "--force"],
        "restore" => &["--staged", "--worktree", "--source"],
        "reset" => &["--soft", "--mixed", "--hard"],
        "merge" => &["--ff-only", "--no-ff", "--squash", "--abort", "--continue"],
        "rebase" => &[
            "--interactive",
            "-i",
            "--onto",
            "--abort",
            "--continue",
            "--skip",
        ],
        "push" => &[
            "--set-upstream",
            "-u",
            "--force",
            "--force-with-lease",
            "--tags",
            "--delete",
        ],
        "pull" => &["--rebase", "--ff-only", "--no-ff", "--tags"],
        "fetch" => &["--all", "--prune", "--tags", "--depth"],
        "tag" => &["-a", "-s", "-d", "-l", "-v", "-m"],
        _ => &[],
    }
}

impl CommandLayer for GitPorcelainLayer {
    fn id(&self) -> LayerId {
        LayerId::Git
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        for spec in PRIMARY_GIT_SPECS {
            builder.register_command(FnCommand::new(
                CommandMeta {
                    name: spec.name,
                    aliases: spec.aliases,
                    layer: LayerId::Git,
                    domain: CommandDomain::ClassicGit,
                    tier: CommandTier::Core,
                    personalities: ARKS_AND_GIT,
                    umbrella_subcommand: false,
                    canonical_path: spec.name,
                    json_support: false,
                    help_mode: HelpMode::CatalogSummary,
                    preserve_short_h: spec.preserve_short_h,
                    subcommands: &[],
                    flags: &[],
                    completion_flags: git_completion_flags(spec.name),
                    subcommand_tree: &[],
                    strict_flags: false,
                    summary: spec.summary,
                    arks_summary: spec.arks_summary,
                    show_in_top_help: spec.show_in_top_help,
                },
                |ctx, args| run_git_leaf_with_suggestions(ctx, ctx.invoked_as, args),
            ));
        }

        // Under `git` personality, preserve v1.x durable resource `lease` semantics unchanged.
        // (`KineticLayer` registers unified v1+v2 `lease` for `arks` personality.)
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "lease",
                aliases: &[],
                layer: LayerId::Git,
                domain: CommandDomain::ClassicGit,
                tier: CommandTier::Core,
                personalities: GIT_ONLY,
                umbrella_subcommand: false,
                canonical_path: "git lease",
                json_support: false,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["grant", "list", "inspect", "release", "expire"],
                flags: &[],
                completion_flags: &["--holder", "--ttl-secs", "--json"],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Durable resource lease table (`grant`, `list`, `inspect`, `release`, `expire`)",
                arks_summary: None,
                show_in_top_help: false,
            },
            |ctx, args| run_git_leaf_with_suggestions(ctx, "lease", args),
        ));

        // Under `git` personality, preserve v1.x Git 2.54+ host-skew `history` (`reword`)
        // semantics unchanged and never expose Kinetic `status|export|import|sync`.
        // (`KineticLayer` registers unified v1+v2 `history` for `arks` personality.)
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "history",
                aliases: &[],
                layer: LayerId::Git,
                domain: CommandDomain::ClassicGit,
                tier: CommandTier::Core,
                personalities: GIT_ONLY,
                umbrella_subcommand: false,
                canonical_path: "git history",
                json_support: false,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["reword"],
                flags: &[],
                completion_flags: &["-m", "--message"],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Rewrite commit history helpers (`reword`)",
                arks_summary: None,
                show_in_top_help: false,
            },
            |_ctx, args| cli_result_to_exit(crate::cmd::cmd_history(args)),
        ));
    }

    fn fallback_dispatch(
        &self,
        ctx: &CommandContext<'_>,
        cmd: &str,
        args: &[String],
    ) -> Option<ExitCode> {
        // Universal `--help` / `-h` for remaining Git plumbing/matrix leaves,
        // except `update` (`cmd::cmd_update` exits 1) and `gitk` (native usage output).
        let preserve_h = matches!(cmd, "grep" | "show-ref");
        if !matches!(cmd, "update" | "gitk") && wants_help_flag(args, preserve_h) {
            help_render::print_generic_git_subcommand_help(ctx.personality, cmd);
            return Some(ExitCode::SUCCESS);
        }
        Some(run_git_leaf_with_suggestions(ctx, cmd, args))
    }
}
