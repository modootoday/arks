//! `ServeLayer` (`serve`, `serve-http`, `daemon`) and `GitPorcelainLayer` (primary Git commands,
//! classic v1 `lease` under `git` personality, and 185-command Git matrix fallback).

use crate::cmd;
use crate::error::CliError;
use crate::factory::core::{
    ALL_PERSONALITIES, ARKS_AND_GIT, CommandContext, CommandDomain, CommandLayer, CommandMeta,
    CommandTier, FnCommand, GIT_ONLY, HelpMode, LayerId, cli_result_to_exit, wants_help_flag,
};
use crate::factory::exit_code::{ExitClass, LayerOutcome};
use crate::factory::git_dispatch::dispatch_git_leaf;
use crate::factory::help_render;
use crate::factory::registry::CommandRegistryBuilder;
use std::process::ExitCode;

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
                subcommands: &["config", "ssh-smoke"],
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
    if !suggestions.is_empty() {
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
        // Universal `--help` / `-h` for remaining Git plumbing/matrix leaves.
        let preserve_h = matches!(cmd, "grep" | "show-ref");
        if wants_help_flag(args, preserve_h) {
            help_render::print_generic_git_subcommand_help(ctx.personality, cmd);
            return Some(ExitCode::SUCCESS);
        }
        Some(run_git_leaf_with_suggestions(ctx, cmd, args))
    }
}
