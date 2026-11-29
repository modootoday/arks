//! CommandLayer Registry skeleton — personality → exclusive / overlap dispatch.
//! Cite: `.spec/sot/arks-cli-personality-factory.sot.md`
//!
//! Flat forge leaves forward to `arks-hub` Partial stubs (exit 2). Agent
//! forwards to `arks-agent` Partial stubs. Design ≠ Claimed.

use super::exit_code::{ExitClass, ExitCodePolicy, LayerOutcome};
use super::git_dispatch::{
    dispatch_git_leaf, is_exclusive_forge_leaf, is_overlap_leaf, is_serve_leaf,
};
use super::overlap::dispatch_overlap;
use super::personality::{Personality, resolve_personality};
use std::env;
use std::process::ExitCode;

const HELP: &str = "\
arks — Git-compatible CLI, forge client, and self-hosted Git server

Usage:
  arks [--version] [--help] [-C <path>] [-c <name>=<value>] <command> [<args>]

Everyday Git commands:
  init, clone, status, add, commit, diff, log, show, branch, switch, checkout,
  merge, rebase, replay, cherry-pick, revert, reset, restore, stash, tag,
  fetch, pull, push, remote, worktree, submodule, subtree, maintenance, refs, lfs

Forge & collaboration commands (GitHub-compatible & self-hosted):
  auth, pr, issue, repo, release, run, workflow, cache, secret, variable,
  label, search, api, org, ruleset, ssh-key, gpg-key

Self-hosted server & daemon:
  serve       Self-hosted HTTP/TLS, SSH, LFS, REST API, and embedded Forge Web UI
  daemon      Git protocol daemon (git://)

Onboarding & diagnostics:
  completion  Generate shell completions (bash | zsh | fish | powershell)
  shim        Install or remove `git` / `gh` drop-in symlinks
  doctor      Diagnose binary, PATH, personality, SSH, TLS, and repo health

Personality (drop-in compatibility):
  ARKS_PERSONALITY=git|gh|arks (or symlink basename `git` / `gh` / `arks`)
";

/// Top-level argv dispatch after personality resolution.
pub fn dispatch_argv() -> ExitCode {
    let argv0 = env::args().next();
    let personality = match resolve_personality(argv0.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCodePolicy::from_class(ExitClass::StubOrUsage);
        }
    };
    arks_hub::set_gh_faithful_exit(personality == Personality::Gh);

    let mut args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty()
        || args.first().map(String::as_str) == Some("--help")
        || args.first().map(String::as_str) == Some("-h")
    {
        print_help(personality);
        return ExitCode::SUCCESS;
    }
    if args.first().map(String::as_str) == Some("--version") {
        print_version(personality);
        return ExitCode::SUCCESS;
    }

    // Full `git(1) §OPTIONS` global options: `-C <path>` / `-C<path>`, `-c <k>=<v>` / `-c<k>=<v>`,
    // `--git-dir[=]<path>`, `--work-tree[=]<path>`, `--bare`, `--namespace[=]<ns>`,
    // `--config-env[=]<k>=<env>`, `--exec-path[=<p>]`, `--html-path`, `--man-path`, `--info-path`,
    // `--literal-pathspecs`, `--glob-pathspecs`, `--noglob-pathspecs`, `--icase-pathspecs`,
    // `--no-replace-objects`, `--no-pager`/`-P`/`-p`/`--paginate`, `--no-optional-locks`,
    // and `-v`/`--version`/`--help`/`-h` even after other global options.
    let mut bare_flag = false;
    let mut explicit_git_dir = false;
    while let Some(first) = args.first().cloned() {
        let take_opt_val = |args: &mut Vec<String>, flag: &str| -> Result<String, ExitCode> {
            if args.len() < 2 {
                eprintln!("error: option requires a value: {flag}");
                return Err(ExitCodePolicy::map(
                    personality,
                    &[LayerOutcome::StubOrUsage],
                ));
            }
            let val = args.remove(1);
            args.remove(0);
            Ok(val)
        };
        if first == "-v" || first == "--version" {
            print_version(personality);
            return ExitCode::SUCCESS;
        }
        if first == "--help" || first == "-h" {
            print_help(personality);
            return ExitCode::SUCCESS;
        }
        if first == "--exec-path" {
            let dir = env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.display().to_string()))
                .unwrap_or_else(|| "/usr/local/bin".to_string());
            println!("{dir}");
            return ExitCode::SUCCESS;
        }
        if let Some(p) = first.strip_prefix("--exec-path=") {
            let _ = p;
            args.remove(0);
            continue;
        }
        if matches!(first.as_str(), "--html-path" | "--man-path" | "--info-path") {
            let sub = first.trim_start_matches("--").trim_end_matches("-path");
            println!("/usr/share/doc/arks/{sub}");
            return ExitCode::SUCCESS;
        }
        if first == "-C" {
            let val = match take_opt_val(&mut args, "-C") {
                Ok(v) => v,
                Err(code) => return code,
            };
            if !val.is_empty() {
                if let Err(e) = env::set_current_dir(&val) {
                    eprintln!("fatal: cannot change to '{val}': {e}");
                    return ExitCodePolicy::map(personality, &[LayerOutcome::StubOrUsage]);
                }
            }
            continue;
        }
        if let Some(val) = first.strip_prefix("-C") {
            if !val.is_empty() {
                args.remove(0);
                if let Err(e) = env::set_current_dir(val) {
                    eprintln!("fatal: cannot change to '{val}': {e}");
                    return ExitCodePolicy::map(personality, &[LayerOutcome::StubOrUsage]);
                }
                continue;
            }
        }
        if first == "-c" {
            let val = match take_opt_val(&mut args, "-c") {
                Ok(v) => v,
                Err(code) => return code,
            };
            arks_config::push_cli_override(&val);
            continue;
        }
        if let Some(val) = first.strip_prefix("-c") {
            if !val.is_empty() {
                args.remove(0);
                arks_config::push_cli_override(val);
                continue;
            }
        }
        if first == "--config-env" {
            let val = match take_opt_val(&mut args, "--config-env") {
                Ok(v) => v,
                Err(code) => return code,
            };
            if let Some((k, env_name)) = val.split_once('=') {
                if let Ok(env_val) = env::var(env_name) {
                    arks_config::push_cli_override(&format!("{k}={env_val}"));
                }
            }
            continue;
        }
        if let Some(val) = first.strip_prefix("--config-env=") {
            args.remove(0);
            if let Some((k, env_name)) = val.split_once('=') {
                if let Ok(env_val) = env::var(env_name) {
                    arks_config::push_cli_override(&format!("{k}={env_val}"));
                }
            }
            continue;
        }
        if first == "--git-dir" {
            let val = match take_opt_val(&mut args, "--git-dir") {
                Ok(v) => v,
                Err(code) => return code,
            };
            crate::util::set_cli_git_dir(std::path::PathBuf::from(val));
            explicit_git_dir = true;
            continue;
        }
        if let Some(val) = first.strip_prefix("--git-dir=") {
            args.remove(0);
            crate::util::set_cli_git_dir(std::path::PathBuf::from(val));
            explicit_git_dir = true;
            continue;
        }
        if first == "--work-tree" {
            let val = match take_opt_val(&mut args, "--work-tree") {
                Ok(v) => v,
                Err(code) => return code,
            };
            crate::util::set_cli_work_tree(std::path::PathBuf::from(val));
            continue;
        }
        if let Some(val) = first.strip_prefix("--work-tree=") {
            args.remove(0);
            crate::util::set_cli_work_tree(std::path::PathBuf::from(val));
            continue;
        }
        if first == "--bare" {
            args.remove(0);
            bare_flag = true;
            continue;
        }
        if first == "--namespace" {
            if take_opt_val(&mut args, "--namespace").is_err() {
                return ExitCodePolicy::map(personality, &[LayerOutcome::StubOrUsage]);
            }
            continue;
        }
        if first.starts_with("--namespace=") {
            args.remove(0);
            continue;
        }
        if personality == Personality::Arks && first == "--at-op" {
            let val = match take_opt_val(&mut args, "--at-op") {
                Ok(v) => v,
                Err(code) => return code,
            };
            crate::cmd::kinetic::set_at_op_override(Some(val));
            continue;
        }
        if personality == Personality::Arks {
            if let Some(val) = first.strip_prefix("--at-op=") {
                crate::cmd::kinetic::set_at_op_override(Some(val.to_string()));
                args.remove(0);
                continue;
            }
        }
        if matches!(
            first.as_str(),
            "--no-pager"
                | "-P"
                | "-p"
                | "--paginate"
                | "--no-optional-locks"
                | "--literal-pathspecs"
                | "--glob-pathspecs"
                | "--noglob-pathspecs"
                | "--icase-pathspecs"
                | "--no-replace-objects"
        ) {
            args.remove(0);
            continue;
        }
        break;
    }
    if bare_flag && !explicit_git_dir {
        crate::util::set_cli_git_dir(std::path::PathBuf::from("."));
    }
    if args.is_empty() {
        print_help(personality);
        return ExitCode::SUCCESS;
    }
    let cmd = args.remove(0);
    if cmd.starts_with('-') {
        eprintln!("error: unsupported global option: {cmd}");
        // Peer drop-in: git collapses usage to exit 1; gh/arks keep stub/usage 2.
        return match personality {
            Personality::Git => ExitCodePolicy::map(personality, &[LayerOutcome::StubOrUsage]),
            Personality::Gh | Personality::Arks => {
                ExitCodePolicy::from_class(ExitClass::StubOrUsage)
            }
        };
    }

    // Transitional HubAliasLayer → arks-hub.
    if cmd == "hub" {
        return arks_hub::run_from_args(&args);
    }
    // AgentLayer → arks-agent Partial stubs.
    if cmd == "agent" {
        return arks_agent::run_from_args(&args);
    }

    if cmd == "help" {
        if let Some(target) = args.iter().find(|a| !a.starts_with('-')) {
            print_subcommand_help(personality, target);
        } else {
            print_help(personality);
        }
        return ExitCode::SUCCESS;
    }
    if cmd == "version" {
        print_version(personality);
        return ExitCode::SUCCESS;
    }
    if matches!(cmd.as_str(), "completion" | "shim" | "doctor" | "migrate")
        && personality != Personality::Git
    {
        if wants_subcommand_help(&cmd, &args) {
            print_subcommand_help(personality, &cmd);
            return ExitCode::SUCCESS;
        }
        let res = match cmd.as_str() {
            "completion" => crate::cmd::cmd_completion(&args),
            "shim" => crate::cmd::cmd_shim(&args),
            "doctor" => crate::cmd::cmd_doctor(&args),
            "migrate" => crate::cmd::cmd_migrate(&args),
            _ => unreachable!(),
        };
        return match res {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                if !e.to_string().is_empty() {
                    eprintln!("error: {e}");
                }
                ExitCode::from(1)
            }
        };
    }

    // Kinetic v2.0 K-Flow Layer (STRICTLY native `arks` personality; `git`/`gh` 100% untouched).
    if personality == Personality::Arks {
        if cmd == "init" && args.iter().any(|a| a == "--kinetic") {
            return match crate::cmd::kinetic::cmd_init_kinetic(&args) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    if !e.to_string().is_empty() {
                        eprintln!("error: {e}");
                    }
                    ExitCode::from(1)
                }
            };
        }
        if cmd == "clone"
            && args
                .iter()
                .any(|a| a == "--profile" || a.starts_with("--profile="))
        {
            return match crate::cmd::kinetic::ws::cmd_clone_with_profile(&args) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    if !e.to_string().is_empty() {
                        eprintln!("error: {e}");
                    }
                    ExitCode::from(1)
                }
            };
        }
        if cmd == "push"
            && args
                .iter()
                .any(|a| a == "--onto" || a.starts_with("--onto="))
        {
            return match crate::cmd::kinetic::push_onto::cmd_push_onto(&args) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    if !e.to_string().is_empty() {
                        eprintln!("error: {e}");
                    }
                    ExitCode::from(1)
                }
            };
        }
        if cmd == "log" && args.iter().any(|a| a == "--smart") {
            let filtered: Vec<String> = args
                .iter()
                .filter(|a| a.as_str() != "--smart")
                .cloned()
                .collect();
            return match crate::cmd::kinetic::sl::cmd_sl(&filtered) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::from(1)
                }
            };
        }
        if cmd == "log" && args.iter().any(|a| a == "-r" || a == "--revset") {
            if let Some(pos) = args.iter().position(|a| a == "-r" || a == "--revset") {
                if let Some(expr) = args.get(pos + 1) {
                    let mut rev_args = vec![expr.clone()];
                    if args.iter().any(|a| a == "--json") {
                        rev_args.push("--json".into());
                    }
                    return match crate::cmd::kinetic::revset_cmd::cmd_revset(&rev_args) {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(e) => {
                            eprintln!("error: {e}");
                            ExitCode::from(1)
                        }
                    };
                }
            }
        }
        if crate::cmd::kinetic::is_kinetic_leaf(&cmd) {
            if wants_subcommand_help(&cmd, &args) {
                print_subcommand_help(personality, &cmd);
                return ExitCode::SUCCESS;
            }
            return match crate::cmd::kinetic::dispatch_kinetic(&cmd, &args) {
                Ok(()) => ExitCode::SUCCESS,
                Err(crate::error::CliError::Usage(m)) => {
                    eprintln!("error: {m}");
                    ExitCodePolicy::from_class(ExitClass::StubOrUsage)
                }
                Err(e) => {
                    if !e.to_string().is_empty() {
                        eprintln!("error: {e}");
                    }
                    ExitCode::from(1)
                }
            };
        }
    }

    // OverlapFacade.
    if is_overlap_leaf(&cmd) {
        if wants_subcommand_help(&cmd, &args) {
            print_subcommand_help(personality, &cmd);
            return ExitCode::SUCCESS;
        }
        return dispatch_overlap(personality, &cmd, &args).exit;
    }

    // Exclusive forge leaves (flat) → arks-hub.
    if is_exclusive_forge_leaf(&cmd) {
        return dispatch_forge(personality, &cmd, &args);
    }

    // Serve tip leaf.
    if is_serve_leaf(&cmd) {
        return run_serve_leaf(&cmd, &args);
    }

    // Personality=gh should not pretend to own exclusive git porcelain.
    if personality == Personality::Gh {
        eprintln!(
            "error: `{cmd}` is not a gh-personality leaf; use ARKS_PERSONALITY=git|arks \
             or a forge leaf ([[sot:root/arks-cli-personality-factory]])"
        );
        return ExitCodePolicy::from_class(ExitClass::StubOrUsage);
    }

    // Universal Git subcommand `--help` / `-h` (preserving `grep -h` = `--no-filename`).
    if wants_subcommand_help(&cmd, &args) {
        print_subcommand_help(personality, &cmd);
        return ExitCode::SUCCESS;
    }

    // GitPorcelainLayer (+ daemon and remaining inventory).
    run_git_preserving(&cmd, &args)
}

fn wants_subcommand_help(cmd: &str, args: &[String]) -> bool {
    if cmd == "daemon" {
        return false;
    }
    for a in args {
        if a == "--" {
            break;
        }
        if a == "--help" {
            return true;
        }
        // `git grep -h` means `--no-filename`; `git show-ref -h` means `--head`.
        if a == "-h" && !matches!(cmd, "grep" | "show-ref") {
            return true;
        }
    }
    false
}

fn print_subcommand_help(personality: Personality, cmd: &str) {
    let bin = match personality {
        Personality::Git => "git",
        Personality::Gh => "gh",
        Personality::Arks => "arks",
    };
    let summary = match cmd {
        "init" => "Create an empty Git repository or reinitialize an existing one",
        "clone" => "Clone a repository into a new directory",
        "status" => {
            "Show the working tree status (`--short`, `--porcelain[=v1|v2]`, `--branch`, `-z`)"
        }
        "add" => "Add file contents to the index (`-A`, `-u`, `-p`, `-f`, `--chmod=+x|-x`, `-N`)",
        "commit" => {
            "Record changes to the repository (`-m`, `-a`, `--amend`, `--no-edit`, `--allow-empty`, `-S`)"
        }
        "diff" => {
            "Show changes between commits, commit and working tree, etc. (`--cached`, `--stat`, `--name-only`)"
        }
        "log" => {
            "Show commit logs (`--oneline`, `--graph`, `--decorate`, `-n`, `--stat`, `--format`)"
        }
        "show" => "Show various types of objects (`--stat`, `--name-only`, `--format`)",
        "branch" => "List, create, or delete branches (`-a`, `-r`, `-d`, `-D`, `-m`, `-M`, `-vv`)",
        "checkout" => {
            "Switch branches or restore working tree files (`-b`, `-B`, `--orphan`, `--detach`, `-- <paths>`)"
        }
        "switch" => "Switch branches (`-c`, `-C`, `--orphan`, `--detach`)",
        "restore" => "Restore working tree files (`--staged`, `--worktree`, `--source=<tree>`)",
        "merge" => {
            "Join two or more development histories together (`--ff-only`, `--no-ff`, `--squash`, `--abort`, `--continue`)"
        }
        "rebase" => {
            "Reapply commits on top of another base tip (`-i`, `--onto`, `--abort`, `--continue`, `--skip`)"
        }
        "cherry-pick" => {
            "Apply the changes introduced by some existing commits (`--no-commit`, `--abort`, `--continue`)"
        }
        "revert" => "Revert some existing commits (`--no-commit`, `--abort`, `--continue`)",
        "reset" => "Reset current HEAD to the specified state (`--soft`, `--mixed`, `--hard`)",
        "stash" => {
            "Stash the changes in a dirty working directory away (`push`, `pop`, `apply`, `list`, `drop`, `clear`)"
        }
        "tag" => "Create, list, delete or verify a tag object (`-a`, `-s`, `-d`, `-l`, `-v`)",
        "fetch" => {
            "Download objects and refs from another repository (`--all`, `--prune`, `--tags`, `--depth`)"
        }
        "pull" => {
            "Fetch from and integrate with another repository or a local branch (`--rebase`, `--ff-only`)"
        }
        "push" => {
            "Update remote refs along with associated objects (`-u`, `--force`, `--force-with-lease`, `--tags`, `--delete`)"
        }
        "remote" => {
            "Manage set of tracked repositories (`add`, `remove`, `rename`, `get-url`, `set-url`, `-v`)"
        }
        "worktree" => "Manage multiple working trees (`add`, `list`, `remove`, `prune`, `move`)",
        "submodule" => {
            "Initialize, update or inspect submodules (`add`, `status`, `init`, `update`, `deinit`)"
        }
        "archive" => {
            "Create an archive of files from a named tree (`--format=tar|zip`, `--prefix`, `-o`)"
        }
        "grep" => "Print lines matching a pattern (`-n`, `-i`, `-l`, `-c`, `-h`, `-E`, `-F`)",
        "rev-parse" => {
            "Pick out and massage parameters (`--show-toplevel`, `--git-dir`, `--abbrev-ref`, `--verify`)"
        }
        "ls-files" => {
            "Show information about files in the index and the working tree (`-s`, `-o`, `-m`, `-d`, `-z`)"
        }
        "ls-tree" => {
            "List the contents of a tree object (`-r`, `-t`, `--name-only`, `--full-tree`)"
        }
        "cat-file" => {
            "Provide content or type and size information for repository objects (`-t`, `-s`, `-p`, `-e`, `--batch`)"
        }
        "hash-object" => {
            "Compute object ID and optionally create an object (`-w`, `-t`, `--stdin`)"
        }
        "fsck" => {
            "Verify the connectivity and validity of the objects in the database (`--full`, `--strict`)"
        }
        "gc" => {
            "Cleanup unnecessary files and optimize the local repository (`--aggressive`, `--prune`)"
        }
        "repack" => "Pack unpacked objects in a repository (`-a`, `-d`, `-f`)",
        "config" => {
            "Get and set repository or global options (`--list`, `--get`, `--unset`, `--global`, `--local`)"
        }
        "daemon" => {
            "A really simple server for Git repositories (`--listen`, `--port`, `--base-path`, `--export-all`)"
        }
        "serve" => "Self-hosted HTTP/TLS, SSH, LFS, REST API, and embedded Forge Web UI",
        "completion" => "Generate shell completions (`bash | zsh | fish | powershell`)",
        "shim" => "Install or remove `git` / `gh` drop-in symlinks (`install`, `remove`, `status`)",
        "doctor" => "Diagnose binary, PATH, personality, SSH, TLS, and repo health (`--json`)",
        "migrate" => "Import issues, releases, and wiki pages into local arks forge store",
        "kinetic" => "Manage Kinetic v2.0 mode (`enable`, `status`, `gc-journal`, `lease`)",
        "sl" => "Render Kinetic Smartlog DAG (`-r <revset>`, `--all`, `--json`)",
        "draft" => {
            "Create an anonymous Kinetic draft revision (`[base]`, `-m`, `--intent`, `--task`)"
        }
        "next" => "Move working copy `@` to the next child revision in the stack",
        "prev" => "Move working copy `@` to the parent revision in the stack",
        "amend" => "Amend `@` or fold into ancestor (`--to <rev>`) and auto-restack descendants",
        "absorb" => {
            "Route working-copy hunks into owning mutable ancestors (`-n|--dry-run`, `--json`)"
        }
        "split" => "Split a revision by path (`--paths <p1,p2>`, `-m`, `--second`)",
        "fold" => "Fold adjacent revisions while preserving ChangeUid lineage (`--from`, `--into`)",
        "compose" => "Create a multi-parent integration workspace (`<rev1> <rev2>...`)",
        "converge" => "Resolve divergent revisions of a ChangeUid via algebraic merge",
        "undo" => "Undo K-Journal operations (`[N]`, `--preview`, `-i`)",
        "redo" => "Redo the most recent undo operation",
        "op" => {
            "Inspect or travel through K-Journal history (`log`, `restore <op>`, `revert <op>`)"
        }
        "conflict" => {
            "Inspect structured algebraic conflicts (`list`, `inspect [<rev>]`, `--json`)"
        }
        "revset" => "Evaluate declarative Kinetic Revset expressions (`<expr>`, `--json`)",
        _ => "Git-compatible subcommand (see `git-<cmd>(1)` / https://git-scm.com/docs)",
    };
    println!("usage: {bin} {cmd} [<options>] [<args>]");
    println!();
    println!("    {summary}");
}

fn dispatch_forge(personality: Personality, leaf: &str, args: &[String]) -> ExitCode {
    if personality == Personality::Git {
        eprintln!(
            "error: `{leaf}` is a forge leaf; not available under git personality \
             (set ARKS_PERSONALITY=arks|gh or invoke flat under arks)"
        );
        return ExitCodePolicy::from_class(ExitClass::StubOrUsage);
    }
    let mut hub_argv = Vec::with_capacity(args.len() + 1);
    hub_argv.push(leaf.to_string());
    hub_argv.extend(args.iter().cloned());
    arks_hub::run_from_args(&hub_argv)
}

fn run_git_preserving(cmd: &str, args: &[String]) -> ExitCode {
    match dispatch_git_leaf(cmd, args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(crate::error::CliError::Exit(code, m)) => {
            if !m.is_empty() {
                eprintln!("{m}");
            }
            if (m.contains("not a git command") || m.contains("unknown command"))
                && !m.contains("most similar")
            {
                let suggestions = crate::cmd::ergonomics::suggest_similar_commands(cmd);
                if !suggestions.is_empty() {
                    eprintln!("\nThe most similar command is");
                    for s in suggestions {
                        eprintln!("\t{s}");
                    }
                }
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
                let suggestions = crate::cmd::ergonomics::suggest_similar_commands(cmd);
                if !suggestions.is_empty() {
                    eprintln!("\nThe most similar command is");
                    for s in suggestions {
                        eprintln!("\t{s}");
                    }
                }
            }
            let _ = LayerOutcome::Failed;
            ExitCode::from(ExitClass::GenericFailure as u8)
        }
    }
}

fn run_serve_leaf(cmd: &str, args: &[String]) -> ExitCode {
    use crate::error::CliError;
    match dispatch_git_leaf(cmd, args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Usage(m)) | Err(CliError::NotImplemented(m)) => {
            eprintln!("error: {m}");
            ExitCodePolicy::from_class(ExitClass::StubOrUsage)
        }
        Err(CliError::Msg(m)) => {
            eprintln!("error: {m}");
            ExitCode::from(ExitClass::GenericFailure as u8)
        }
        Err(CliError::Exit(code, m)) => {
            if !m.is_empty() {
                eprintln!("{m}");
            }
            ExitCode::from(code)
        }
    }
}

fn print_version(personality: Personality) {
    // Under `git`/`gh` personality, report a peer-compatible base version so IDEs
    // (VS Code, JetBrains, Lazygit) and CI scripts checking `git >= 2.20` succeed.
    match personality {
        Personality::Git => {
            println!("git version 2.39.5.arks.{}", env!("CARGO_PKG_VERSION"));
        }
        Personality::Gh => {
            println!("gh version 2.65.0-arks.{}", env!("CARGO_PKG_VERSION"));
        }
        Personality::Arks => {
            println!("arks version {}", env!("CARGO_PKG_VERSION"));
        }
    }
}

fn print_help(personality: Personality) {
    print!("{HELP}");
    if personality != Personality::Arks {
        eprintln!("\n(active personality: {})", personality.as_str());
    }
}
