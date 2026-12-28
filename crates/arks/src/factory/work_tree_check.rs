//! Commands that work on the files of a work tree. Where there is none, they end before they
//! look at their arguments and before anything is written, with git's words.
//!
//! Measured with git 2.43.0 and 2.56.1 in a bare repository and in a git directory. The other
//! commands say it when they come to the work tree, see [`work_tree`]: `diff`, `grep`,
//! `ls-files`, `read-tree`, `reset` and `update-index` need one with some of their options only.

use std::process::ExitCode;

use super::global_opts::GlobalParseAction;
use super::personality::Personality;
use crate::error::CliError;
use crate::util::{open_repo, work_tree};

/// When a command asks for the work tree. `-h` alone gives the usage in each of these.
enum Asks {
    Always,
    /// Not with this argument.
    Unless(&'static str),
    /// When the first argument is one of these.
    For(&'static [&'static str]),
    /// git runs the command as a script: 1, and other words. Not with `-h` or this argument
    /// in front.
    Script(&'static str),
}
use Asks::{Always, For, Script, Unless};

const NEEDS_A_WORK_TREE: [(&str, Asks); 27] = [
    ("add", Always),
    ("am", Always),
    ("check-ignore", Always),
    ("checkout", Always),
    ("checkout--worker", Always),
    ("checkout-index", Always),
    ("cherry-pick", Always),
    ("clean", Always),
    ("commit", Always),
    ("diff-files", Always),
    ("merge", Always),
    ("merge-recursive", Always),
    ("merge-recursive-ours", Always),
    ("merge-recursive-theirs", Always),
    ("merge-subtree", Always),
    ("mergetool", Script("--tool-help")),
    ("mv", Always),
    ("pull", Always),
    ("rebase", Always),
    ("restore", Always),
    ("revert", Always),
    (
        "sparse-checkout",
        For(&["add", "disable", "init", "list", "reapply", "set"]),
    ),
    ("stage", Always),
    ("stash", Always),
    ("status", Unless("--forge-only")),
    ("submodule", Script("--help")),
    ("switch", Always),
];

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
    let (_, asks) = NEEDS_A_WORK_TREE.iter().find(|(cmd, _)| *cmd == name)?;
    let first = args.first().map_or("", String::as_str);
    let asked = match asks {
        Always => true,
        Unless(other) => !args.iter().any(|arg| arg == other),
        For(names) => names.contains(&first),
        Script(other) => first != "-h" && first != *other,
    };
    // `-h` with another argument is no question: `stash push -m -h` names an entry.
    let help = first == "--help" || (first == "-h" && args.len() == 1);
    if !asked || help {
        return None;
    }
    // The command says itself that there is no repository.
    let repo = open_repo().ok()?;
    match (work_tree(&repo), asks) {
        (Err(_), Script(_)) if !repo.bare_and_worktree_conflict() => {
            let text = format!("fatal: git-{name} cannot be used without a working tree.");
            Some((1, text))
        }
        (Err(CliError::Exit(code, text)), _) => Some((code, text)),
        _ => None,
    }
}
