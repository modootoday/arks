//! The settings of a branch when the branch is renamed, copied or deleted.
//!
//! git-branch(1), `-m`, `-c` and `-D`: the section `branch.<name>` goes with the branch.

use super::edit::{Change, shared_config, then_for_a_section};
use crate::error::CliResult;
use arks_repo::Repository;

/// Gives the settings of the branch `old` to `new`; with `copy`, `old` keeps them too. The
/// branch itself has moved already, and the message says so when the file cannot be changed.
pub(crate) fn move_branch_settings(
    repo: &Repository,
    old: &str,
    new: &str,
    copy: bool,
) -> CliResult<()> {
    let done = if copy { "copied" } else { "renamed" };
    let next = format!("fatal: branch is {done}, but update of config-file failed");
    let (old, new) = (section(old), section(new));
    change(repo, |file| match copy {
        true => file.copy_section(&old, &new),
        false => file.edit_section(&old, Some(&new)),
    })
    .map_err(|why| then_for_a_section(why, 128, &next))
}

/// Removes the settings of the deleted branch `name`. A failure is a warning: the branch is
/// gone already.
pub(crate) fn remove_branch_settings(repo: &Repository, name: &str) {
    let next = "warning: update of config-file failed";
    if let Err(why) = change(repo, |file| file.edit_section(&section(name), None)) {
        eprintln!("{}", then_for_a_section(why, 0, next));
    }
}

fn section(branch: &str) -> String {
    format!("branch.{branch}")
}

/// Takes the lock also when there is nothing to change, as git does.
fn change(repo: &Repository, edit: impl FnOnce(&mut Change) -> bool) -> CliResult<()> {
    let mut file = Change::of_settings(&shared_config(repo))?;
    match edit(&mut file) {
        true => file.save_changes(),
        false => Ok(()),
    }
}
