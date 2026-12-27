//! `git submodule`: add, status, init, deinit, update, set-branch, set-url,
//! summary, foreach, sync and absorbgitdirs, with stock git's option
//! spellings (the subcommands take separate-word values, as git's own
//! front end does; `--branch=x` and bundled shorts are usage errors there).
//!
//! Cite: https://git-scm.com/docs/git-submodule
//! Cite: https://git-scm.com/docs/gitmodules
//! Cite: https://git-scm.com/docs/gitsubmodules
//! Plan: `.spec/plan/20261120000000-argv-symmetry-ladder.plan.md` (rung A2)
//!
//! Partial: `status` names commits with a describe-like search over tags and
//! refs (nearest by breadth-first distance); clones of non-local URLs keep the
//! arks-remote transports; `update --remote` and fetches use local transports.

mod add_admin;
pub(crate) mod context;
mod inspect;
pub(crate) mod lifecycle;
mod why_kept;
mod written;

#[cfg(test)]
mod tests;

use crate::error::{CliError, CliResult};
use add_admin::{sm_absorbgitdirs, sm_add, sm_set_branch, sm_set_url, sm_sync};
use context::{Module, Super, cfg_set};
use inspect::{sm_foreach, sm_status, sm_summary};
use lifecycle::{sm_deinit, sm_init, sm_update};

const USAGE: &str = "usage: git submodule [--quiet] [--cached]
   or: git submodule [--quiet] add [-b <branch>] [-f|--force] [--name <name>] [--reference <repository>] [--] <repository> [<path>]
   or: git submodule [--quiet] status [--cached] [--recursive] [--] [<path>...]
   or: git submodule [--quiet] init [--] [<path>...]
   or: git submodule [--quiet] deinit [-f|--force] (--all| [--] <path>...)
   or: git submodule [--quiet] update [--init [--filter=<filter-spec>]] [--remote] [-N|--no-fetch] [-f|--force] [--checkout|--merge|--rebase] [--[no-]recommend-shallow] [--reference <repository>] [--recursive] [--[no-]single-branch] [--] [<path>...]
   or: git submodule [--quiet] set-branch (--default|--branch <branch>) [--] <path>
   or: git submodule [--quiet] set-url [--] <path> <newurl>
   or: git submodule [--quiet] summary [--cached|--files] [--summary-limit <n>] [commit] [--] [<path>...]
   or: git submodule [--quiet] foreach [--recursive] <command>
   or: git submodule [--quiet] sync [--recursive] [--] [<path>...]
   or: git submodule [--quiet] absorbgitdirs [--] [<path>...]";

const COMMANDS: &[&str] = &[
    "add",
    "foreach",
    "init",
    "deinit",
    "update",
    "set-branch",
    "set-url",
    "status",
    "summary",
    "sync",
    "absorbgitdirs",
];

pub(super) fn usage() -> CliError {
    CliError::Exit(1, USAGE.into())
}

pub fn cmd_submodule(args: &[String]) -> CliResult<()> {
    let mut quiet = false;
    let mut cached = false;
    let mut command: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-q" | "--quiet" => quiet = true,
            "--cached" => cached = true,
            "--" => {
                i += 1;
                break;
            }
            a if COMMANDS.contains(&a) => {
                command = Some(COMMANDS[COMMANDS.iter().position(|c| *c == a).unwrap_or(0)]);
                i += 1;
                break;
            }
            a if a.starts_with('-') => return Err(usage()),
            _ => break,
        }
        i += 1;
    }
    let rest = &args[i..];
    let command = match command {
        Some(c) => c,
        None if rest.is_empty() => "status",
        None => return Err(usage()),
    };
    if cached && !matches!(command, "status" | "summary") {
        return Err(usage());
    }
    let mut lead: Vec<String> = Vec::new();
    if quiet {
        lead.push("--quiet".into());
    }
    if cached {
        lead.push("--cached".into());
    }
    lead.extend(rest.iter().cloned());
    let rest = &lead[..];
    match command {
        "add" => sm_add(rest),
        "init" => sm_init(rest),
        "update" => sm_update(rest),
        "status" => sm_status(rest),
        "deinit" => sm_deinit(rest),
        "sync" => sm_sync(rest),
        "summary" => sm_summary(rest),
        "foreach" => sm_foreach(rest),
        "set-branch" => sm_set_branch(rest),
        "set-url" => sm_set_url(rest),
        _ => sm_absorbgitdirs(rest),
    }
}
