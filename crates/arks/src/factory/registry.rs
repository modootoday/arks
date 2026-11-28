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

    // Cloud drop-in §O global options (git(1) §OPTIONS): `-C <path>` (cumulative),
    // `-c <name>=<value>`, `--no-pager` / `-P` / `-p` / `--paginate` (arks never pages).
    while let Some(first) = args.first().cloned() {
        match first.as_str() {
            "-C" | "-c" => {
                if args.len() < 2 {
                    eprintln!("error: option requires a value: {first}");
                    return ExitCodePolicy::map(personality, &[LayerOutcome::StubOrUsage]);
                }
                let val = args.remove(1);
                args.remove(0);
                if first == "-C" {
                    if !val.is_empty() {
                        if let Err(e) = env::set_current_dir(&val) {
                            eprintln!("fatal: cannot change to '{val}': {e}");
                            return ExitCodePolicy::map(personality, &[LayerOutcome::StubOrUsage]);
                        }
                    }
                } else {
                    arks_config::push_cli_override(&val);
                }
            }
            "--no-pager" | "-P" | "-p" | "--paginate" | "--no-optional-locks" => {
                args.remove(0);
            }
            _ => break,
        }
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
        print_help(personality);
        return ExitCode::SUCCESS;
    }
    if cmd == "version" {
        print_version(personality);
        return ExitCode::SUCCESS;
    }
    if matches!(cmd.as_str(), "completion" | "shim" | "doctor" | "migrate")
        && personality != Personality::Git
    {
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

    // OverlapFacade.
    if is_overlap_leaf(&cmd) {
        return dispatch_overlap(personality, &cmd, &args).exit;
    }

    // Exclusive forge leaves (flat) → arks-hub Partial stubs.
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

    // GitPorcelainLayer (+ daemon and remaining inventory).
    run_git_preserving(&cmd, &args)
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
