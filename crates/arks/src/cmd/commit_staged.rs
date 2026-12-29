//! What a commit takes: the index as `pre-commit` leaves it.
//!
//! The hook may stage more, or take something away. The commit has what is staged when
//! the hook ends. Whether there is anything to commit is settled by what was staged
//! before the hook.
//!
//! Cite: <https://git-scm.com/docs/githooks#_pre_commit>.

use super::commit_paths::unmerged_files;
use super::core::INTENT_TO_ADD;
use super::dry_run_index::DryRunIndex;
use super::hook_env::IndexOfHooks;
use super::hooks::{executable_hook_path, run_sync_hook_with_args};
use crate::error::{CliError, CliResult};
use crate::util::{read_index_raw, write_index};
use arks_index::{CacheTree, Index, IndexEntry};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_refs::{RefTarget, RefsError};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::BTreeMap;

/// The entries of the commit, and the index when it holds these and no others.
pub(super) type Staged = (Vec<IndexEntry>, Option<Index>);

/// The entries of `index` that are committed; `whole` says that it is the index of the
/// repository, and not one for some paths.
pub(super) fn staged(mut index: Index, whole: bool) -> Staged {
    let before = index.entries.len();
    // Intent-to-add entries are not committed.
    index.entries.retain(|e| {
        e.flags_extended
            .is_none_or(|flags| flags & INTENT_TO_ADD == 0)
    });
    let whole =
        whole && index.entries.len() == before && index.entries.iter().all(|e| e.stage() == 0);
    let as_it_is = whole.then(|| index.clone());
    (index.entries, as_it_is)
}

/// Write the tree of `entries`. git says it at once when the content of a file is missing, and
/// refuses the commit after `pre-commit`: without the last `true` nothing may be committed.
pub(super) fn tree_of(
    repo: &mut Repository,
    entries: &[IndexEntry],
) -> CliResult<(Oid, CacheTree, bool)> {
    let format = repo.object_format();
    if !entries.is_empty() {
        let (oid, cache, missing) = crate::write_tree::write_tree_of_known_files(repo, entries)?;
        if let Some(what) = &missing {
            eprintln!("error: {what}");
        }
        return Ok((oid, cache, missing.is_none()));
    }
    let empty = RawObject::new(ObjectKind::Tree, Vec::new());
    let oid = repo.store_mut().put(format, &empty)?;
    let cache_tree = CacheTree {
        name: String::new(),
        entry_count: 0,
        oid: Some(oid),
        subtrees: Vec::new(),
    };
    Ok((oid, cache_tree, true))
}

/// Does `HEAD` have `tree` already? Without a commit yet: is there no file in it?
pub(super) fn is_at_head(repo: &Repository, tree: Oid, no_file: bool) -> CliResult<bool> {
    let Ok(head) = repo.head_oid() else {
        return Ok(no_file);
    };
    Ok(super::log_format::read_commit(repo, &head)?.tree == tree)
}

/// Let `HEAD`, or the branch that it names, go from `old` to `new`. It is refused when a
/// hook or somebody else has moved it from `old`.
pub(super) fn move_head(
    repo: &mut Repository,
    old: Option<&Oid>,
    new: &Oid,
    why: &str,
) -> CliResult<()> {
    repo.refs().check_tables("HEAD")?;
    let branch = match repo.head_target()? {
        RefTarget::Symbolic(name) => Some(name),
        RefTarget::Direct(_) => None,
    };
    let name = branch.as_deref().unwrap_or("HEAD");
    let moved = match old {
        Some(_) => repo.refs_mut().update(name, new, old),
        None => repo.refs_mut().update_if_absent(name, new),
    };
    if let Err(RefsError::UpdateRejected { expected, actual }) = moved {
        let is = match old {
            None => "reference already exists".into(),
            Some(_) if actual == "(missing)" => format!("unable to resolve reference '{name}'"),
            Some(_) => format!("is at {actual} but expected {expected}"),
        };
        return Err(CliError::fatal(format!("cannot lock ref 'HEAD': {is}")));
    }
    moved?;
    let _ = match &branch {
        Some(name) => crate::reflog::append_head_and_branch(repo, name, old, new, why),
        None => crate::reflog::append_reflog(repo, "HEAD", old, new, why),
    };
    Ok(())
}

/// The tree of the commit: `first`, or the one of what is staged `after` the hook.
pub(super) fn tree_to_commit(
    repo: &mut Repository,
    first: (Oid, CacheTree, bool),
    after: Option<Staged>,
    before: &[IndexEntry],
) -> CliResult<Oid> {
    let again = after.is_some() || !first.2;
    let (tree, _, complete) = if again {
        let entries = after.as_ref().map_or(before, |(entries, _)| entries);
        tree_of(repo, entries)?
    } else {
        first
    };
    if !complete {
        return Err(CliError::Msg("Error building trees".into()));
    }
    Ok(tree)
}

/// Keep the tree of [`tree_of`] in the index that has its files, for the next command. This is
/// before the first hook: while a hook or the editor runs, somebody may stage more.
pub(super) fn keep_tree(repo: &Repository, index: &Index, first: &(Oid, CacheTree, bool)) {
    let (tree, cache_tree, complete) = first;
    let known = index.cache_tree(repo.oid_kind()).is_some_and(|known| {
        let entries = known.entry_count as usize == index.entries.len();
        known.is_valid() && known.oid == Some(*tree) && entries
    });
    if *complete && !(known && repo.index_path().is_file()) {
        let _ = crate::util::write_index_with_cache_tree(repo, index, cache_tree);
    }
}

/// The index that the hooks and the editor of a commit are told of, when it is not simply the usual one.
pub(super) struct HookIndex {
    own: Option<DryRunIndex>,
    _told: Option<IndexOfHooks>,
}

impl HookIndex {
    /// With `paths` the commit is made of `HEAD` and the named paths, and the index keeps
    /// what else is staged. The hooks then get an index of the commit, which goes away with
    /// it: what `pre-commit` stages is in the commit, and not in the index.
    ///
    /// `staged_now`: `-a` or paths have staged something for this commit. git names the index
    /// with its whole path then.
    pub(super) fn new(
        repo: &Repository,
        (no_verify, asks_editor): (bool, bool),
        paths: Option<&[IndexEntry]>,
        staged_now: bool,
    ) -> CliResult<Self> {
        let mut asked = vec!["prepare-commit-msg"];
        if !no_verify {
            asked.extend([PRE_COMMIT, "commit-msg"]);
        }
        let mut any = asks_editor;
        for hook in asked {
            any |= executable_hook_path(repo, hook)?.is_some();
        }
        if !any {
            let (own, _told) = (None, None);
            return Ok(Self { own, _told });
        }
        let own = paths.map(|entries| index_of(repo, entries)).transpose()?;
        let _told = match &own {
            Some(own) => Some(IndexOfHooks::is(own.path())),
            None => staged_now.then(|| IndexOfHooks::is(&repo.index_path())),
        };
        Ok(Self { own, _told })
    }
}

const PRE_COMMIT: &str = "pre-commit";

/// Run `pre-commit`, and say what is staged then; `None` when there is no such hook.
pub(super) fn after_pre_commit(
    repo: &Repository,
    no_verify: bool,
    index: &mut HookIndex,
    whole: bool,
) -> CliResult<Option<Staged>> {
    let after = if no_verify || executable_hook_path(repo, PRE_COMMIT)?.is_none() {
        None
    } else {
        run_sync_hook_with_args(repo, false, PRE_COMMIT, &[], None)?;
        let index = read_index_raw(repo)?;
        if index.entries.iter().any(|e| e.stage() != 0) {
            return Err(unmerged_files());
        }
        Some(staged(index, whole))
    };
    if let Some(own) = &mut index.own {
        own.set_aside();
    }
    Ok(after)
}

/// An index with `entries`; those that the real index has too keep the file times.
fn index_of(repo: &Repository, entries: &[IndexEntry]) -> CliResult<DryRunIndex> {
    let own = DryRunIndex::of_paths(repo)?;
    let mut index = read_index_raw(repo)?;
    let mut known: BTreeMap<String, IndexEntry> = BTreeMap::new();
    for e in index.entries.drain(..).filter(|e| e.stage() == 0) {
        known.insert(e.path.clone(), e);
    }
    index.entries = entries
        .iter()
        .map(|e| match known.remove(&e.path) {
            Some(k) if (k.oid, k.mode) == (e.oid, e.mode) => k,
            _ => e.clone(),
        })
        .collect();
    if index.is_sparse() && !entries.iter().any(IndexEntry::is_sparse_dir) {
        index.set_sparse_marker(false);
    }
    write_index(repo, &index)?;
    Ok(own)
}
