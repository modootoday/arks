//! The whole configuration is read before a command starts. What git refuses ends the command
//! with 128 and git's words, before anything is written.
//!
//! Measured with git 2.43.0 and 2.56.1: a system or global file that cannot be read ends every
//! command, `git --version` too. The repository's files and `-c` end only the commands that
//! read them.

use std::process::ExitCode;

use arks_config::{ConfigError, ConfigSet};

use super::global_opts::GlobalParseAction;
use super::personality::Personality;

/// `action`, or the exit code when the configuration that it needs cannot be read.
pub(super) fn checked(personality: Personality, action: GlobalParseAction) -> GlobalParseAction {
    // `gh` does not read this configuration.
    if personality == Personality::Gh || matches!(action, GlobalParseAction::Exit(_)) {
        return action;
    }
    let read = match &action {
        GlobalParseAction::Dispatch { cmd, args, .. } => for_command(cmd, args),
        _ => ConfigSet::read_outside(None),
    };
    match read {
        Ok(_) => action,
        Err(why) => {
            eprintln!("{why}");
            GlobalParseAction::Exit(ExitCode::from(128))
        }
    }
}

/// Measured order: the system and the global file with what they include, then the
/// repository's own files alone, then what these include, `config.worktree`, and `-c`.
fn for_command(name: &str, args: &[String]) -> Result<ConfigSet, ConfigError> {
    let outside = ConfigSet::read_outside(None);
    let warnings = match &outside {
        _ if goes_on(name, args) => return outside,
        Ok(_) => Vec::new(),
        Err(ConfigError::Directory { before }) => before.clone(),
        Err(_) => return outside,
    };
    let place = match elsewhere(name, args) {
        true => None,
        false => crate::util::config_place(),
    };
    if let Some(place) = &place {
        arks_repo::check_own_config(place).map_err(|why| why.after(warnings))?;
    } else if NEEDS_A_REPOSITORY.contains(&name) && !asks_for_usage(args) {
        // The command says that there is no repository.
        return outside;
    }
    ConfigSet::read(place.as_ref())
}

/// Commands that read `-c`, and no repository around them.
fn elsewhere(name: &str, args: &[String]) -> bool {
    match name {
        "clone"
        | "credential-cache--daemon"
        | "init"
        | "init-db"
        | "receive-pack"
        | "upload-archive"
        | "upload-archive--writer"
        | "upload-pack" => true,
        "verify-pack" => asks_for_usage(args),
        _ => false,
    }
}

fn asks_for_usage(args: &[String]) -> bool {
    args.first().is_some_and(|arg| arg == "-h")
}

/// Outside a repository they say so before they read `-c`. Every other name reads `-c` there
/// too, also a name that is no command.
const NEEDS_A_REPOSITORY: [&str; 104] = [
    "add",
    "am",
    "annotate",
    "backfill",
    "bisect",
    "blame",
    "branch",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-mailmap",
    "checkout",
    "checkout--worker",
    "checkout-index",
    "cherry",
    "cherry-pick",
    "clean",
    "commit",
    "commit-graph",
    "commit-tree",
    "count-objects",
    "describe",
    "diff-files",
    "diff-index",
    "diff-pairs",
    "diff-tree",
    "fast-export",
    "fast-import",
    "fetch",
    "fetch-pack",
    "fmt-merge-msg",
    "for-each-ref",
    "format-patch",
    "format-rev",
    "fsck",
    "fsck-objects",
    "fsmonitor--daemon",
    "gc",
    "history",
    "last-modified",
    "log",
    "ls-files",
    "ls-tree",
    "maintenance",
    "merge",
    "merge-base",
    "merge-index",
    "merge-ours",
    "merge-recursive",
    "merge-recursive-ours",
    "merge-recursive-theirs",
    "merge-subtree",
    "merge-tree",
    "mktag",
    "mktree",
    "multi-pack-index",
    "mv",
    "name-rev",
    "notes",
    "pack-objects",
    "pack-refs",
    "pickaxe",
    "prune",
    "prune-packed",
    "pull",
    "push",
    "range-diff",
    "read-tree",
    "rebase",
    "reflog",
    "refs",
    "remote",
    "repack",
    "replace",
    "replay",
    "repo",
    "rerere",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "send-pack",
    "show",
    "show-branch",
    "show-ref",
    "sparse-checkout",
    "stage",
    "stash",
    "status",
    "submodule--helper",
    "switch",
    "symbolic-ref",
    "tag",
    "unpack-file",
    "unpack-objects",
    "update-index",
    "update-ref",
    "update-server-info",
    "verify-commit",
    "verify-tag",
    "worktree",
    "write-tree",
];

/// Commands that go on although neither the files of the repository around them nor `-c`
/// can be read.
fn goes_on(name: &str, args: &[String]) -> bool {
    let first = args.first().map(String::as_str);
    match name {
        "check-ref-format" | "credential-cache" | "credential-store" | "get-tar-commit-id"
        | "mailsplit" | "remote-ext" | "remote-fd" | "stripspace" | "url-parse" | "version" => true,
        "hash-object"
        | "init"
        | "init-db"
        | "receive-pack"
        | "upload-archive"
        | "upload-archive--writer"
        | "upload-pack" => asks_for_usage(args),
        "help" => matches!(
            first,
            None | Some("-h" | "-c" | "-g" | "--config" | "--guides" | "--config-for-completion")
        ),
        "rev-parse" => matches!(first, Some("-h" | "--parseopt" | "--sq-quote")),
        _ => false,
    }
}
