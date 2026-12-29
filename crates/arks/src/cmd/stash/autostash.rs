//! What `--autostash` does with the edits: they are in a commit as `stash` makes it, which is no
//! entry of the stash unless they cannot be brought back.

use super::apply::stash_apply;
use super::cannot_save::NO_INDEX_TREE;
use super::entry::Says;
use super::{PushOpts, create_stash, entry, list, stash_drop};
use crate::cmd::in_the_way::InTheWay;
use crate::cmd::marked::Refusal;
use crate::cmd::person::log_identity;
use crate::cmd::shared::abbrev_hex;
use crate::error::{CliError, CliResult};
use crate::index_lock::{as_error, keep};
use crate::util::{open_repo, read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeSet, HashSet};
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
    if let Some(refusal) = files_in_the_way(&repo, &work, &c.head)? {
        // As git, which has written the file by then: whatever ends the command that did not
        // start makes an entry of the stash.
        println!("Created autostash: {}", abbrev_hex(&repo, &c.commit, 7));
        return Err(refusal);
    }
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

/// The refusal over files that the reset would write over: they are where `head` has a file, and
/// were taken out of the index before. An ignored file gives way, as in git; it is in the commit.
fn files_in_the_way(repo: &Repository, work: &Path, head: &Oid) -> CliResult<Option<CliError>> {
    let index = read_index(repo)?;
    let tracked: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let target = crate::cmd::switch_tree::commit_files(repo, head)?;
    let taken_out: BTreeSet<&str> = target
        .iter()
        .filter(|(path, file)| file.mode != 0o160000 && !tracked.contains(path.as_str()))
        .map(|(path, _)| path.as_str())
        .collect();
    let in_the_way = InTheWay::of(work, taken_out.into_iter(), false, |_, path| {
        tracked.contains(path)
    });
    if in_the_way.is_empty() {
        return Ok(None);
    }
    let text = in_the_way.text(&[], "reset", "reset");
    Ok(Some(CliError::Exit(
        128,
        format!("error: {text}\nfatal: could not reset --hard"),
    )))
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
    let stored = log_identity().is_ok_and(|who| list::add(repo, &edits, "autostash", &who).is_ok());
    if !stored {
        eprintln!("error: cannot store {}", edits.to_hex());
    }
    stored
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
