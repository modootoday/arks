//! From the message that a merge begins with to the one that its commit gets: the hooks, the
//! line of `--signoff`, the editor and `--cleanup`.
//!
//! Primary: <https://git-scm.com/docs/git-merge>, <https://git-scm.com/docs/githooks>. The order
//! was measured with git 2.43.0 and 2.56.1.

use super::hooks::{run_message_hook, run_sync_hook_with_args, shell_command, shell_path_arg};
use super::trailers::{Cleanup, cleanup};
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;

/// The file of the message while the merge is open, and the argument of its hooks.
const FILE: &str = "MERGE_MSG";

/// What the command line says about the message.
#[derive(Clone, Copy)]
pub(crate) struct MessageRules {
    pub no_verify: bool,
    pub signoff: bool,
    pub edit: bool,
    pub cleanup: Cleanup,
    pub no_ff: bool,
}

/// The message of the commit of a merge with `heads`. When a hook or the editor refuses, or when
/// nothing is left of the message, the merge stays open with the message that it began with.
pub(super) fn message_of_merge(
    repo: &Repository,
    first: &str,
    heads: &[Oid],
    rules: MessageRules,
) -> CliResult<String> {
    let stop = |why: &str| -> CliResult<String> {
        leave_open(repo, first, heads, rules.no_ff)?;
        let hint = "Not committing merge; use 'git commit' to complete the merge.";
        Err(CliError::Exit(1, format!("{why}{hint}")))
    };
    if run_sync_hook_with_args(repo, rules.no_verify, "pre-merge-commit", &[], None).is_err() {
        return stop("");
    }
    // From here on the merge is open, also for what a hook asks about the repository.
    leave_open(repo, first, heads, rules.no_ff)?;
    // The hooks see the message without the end of its last line.
    let mut msg = first.strip_suffix('\n').unwrap_or(first).to_string();
    if rules.signoff {
        msg = super::core::add_signoff(&msg, false);
    }
    let prepared = run_message_hook(repo, FILE, "prepare-commit-msg", &["merge"], &mut msg, &[]);
    if prepared.is_err() {
        return stop("");
    }
    if rules.edit {
        match edited(repo, &msg)? {
            Ok(text) => msg = text,
            Err(editor) => {
                let why = format!("error: there was a problem with the editor '{editor}'\n");
                return stop(&why);
            }
        }
    }
    if !rules.no_verify && run_message_hook(repo, FILE, "commit-msg", &[], &mut msg, &[]).is_err() {
        return stop("");
    }
    let msg = cleanup(&msg, rules.cleanup, rules.edit);
    if msg.trim().is_empty() {
        return stop("error: Empty commit message.\n");
    }
    for name in ["MERGE_HEAD", "MERGE_MODE", FILE] {
        // A hook may have taken one away.
        match fs::remove_file(repo.git_dir().join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(msg)
}

/// The message as the editor leaves it, or the editor that failed.
fn edited(repo: &Repository, msg: &str) -> CliResult<Result<String, String>> {
    let path = repo.git_dir().join(FILE);
    fs::write(&path, msg)?;
    let mut names = ["ARKS_EDITOR", "GIT_EDITOR", "EDITOR"].iter();
    let editor = names.find_map(|name| std::env::var(name).ok().filter(|s| !s.is_empty()));
    if let Some(editor) = editor {
        let status = shell_command()
            .arg("-c")
            .arg(format!("{editor} \"$@\""))
            .arg(&editor)
            .arg(shell_path_arg(&path))
            .status();
        if !status.is_ok_and(|status| status.success()) {
            return Ok(Err(editor));
        }
    }
    Ok(Ok(fs::read_to_string(&path)?))
}

/// The state of a merge that waits for its commit.
pub(super) fn leave_open(
    repo: &Repository,
    msg: &str,
    heads: &[Oid],
    no_ff: bool,
) -> CliResult<()> {
    let text = |name: &str, content: &str| fs::write(repo.git_dir().join(name), content);
    let heads: String = heads.iter().map(|head| head.to_hex() + "\n").collect();
    text("MERGE_HEAD", &heads)?;
    text(FILE, msg)?;
    text("MERGE_MODE", if no_ff { "no-ff" } else { "" })?;
    Ok(())
}
