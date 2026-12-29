//! `HEAD` in `reset`: a branch without a commit, and the move to another commit.
//!
//! Primary: <https://git-scm.com/docs/git-reset>.

use crate::cmd::shared::{peel_tags, resolve_rev};
use crate::error::{CliError, CliResult};
use arks_index::{Index, IndexLockGuard};
use arks_object::ObjectKind;
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;

/// `HEAD` names a branch that has no commit yet.
pub(super) fn on_unborn_branch(repo: &Repository) -> CliResult<bool> {
    let RefTarget::Symbolic(name) = repo.head_target()? else {
        return Ok(false);
    };
    let found = repo.refs().resolve(&name);
    Ok(matches!(found, Err(arks_refs::RefsError::NotFound(_))))
}

/// `HEAD` names a branch whose file is there but names no object. git takes such a branch for one
/// without a commit in some commands, and refuses in others.
pub(super) fn on_damaged_branch(repo: &Repository) -> bool {
    let Ok(RefTarget::Symbolic(name)) = repo.head_target() else {
        return false;
    };
    let found = repo.refs().resolve(&name);
    !matches!(found, Ok(_) | Err(arks_refs::RefsError::NotFound(_)))
}

/// The commit that `rev` names, and with paths also a tree. What is neither is refused before
/// anything is written: the branch would name it.
pub(super) fn target(repo: &Repository, rev: &str, with_paths: bool) -> CliResult<Oid> {
    let named = resolve_rev(repo, rev)?;
    let (found, kind) = if named == super::switch_tree::empty_tree(repo)? {
        // git knows this tree also where the repository does not have it.
        (named, Some(ObjectKind::Tree))
    } else {
        let found = peel_tags(repo, &named).unwrap_or(named);
        let object = repo.store().get_shared(&found);
        (found, object.ok().map(|object| object.kind))
    };
    let why = match kind {
        Some(ObjectKind::Commit) => return Ok(found),
        Some(ObjectKind::Tree) if with_paths => return Ok(found),
        Some(kind) if !with_paths => {
            let (id, kind) = (named.to_hex(), kind.as_str());
            format!("error: object {id} is a {kind}, not a commit\n")
        }
        _ => String::new(),
    };
    let text = format!("{why}fatal: Could not parse object '{rev}'.");
    Err(CliError::Exit(128, text))
}

/// The error of `--keep` without a commit: there is nothing to compare the files with.
pub(super) fn nothing_to_keep(rev: &str) -> CliError {
    let last = super::merge_reset::reset_failed(rev);
    let text = format!("error: You do not have a valid HEAD.\nfatal: {last}");
    CliError::Exit(128, text)
}

/// The index that a `reset` starts from, and its lock. As in git, the index is read first and the
/// lock is taken then, and what was read counts. A soft reset needs neither, but it ends when the
/// file is no index. A hard one and one of all paths write a new index, see
/// [`crate::util::read_index_to_replace`].
pub(super) fn read_and_lock(
    repo: &Repository,
    mode: &str,
    all_paths: bool,
) -> CliResult<(Index, Option<IndexLockGuard>)> {
    if mode == "soft" {
        let index = crate::util::read_index_to_replace(repo)?;
        crate::cmd::merge_unfinished::refuse_reset(repo, mode)?;
        return Ok((index, None));
    }
    let mut index = crate::util::read_index_first(repo);
    if index.is_err() && (mode == "hard" || (all_paths && mode == "mixed")) {
        index = crate::util::read_index_to_replace(repo);
    }
    crate::cmd::merge_unfinished::refuse_reset(repo, mode)?;
    let lock = crate::index_lock::keep_after_reading(repo);
    Ok((index?, Some(lock?)))
}

/// Let the branch of `HEAD`, or a detached `HEAD`, name `target`.
pub(super) fn move_head(
    repo: &mut Repository,
    rev: &str,
    target: &Oid,
    old: Option<&Oid>,
) -> CliResult<()> {
    crate::cmd::unreadable_refs::refuse_new_head(repo)?;
    let branch = match repo.head_target()? {
        RefTarget::Symbolic(name) => Some(name),
        RefTarget::Direct(_) => None,
    };
    let moved = branch.as_deref().unwrap_or("HEAD");
    repo.refs_mut().update(moved, target, old)?;
    if let Some(old) = old {
        let _ = repo.refs_mut().update("ORIG_HEAD", old, None);
    }
    let why = format!("reset: moving to {rev}");
    let _ = match &branch {
        Some(name) => crate::reflog::append_head_and_branch(repo, name, old, target, &why),
        None => crate::reflog::append_reflog(repo, "HEAD", old, target, &why),
    };
    Ok(())
}

pub(super) fn mode_of_reset(p: &crate::cmd::opt_parse::Parsed) -> &'static str {
    named_mode(p).unwrap_or("mixed")
}

/// The last mode that the command line names.
pub(super) fn named_mode(p: &crate::cmd::opt_parse::Parsed) -> Option<&'static str> {
    use crate::cmd::opt_parse::Item;
    let modes = p.items.iter().rev().filter_map(|item| match item {
        Item::Opt {
            key, neg: false, ..
        } => Some(*key),
        _ => None,
    });
    let mut modes = modes.filter(|k| matches!(*k, "soft" | "mixed" | "hard" | "merge" | "keep"));
    modes.next()
}

/// `None` when the words of the command line are no `reset`.
pub(crate) fn reset_mode(args: &[String]) -> Option<&'static str> {
    use crate::cmd::opt_parse::{Mode, parse};
    let defs = crate::cmd::porcelain_opts::RESET;
    let p = parse("reset", args, defs, Mode::default()).ok()?;
    Some(mode_of_reset(&p))
}
