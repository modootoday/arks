//! Global CLI option parser (`git(1) §OPTIONS` + `arks --at-op <op>`).
//!
//! Encapsulates pre-command flag handling (`-C`, `-c`, `--git-dir`, `--work-tree`,
//! `--bare`, `--namespace`, `--config-env`, `--exec-path`, `--html-path`, `--man-path`,
//! `--info-path`, `--no-pager`, `--at-op`, etc.) out of command routing.

use super::exit_code::{ExitClass, ExitCodePolicy, LayerOutcome};
use super::personality::Personality;
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

/// Parsed global CLI options carried inside [`super::core::CommandContext`].
#[derive(Debug, Default, Clone)]
pub struct GlobalOptions {
    pub bare: bool,
    pub explicit_git_dir: bool,
    pub at_op: Option<String>,
}

/// Outcome of parsing leading global options before the subcommand verb.
pub enum GlobalParseAction {
    PrintHelp,
    /// One line about the program itself.
    Print(String),
    PrintVersion {
        json: bool,
    },
    Exit(ExitCode),
    Dispatch {
        cmd: String,
        args: Vec<String>,
        opts: GlobalOptions,
    },
}

fn finish_version_action(personality: Personality, rest: &[String]) -> GlobalParseAction {
    if rest.is_empty() {
        return GlobalParseAction::PrintVersion { json: false };
    }
    if rest.len() == 1 && rest[0] == "--json" {
        return GlobalParseAction::PrintVersion { json: true };
    }
    if rest.iter().any(|a| a == "--help" || a == "-h") {
        return GlobalParseAction::PrintHelp;
    }
    let bad = rest
        .iter()
        .find(|a| a.as_str() != "--json")
        .map(String::as_str)
        .unwrap_or("--unknown");
    if rest.iter().any(|a| a == "--json") {
        let err =
            crate::error::CliError::Usage(format!("unexpected argument `{bad}` for `--version`"));
        println!("{}", crate::error::format_json_error(&err));
    } else {
        eprintln!("error: unexpected argument `{bad}` for `--version`");
    }
    GlobalParseAction::Exit(ExitCodePolicy::map(
        personality,
        &[LayerOutcome::StubOrUsage],
    ))
}

/// A directory of `-C` that cannot be entered ends every command with 128.
fn cannot_change_to(dir: &str, why: &std::io::Error) -> ExitCode {
    let why = crate::cmd::mail::plain_io(why);
    eprintln!("fatal: cannot change to '{dir}': {why}");
    ExitCode::from(128)
}

/// Parse leading global options, apply process-level Git/Kinetic overrides,
/// and return either an immediate action or the extracted `(cmd, args, opts)`.
pub fn parse_global_options(personality: Personality, mut args: Vec<String>) -> GlobalParseAction {
    if args.is_empty()
        || args.first().map(String::as_str) == Some("--help")
        || args.first().map(String::as_str) == Some("-h")
    {
        return GlobalParseAction::PrintHelp;
    }
    if args.first().map(String::as_str) == Some("--version") {
        return finish_version_action(personality, &args[1..]);
    }

    let mut opts = GlobalOptions::default();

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
            return finish_version_action(personality, &args[1..]);
        }
        if first == "--help" || first == "-h" {
            return GlobalParseAction::PrintHelp;
        }
        if first == "--exec-path" {
            let dir = env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.display().to_string()))
                .unwrap_or_else(|| "/usr/local/bin".to_string());
            return GlobalParseAction::Print(dir);
        }
        if first.starts_with("--exec-path=") {
            args.remove(0);
            continue;
        }
        if matches!(first.as_str(), "--html-path" | "--man-path" | "--info-path") {
            let sub = first.trim_start_matches("--").trim_end_matches("-path");
            return GlobalParseAction::Print(format!("/usr/share/doc/arks/{sub}"));
        }
        if first == "-C" {
            let val = match take_opt_val(&mut args, "-C") {
                Ok(v) => v,
                Err(code) => return GlobalParseAction::Exit(code),
            };
            if !val.is_empty()
                && let Err(e) = env::set_current_dir(&val)
            {
                return GlobalParseAction::Exit(cannot_change_to(&val, &e));
            }
            continue;
        }
        if let Some(val) = first.strip_prefix("-C")
            && !val.is_empty()
        {
            args.remove(0);
            if let Err(e) = env::set_current_dir(val) {
                return GlobalParseAction::Exit(cannot_change_to(val, &e));
            }
            continue;
        }
        if first == "-c" {
            let val = match take_opt_val(&mut args, "-c") {
                Ok(v) => v,
                Err(code) => return GlobalParseAction::Exit(code),
            };
            arks_config::push_cli_override(&val);
            continue;
        }
        if let Some(val) = first.strip_prefix("-c")
            && !val.is_empty()
        {
            args.remove(0);
            arks_config::push_cli_override(val);
            continue;
        }
        if first == "--config-env" {
            let val = match take_opt_val(&mut args, "--config-env") {
                Ok(v) => v,
                Err(code) => return GlobalParseAction::Exit(code),
            };
            if let Some((k, env_name)) = val.split_once('=')
                && let Ok(env_val) = env::var(env_name)
            {
                arks_config::push_cli_override(&format!("{k}={env_val}"));
            }
            continue;
        }
        if let Some(val) = first.strip_prefix("--config-env=") {
            args.remove(0);
            if let Some((k, env_name)) = val.split_once('=')
                && let Ok(env_val) = env::var(env_name)
            {
                arks_config::push_cli_override(&format!("{k}={env_val}"));
            }
            continue;
        }
        if first == "--git-dir" {
            let val = match take_opt_val(&mut args, "--git-dir") {
                Ok(v) => v,
                Err(code) => return GlobalParseAction::Exit(code),
            };
            crate::util::set_cli_git_dir(PathBuf::from(val));
            opts.explicit_git_dir = true;
            continue;
        }
        if let Some(val) = first.strip_prefix("--git-dir=") {
            args.remove(0);
            crate::util::set_cli_git_dir(PathBuf::from(val));
            opts.explicit_git_dir = true;
            continue;
        }
        if first == "--work-tree" {
            let val = match take_opt_val(&mut args, "--work-tree") {
                Ok(v) => v,
                Err(code) => return GlobalParseAction::Exit(code),
            };
            crate::util::set_cli_work_tree(PathBuf::from(val));
            continue;
        }
        if let Some(val) = first.strip_prefix("--work-tree=") {
            args.remove(0);
            crate::util::set_cli_work_tree(PathBuf::from(val));
            continue;
        }
        if first == "--bare" {
            args.remove(0);
            opts.bare = true;
            // The directory at this place of the line: a later `-C` does not move it.
            if !opts.explicit_git_dir && env::var_os("GIT_DIR").is_none_or(|v| v.is_empty()) {
                crate::util::set_cli_git_dir(env::current_dir().unwrap_or_else(|_| ".".into()));
            }
            continue;
        }
        if first == "--namespace" {
            if take_opt_val(&mut args, "--namespace").is_err() {
                return GlobalParseAction::Exit(ExitCodePolicy::map(
                    personality,
                    &[LayerOutcome::StubOrUsage],
                ));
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
                Err(code) => return GlobalParseAction::Exit(code),
            };
            crate::cmd::kinetic::set_at_op_override(Some(val.clone()));
            opts.at_op = Some(val);
            continue;
        }
        if personality == Personality::Arks
            && let Some(val) = first.strip_prefix("--at-op=")
        {
            crate::cmd::kinetic::set_at_op_override(Some(val.to_string()));
            opts.at_op = Some(val.to_string());
            args.remove(0);
            continue;
        }
        if crate::cmd::pathspec_args::take_global_option(&first) {
            args.remove(0);
            continue;
        }
        match first.as_str() {
            "--no-replace-objects" => crate::util::tell_programs("GIT_NO_REPLACE_OBJECTS", "1"),
            "--no-optional-locks" => crate::util::tell_programs("GIT_OPTIONAL_LOCKS", "0"),
            _ => {}
        }
        if matches!(
            first.as_str(),
            "--no-pager"
                | "-P"
                | "-p"
                | "--paginate"
                | "--no-optional-locks"
                | "--no-replace-objects"
        ) {
            args.remove(0);
            continue;
        }
        break;
    }

    if opts.bare {
        crate::util::set_cli_bare();
    }
    if args.is_empty() {
        return GlobalParseAction::PrintHelp;
    }

    let cmd = args.remove(0);
    if cmd.starts_with('-') {
        eprintln!("error: unsupported global option: {cmd}");
        let code = match personality {
            Personality::Git => ExitCodePolicy::map(personality, &[LayerOutcome::StubOrUsage]),
            Personality::Gh | Personality::Arks => {
                ExitCodePolicy::from_class(ExitClass::StubOrUsage)
            }
        };
        return GlobalParseAction::Exit(code);
    }

    GlobalParseAction::Dispatch { cmd, args, opts }
}
