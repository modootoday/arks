//! The stash as `--autostash` uses it: one entry, made and taken back by the
//! command itself.

use super::apply::stash_apply;
use super::{PushOpts, create_stash, entry, entry_index, stash_drop, store};
use crate::cmd::shared::abbrev_hex;
use crate::error::CliResult;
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
    let Some(c) = create_stash(&mut repo, &o)? else {
        return Ok(false);
    };
    may()?;
    store(&repo, c.commit, "autostash")?;
    let work = work_tree(&repo)?;
    crate::cmd::working_tree::hard_reset_tree(&repo, &work, &c.head)?;
    println!("Created autostash: {}", abbrev_hex(&repo, &c.commit, 7));
    Ok(true)
}

/// Take the newest entry out of the stash. `keep` notes its commit, which holds the edits,
/// before the entry goes: one of the two names them at any time.
pub(crate) fn autostash_take(keep: impl FnOnce(&Oid) -> CliResult<()>) -> CliResult<()> {
    let repo = open_repo()?;
    let sel = entry_index(&repo, &[])?;
    keep(&entry(&repo, &sel)?)?;
    stash_drop(&repo, &sel, true)
}

/// Make edits that were taken out the newest entry again.
pub(crate) fn autostash_put(repo: &Repository, edits: Oid) -> CliResult<()> {
    store(repo, edits, "autostash")
}

/// Re-apply the autostash entry; when it does not apply, keep it and say so.
pub(crate) fn autostash_pop() -> CliResult<()> {
    let popped = stash_apply(&[], true, false, false).and_then(|()| {
        let repo = open_repo()?;
        Ok(stash_drop(&repo, &entry_index(&repo, &[])?, true)?)
    });
    match popped {
        Ok(()) => eprintln!("Applied autostash."),
        Err(_) => eprintln!(
            "Applying autostash resulted in conflicts.\nYour changes are safe in the stash.\nYou can run \"git stash pop\" or \"git stash drop\" at any time."
        ),
    }
    Ok(())
}
