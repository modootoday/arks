//! The tracked files of an entry on top of the index and the work tree as they are now.
//!
//! git merges what was stashed with the index, on top of the commit that the entry was made
//! from, so that a file is found again under the name that `HEAD` or the entry gave it.
//! Primary: <https://git-scm.com/docs/git-stash> (`apply`, `--index`),
//! <https://git-scm.com/docs/git-merge>.

use super::apply::Stop;
use super::entry::Says;
use super::staged::{Entries, ready_index, restore_staged};
use super::{commit_entry_map, tree_of};
use crate::cmd::attr::EolConfig;
use crate::cmd::core::INTENT_TO_ADD;
use crate::cmd::merge_engine::{MergeLabels, MergeResult, merge_trees_worktree};
use crate::error::{CliError, CliResult};
use crate::util::{read_index, work_tree, write_index};
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::Commit;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};

/// Names git gives the sides when it applies a stash.
const OURS_LABEL: &str = "Updated upstream";
const THEIRS_LABEL: &str = "Stashed changes";

/// Bring back the tracked files of the entry `wc`. Returns whether there was a conflict.
pub(super) fn apply_tracked(
    repo: &mut Repository,
    wc: &Commit,
    says: Says,
    with_index: bool,
) -> Result<bool, Stop> {
    let base = *wc
        .parents
        .first()
        .ok_or_else(|| CliError::Msg("stash commit has no parent".into()))?;
    let work = work_tree(repo)?;
    let mut before = read_index(repo)?;
    // `--index`: what the index will hold, or a refusal.
    let staged = if with_index {
        let base_map = commit_entry_map(repo, &base)?;
        let i_map = match wc.parents.get(1) {
            Some(i) => commit_entry_map(repo, i)?,
            None => Entries::new(),
        };
        let head = match repo.head_oid() {
            Ok(h) => commit_entry_map(repo, &h)?,
            Err(_) => Entries::new(),
        };
        ready_index(repo, [&base_map, &i_map, &head], &mut before)?
    } else {
        Vec::new()
    };
    refuse_intended(&before).map_err(|e| refused(e, with_index))?;
    let base_tree = crate::cmd::log_format::read_commit(repo, &base)?.tree;
    let ours: Vec<IndexEntry> = before
        .entries
        .iter()
        .filter(|e| e.stage() == 0)
        .cloned()
        .collect();
    let ours = tree_of(repo, &ours)?;
    let labels = MergeLabels {
        ours: OURS_LABEL.into(),
        theirs: THEIRS_LABEL.into(),
        // With `--index` git gives a new file outside of the sparse patterns its entry only
        // (measured, git 2.43.0 and 2.56.1).
        writes_outside: !with_index,
        ..Default::default()
    };
    let result = merge_trees_worktree(repo, &work, &base_tree, &ours, &wc.tree, true, &labels)
        .map_err(|e| refused(e, with_index))?;
    if says == Says::All {
        tell(&result);
    }
    let is_conflicted = !result.conflicts.is_empty();
    if is_conflicted {
        if with_index {
            // The index holds the unmerged versions; git leaves the staged changes out too.
            eprintln!("Index was not unstashed.");
        }
    } else {
        let merged = read_index(repo)?;
        let mut index = unstaged(before, merged);
        let eol_cfg = EolConfig::load(repo.common_dir());
        restore_staged(repo, &work, &staged, &eol_cfg, &mut index)?;
        sort_entries(&mut index.entries);
        write_index(repo, &index)?;
    }
    if says != Says::Nothing && base_tree == wc.tree {
        println!("Already up to date.");
    }
    Ok(is_conflicted)
}

/// With a file that is only marked with `add -N`, git applies no entry, whatever is in it.
fn refuse_intended(index: &Index) -> CliResult<()> {
    let marked = |e: &&IndexEntry| e.flags_extended.unwrap_or(0) & INTENT_TO_ADD != 0;
    let paths: Vec<&str> = (index.entries.iter().filter(marked))
        .map(|e| e.path.as_str())
        .collect();
    if paths.is_empty() {
        return Ok(());
    }
    Err(CliError::Exit(
        1,
        format!(
            "error: Your local changes to the following files would be overwritten by merge:\n  {}",
            paths.join(" ")
        ),
    ))
}

/// The index after a clean merge: what comes back is not staged, except for a new file.
fn unstaged(mut before: Index, merged: Index) -> Index {
    let mut merged: HashMap<String, IndexEntry> = merged
        .entries
        .into_iter()
        .map(|e| (e.path.clone(), e))
        .collect();
    for entry in &mut before.entries {
        match merged.remove(&entry.path) {
            Some(new) if (new.oid, new.mode) == (entry.oid, entry.mode) => *entry = new,
            // The file has other content now: it is read again.
            Some(_) => (entry.mtime_sec, entry.size) = (0, 0),
            None => {}
        }
    }
    make_place(&mut before, &merged);
    before.entries.extend(merged.into_values());
    before
}

/// A new file takes the place of a directory in the index, and a new directory that of a file.
fn make_place(index: &mut Index, new: &HashMap<String, IndexEntry>) {
    let directories: HashSet<&str> = new.keys().flat_map(|path| above(path)).collect();
    index.entries.retain(|entry| {
        !directories.contains(entry.path.as_str())
            && !above(&entry.path).any(|path| new.contains_key(path))
    });
}

/// The directories that `path` lies in.
fn above(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(end, _)| &path[..end])
}

/// A refusal of the merge, before anything has changed.
fn refused(e: CliError, with_index: bool) -> Stop {
    match e {
        CliError::Exit(1, mut text) => {
            if with_index {
                text.push_str("\nIndex was not unstashed.");
            }
            Stop::Refused(text)
        }
        other => Stop::Other(other),
    }
}

/// What happened to the files that both sides changed.
fn tell(result: &MergeResult) {
    for path in result.spoken_of() {
        if result.binary.contains(path) {
            println!(
                "warning: Cannot merge binary files: {path} ({OURS_LABEL} vs. {THEIRS_LABEL})"
            );
        }
        if let Some(words) = result.words.get(path) {
            words.iter().for_each(|line| println!("{line}"));
            continue;
        }
        if result.auto_merged.contains(path) {
            println!("Auto-merging {path}");
        }
        if !result.conflicts.contains(path) {
            continue;
        }
        let (gone, kept) = match result.has(path) {
            [base, true, true] => {
                let kind = if base { "content" } else { "add/add" };
                println!("CONFLICT ({kind}): Merge conflict in {path}");
                continue;
            }
            [_, true, false] => (THEIRS_LABEL, OURS_LABEL),
            _ => (OURS_LABEL, THEIRS_LABEL),
        };
        println!(
            "CONFLICT (modify/delete): {path} deleted in {gone} and modified in {kept}.  Version {kept} of {path} left in tree."
        );
    }
}
