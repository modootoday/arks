//! What `--autostash` does with the edits: they are in a commit as `stash` makes it, which is no
//! entry of the stash unless they cannot be brought back.

use super::apply::stash_apply;
use super::cannot_save::NO_INDEX_TREE;
use super::entry::Says;
use super::{PushOpts, create_stash, entry, list, stash_drop};
use crate::cmd::marked::Refusal;
use crate::cmd::shared::{abbrev_hex, committer_signature, ident_date};
use crate::error::{CliError, CliResult};
use crate::index_lock::{as_error, keep};
use crate::util::{open_repo, work_tree};
use arks_config::{ConfigSet, IdentRole};
use arks_object::Signature;
use arks_oid::Oid;
use arks_repo::Repository;
use std::path::Path;

/// `--autostash` of rebase, merge and pull: record the local changes in a commit that the file
/// `note` names, and reset the work tree. As in git, the stash gets no entry. Returns whether
/// there was anything to set aside.
///
/// `may` can refuse when there is something; nothing has changed then.
pub(crate) fn autostash_set_aside(
    note: &Path,
    may: impl FnOnce() -> CliResult<()>,
) -> CliResult<bool> {
    let mut repo = open_repo()?;
    let o = PushOpts {
        message: Some("autostash".into()),
        ..PushOpts::default()
    };
    let last = "error: could not write index\nfatal: Cannot autostash";
    let _lock = keep(&repo).map_err(|e| as_error(&e, 128, last))?;
    let Some(c) = create_stash(&mut repo, &o).map_err(refused)? else {
        return Ok(false);
    };
    may()?;
    let work = work_tree(&repo)?;
    crate::cmd::working_tree::may_reset_hard(&repo, &work, &c.head, Refusal::Autostash)?;
    // From here on the file names the edits, also when this process is killed.
    arks_refs::write_ref_locked(note, format!("{}\n", c.commit.to_hex()).as_bytes())?;
    let reset =
        crate::cmd::working_tree::hard_reset_tree(&repo, &work, &c.head, Refusal::Autostash);
    if let Err(e) = reset {
        // The work tree can have lost some of the edits by now.
        autostash_put(&repo, c.commit);
        let _ = std::fs::remove_file(note);
        return Err(e);
    }
    println!("Created autostash: {}", abbrev_hex(&repo, &c.commit, 7));
    Ok(true)
}

/// The command says that it stops there when the work tree cannot be recorded.
fn refused(why: CliError) -> CliError {
    match why {
        CliError::Exit(128, text)
            if text == NO_INDEX_TREE
                || text.ends_with("Cannot save the current worktree state") =>
        {
            CliError::Exit(128, format!("{text}\nfatal: Cannot autostash"))
        }
        other => other,
    }
}

/// Make edits that were set aside the newest entry of the stash. As in git, what was stopped ends
/// also when `refs/stash` is locked; then only the commit has the edits, and its name is told.
pub(crate) fn autostash_put(repo: &Repository, edits: Oid) -> bool {
    let stored = writer().is_ok_and(|who| list::add_as(repo, &edits, "autostash", &who).is_ok());
    if !stored {
        eprintln!("error: cannot store {}", edits.to_hex());
    }
    stored
}

/// Who stands in the reflog for such an entry. The commit with the edits is made already, so the
/// entry does not fail for want of a name: `git stash` stands for what is not set.
fn writer() -> CliResult<Signature> {
    let role = IdentRole::Committer;
    committer_signature().or_else(|_| {
        let (timestamp, timezone) = ident_date(role)?;
        let cfg = ConfigSet::load_discovered(&std::env::current_dir()?);
        let set = |part: &str| {
            std::env::var(format!("GIT_COMMITTER_{}", part.to_uppercase()))
                .ok()
                .or_else(|| cfg.get(&format!("committer.{part}")))
                .or_else(|| cfg.get(&format!("user.{part}")))
                .filter(|text| !text.trim().is_empty())
        };
        Ok(Signature {
            name: set("name").unwrap_or_else(|| "git stash".into()),
            email: set("email").unwrap_or_else(|| "git@stash".into()),
            timestamp,
            timezone,
        })
    })
}

/// Bring back edits that were set aside. They become an entry only when they do not apply.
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

/// Re-apply the newest entry, which an older release left; when it does not apply, keep it and
/// say so.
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
