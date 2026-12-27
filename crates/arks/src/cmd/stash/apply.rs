//! `stash apply` and `stash pop`, and how they end when the entry does not go in.
//!
//! A refusal ends with 128, a conflict in the files with 1. `pop` says that the entry
//! is kept. Primary: <https://git-scm.com/docs/git-stash>.

use super::entry::Says;
use super::in_tables::refuse_to_lose_entries;
use super::{apply_tracked, checkout_blob, commit_entry_map, entry, stash_drop};
use crate::cmd::status_report::print_long_status;
use crate::cmd::switch_tree::verify_no_symlink_ancestors;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_index::Index;
use arks_object::Commit;
use arks_repo::Repository;
use std::fs;

/// Why the entry did not go in.
pub(super) enum Stop {
    /// Refused before anything was tried, with the reason.
    Before(String),
    /// Refused before anything was tried: these paths of the index are unmerged.
    Unmerged(Vec<String>),
    /// Refused because of what is in the work tree or the index. Git shows the status.
    Refused(String),
    /// The files have conflicts, and the user has been told.
    Conflict,
    Other(CliError),
}

impl<E: Into<CliError>> From<E> for Stop {
    fn from(e: E) -> Self {
        Self::Other(e.into())
    }
}

/// `apply` or `pop`, for the user. `pop` says of an entry that stays that it is kept.
pub(super) fn apply_and_tell(
    args: &[String],
    says: Says,
    with_index: bool,
    drop_after: bool,
    pop: bool,
) -> CliResult<()> {
    let status = match stash_apply(args, says, with_index, drop_after) {
        Ok(()) => return Ok(()),
        Err(Stop::Other(e)) => return Err(e),
        Err(Stop::Conflict) => 1,
        Err(Stop::Before(why)) => {
            eprintln!("{why}");
            128
        }
        Err(Stop::Unmerged(paths)) => {
            for path in paths {
                println!("{path}: needs merge");
            }
            eprintln!("error: could not write index");
            128
        }
        Err(Stop::Refused(why)) => {
            eprintln!("{why}");
            if says == Says::All {
                print_long_status(&open_repo()?)?;
            }
            128
        }
    };
    if pop {
        println!("The stash entry is kept in case you need it again.");
    }
    Err(CliError::silent(status))
}

/// Apply a stash entry onto the working tree: paths the stash changed
/// relative to its base are written; paths newly added in the stashed
/// index are staged, and with `--index` every staged change is restored.
/// Untracked files recorded in a third parent are written back.
pub(super) fn stash_apply(
    args: &[String],
    says: Says,
    with_index: bool,
    drop_after: bool,
) -> Result<(), Stop> {
    let mut repo = open_repo()?;
    let quiet = says != Says::All;
    {
        let mut lock = repo.index_path().into_os_string();
        lock.push(".lock");
        if std::path::PathBuf::from(lock).is_file() {
            return Err(Stop::Before(
                "error: index.lock held; refuse stash pop/apply under concurrent writers (STASH-002)"
                    .into(),
            ));
        }
    }
    if drop_after {
        refuse_to_lose_entries(&repo)?;
    }
    let named = entry(&repo, args)?;
    if drop_after {
        named.refuse_unlisted()?;
    }
    let w = named.commit;
    let wc = crate::cmd::log_format::read_commit(&repo, &w)?;
    refuse_unmerged(&read_index(&repo)?)?;
    let conflicted = apply_tracked(&mut repo, &w, &wc, says, with_index);
    if let Err(stop @ (Stop::Before(_) | Stop::Unmerged(_) | Stop::Other(_))) = conflicted {
        return Err(stop);
    }
    // As git: the untracked files come back also when the tracked ones are refused.
    let untracked = restore_untracked(&repo, &wc);
    let conflicted = match (conflicted, untracked) {
        (Err(Stop::Refused(a)), Err(Stop::Refused(b))) => Err(Stop::Refused(format!("{a}\n{b}"))),
        (Err(stop), _) | (_, Err(stop)) => Err(stop),
        (Ok(conflicted), Ok(())) => Ok(conflicted),
    }?;
    if !quiet {
        print_long_status(&repo)?;
    }
    if conflicted {
        return Err(Stop::Conflict);
    }
    if drop_after {
        stash_drop(&repo, &named, quiet)?;
    }
    Ok(())
}

/// With an unmerged path in the index nothing is tried.
fn refuse_unmerged(index: &Index) -> Result<(), Stop> {
    let mut paths: Vec<String> = index
        .entries
        .iter()
        .filter(|e| e.stage() != 0)
        .map(|e| e.path.clone())
        .collect();
    paths.dedup();
    if paths.is_empty() {
        return Ok(());
    }
    Err(Stop::Unmerged(paths))
}

/// The untracked files that the entry `wc` holds, all of them or none.
fn restore_untracked(repo: &Repository, wc: &Commit) -> Result<(), Stop> {
    let Some(untracked) = wc.parents.get(2) else {
        return Ok(());
    };
    let work = work_tree(repo)?;
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    let files = commit_entry_map(repo, untracked)?;
    let mut paths: Vec<&String> = files.keys().collect();
    paths.sort();
    for p in &paths {
        if fs::symlink_metadata(work.join(p)).is_ok() {
            return Err(Stop::Refused(format!(
                "{p} already exists, no checkout\nerror: could not restore untracked files from stash"
            )));
        }
        verify_no_symlink_ancestors(&work, p)?;
    }
    for p in paths {
        let _ = checkout_blob(repo, &work, p, Some(files[p]), &eol_cfg)?;
    }
    Ok(())
}
