//! Commands that work on the files of a work tree. Where there is none, they end before they
//! look at their arguments and before anything is written: 128 and git's words.
//!
//! Measured with git 2.43.0 and 2.56.1 in a bare repository and in a git directory. The other
//! commands say it when they come to the work tree, see [`work_tree`]: `diff`, `grep`,
//! `ls-files`, `reset` and `update-index` need one with some of their options only.

use std::process::ExitCode;

use super::global_opts::GlobalParseAction;
use super::personality::Personality;
use crate::error::CliError;
use crate::util::{open_repo, work_tree};

/// The commands, and for some of them an argument with which they do not ask.
const NEEDS_A_WORK_TREE: [(&str, &[&str]); 1] = [("commit", &[])];

/// `action`, or the exit code when the command needs a work tree and there is none.
pub(super) fn checked(personality: Personality, action: GlobalParseAction) -> GlobalParseAction {
    let refused = match &action {
        // A `gh` command of the same name does not work here.
        _ if personality == Personality::Gh => None,
        GlobalParseAction::Dispatch { cmd, args, .. } => refusal(cmd, args),
        _ => None,
    };
    match refused {
        Some((code, text)) => {
            eprintln!("{text}");
            GlobalParseAction::Exit(ExitCode::from(code))
        }
        None => action,
    }
}

fn refusal(name: &str, args: &[String]) -> Option<(u8, String)> {
    let (_, unless) = NEEDS_A_WORK_TREE.iter().find(|(cmd, _)| *cmd == name)?;
    let first = args.first().map(String::as_str);
    // `-h` asks for the usage only when it is alone: `stash push -m -h` names an entry.
    let help = first == Some("--help") || (first == Some("-h") && args.len() == 1);
    if help || args.iter().any(|arg| unless.contains(&arg.as_str())) {
        return None;
    }
    // The command says itself that there is no repository.
    match work_tree(&open_repo().ok()?) {
        Err(CliError::Exit(code, text)) => Some((code, text)),
        _ => None,
    }
}
