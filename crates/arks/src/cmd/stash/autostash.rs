//! The stash as `--autostash` uses it: one entry, made and taken back by the
//! command itself.

use super::apply::stash_apply;
use super::entry::Says;
use super::in_tables::refuse_to_lose_entries;
use super::{PushOpts, create_stash, entry, list, stash_drop};
use crate::cmd::marked::Refusal;
use crate::cmd::shared::abbrev_hex;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;

/// `--autostash` of rebase / merge: stash local changes as an entry named
/// `autostash` and reset the work tree. Returns whether anything was stashed.
pub(crate) fn autostash_push() -> CliResult<bool> {
    autostash_push_if(|| Ok(()))
}

/// The same. `may` can refuse when there is something to stash; nothing has changed then.
pub(crate) fn autostash_push_if(may: impl FnOnce() -> CliResult<()>) -> CliResult<bool> {
    let mut repo = open_repo()?;
    let o = PushOpts {
        message: Some("autostash".into()),
        ..PushOpts::default()
    };
    let Some(c) = create_stash(&mut repo, &o).map_err(refused)? else {
        return Ok(false);
    };
    may()?;
    refuse_to_lose_entries(&repo)?;
    let work = work_tree(&repo)?;
    crate::cmd::working_tree::may_reset_hard(&repo, &work, &c.head, Refusal::Autostash)?;
    list::add(&repo, &c.commit, "autostash").map_err(CliError::Msg)?;
    crate::cmd::working_tree::hard_reset_tree(&repo, &work, &c.head, Refusal::Autostash)?;
    println!("Created autostash: {}", abbrev_hex(&repo, &c.commit, 7));
    Ok(true)
}

/// The command says that it stops there when the work tree cannot be recorded.
fn refused(why: CliError) -> CliError {
    match why {
        CliError::Exit(128, text) if text.ends_with("Cannot save the current worktree state") => {
            CliError::Exit(128, format!("{text}\nfatal: Cannot autostash"))
        }
        other => other,
    }
}

/// Take the newest entry out of the stash. `keep` notes its commit, which holds the edits,
/// before the entry goes: one of the two names them at any time.
pub(crate) fn autostash_take(keep: impl FnOnce(&Oid) -> CliResult<()>) -> CliResult<()> {
    let repo = open_repo()?;
    let newest = entry(&repo, &[])?;
    keep(&newest.commit)?;
    stash_drop(&repo, &newest, true)
}

/// Make edits that were taken out the newest entry again. As in git, what was stopped ends
/// also when `refs/stash` is locked; then only the commit has the edits, and its name is told.
pub(crate) fn autostash_put(repo: &Repository, edits: Oid) -> bool {
    let stored = list::add(repo, &edits, "autostash").is_ok();
    if !stored {
        eprintln!("error: cannot store {}", edits.to_hex());
    }
    stored
}

/// Bring back edits that were taken out. They become an entry only when they do not apply.
pub(crate) fn autostash_apply(repo: &Repository, edits: Oid) {
    let commit = format!("{}^0", edits.to_hex());
    let applied = stash_apply(&[commit], Says::Nothing, false, false);
    if applied.is_ok() {
        eprintln!("Applied autostash.");
    } else if autostash_put(repo, edits) {
        eprintln!("{NOT_APPLIED}");
    }
}

const NOT_APPLIED: &str = "Applying autostash resulted in conflicts.
Your changes are safe in the stash.
You can run \"git stash pop\" or \"git stash drop\" at any time.";

/// Where the newest entry with the name `autostash` is in the stash.
pub(crate) fn autostash_place(repo: &Repository) -> Option<usize> {
    let entries = list::entries(repo);
    entries.iter().position(|(_, name)| name == "autostash")
}

/// Re-apply the autostash entry; when it does not apply, keep it and say so.
pub(crate) fn autostash_pop() -> CliResult<()> {
    let popped = stash_apply(&[], Says::Nothing, false, false).and_then(|()| {
        let repo = open_repo()?;
        Ok(stash_drop(&repo, &entry(&repo, &[])?, true)?)
    });
    match popped {
        Ok(()) => eprintln!("Applied autostash."),
        Err(_) => eprintln!("{NOT_APPLIED}"),
    }
    Ok(())
}
