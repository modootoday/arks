//! `commit <path>`: which paths are staged, and when it is refused.
//!
//! Cite: <https://git-scm.com/docs/git-commit> (`--only`, `--include`).

use crate::cmd::commit::tree_map;
use crate::cmd::core::{cmd_add, pathspec_rel};
use crate::cmd::marked;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree, write_index};
use std::fs;

/// Take the named paths from the work tree, tracked files only: what the index
/// has, and without `--include` what `HEAD` has too (git-commit(1)).
pub(super) fn stage_named_paths(pathspecs: &[String], include: bool) -> CliResult<()> {
    use crate::cmd::log_format::path_in_specs;
    let repo = open_repo()?;
    let work = work_tree(&repo)?;
    let index = read_index(&repo)?;
    let tracked = || {
        let merged = index.entries.iter().filter(|e| e.stage() == 0);
        merged.map(|e| e.path.as_str())
    };
    let left = marked::not_taken(&repo, &work, &index.entries);
    let has_file = |p: &str| left.contains(p) && work.join(p).symlink_metadata().is_ok();
    let literal = |p: &str| work.join(p).to_string_lossy().into_owned();
    let mut update = vec!["-u".to_string(), "--sparse".into(), "--".into()];
    let mut specs = Vec::with_capacity(pathspecs.len());
    for spec in pathspecs {
        let rel = pathspec_rel(&work, spec)?;
        let one = [rel.clone()];
        let named: Vec<&str> = tracked().filter(|p| path_in_specs(p, &one)).collect();
        let mut taken = named.iter().filter(|p| !left.contains(**p)).peekable();
        // A glob is resolved here: `add` takes literal paths. So is what names a file to leave.
        let is_glob = rel.contains(['*', '?', '[']) && !tracked().any(|p| p == rel);
        if is_glob || named.iter().any(|p| has_file(p)) {
            update.extend(taken.map(|p| literal(p)));
        } else if taken.peek().is_some() {
            update.push(spec.clone());
        }
        specs.push(rel);
    }
    // A directory in the place of a tracked file is no deletion here: Git takes
    // it for a repository without a commit, and stops before it changes a thing.
    let stuck = |e: &&arks_index::IndexEntry| {
        let abs = work.join(&e.path);
        e.stage() == 0
            && e.mode != 0o160000
            && path_in_specs(&e.path, &specs)
            && fs::symlink_metadata(&abs).is_ok_and(|m| m.is_dir())
            && !abs.join(".git").exists()
    };
    if let Some(e) = index.entries.iter().find(stuck).filter(|_| !include) {
        return Err(CliError::Exit(
            128,
            format!(
                "error: '{}' does not have a commit checked out\nfatal: updating files failed",
                e.path
            ),
        ));
    }
    // Unmerged paths, and paths that only `HEAD` has, are added by name.
    let known: std::collections::HashSet<&str> = tracked().collect();
    let mut other: std::collections::BTreeSet<String> = index
        .entries
        .iter()
        .filter(|e| e.stage() != 0)
        .map(|e| e.path.clone())
        .collect();
    if !include {
        other.extend(tree_map(&repo, repo.head_oid().ok().as_ref())?.into_keys());
    }
    let mut add = vec!["-f".to_string(), "--sparse".into(), "--".into()];
    add.extend(
        other
            .iter()
            .filter(|p| !known.contains(p.as_str()) && path_in_specs(p, &specs))
            .filter(|p| fs::symlink_metadata(work.join(p)).is_ok_and(|m| !m.is_dir()))
            .map(|p| literal(p)),
    );
    for args in [update, add] {
        if args.len() > 3 {
            cmd_add(&args)?;
        }
    }
    // A conflicted path whose file is gone is committed as removed.
    let gone = |e: &arks_index::IndexEntry| {
        e.stage() != 0
            && path_in_specs(&e.path, &specs)
            && fs::symlink_metadata(work.join(&e.path)).is_err()
    };
    if index.entries.iter().any(gone) {
        let mut index = read_index(&repo)?;
        index.entries.retain(|e| !gone(e));
        write_index(&repo, &index)?;
    }
    Ok(())
}

/// The operation in progress that a commit of named paths would cut short.
pub(super) fn partial_commit_blocker(git_dir: &std::path::Path) -> Option<&'static str> {
    let has = |name: &str| git_dir.join(name).exists();
    if has("MERGE_HEAD") {
        Some("merge")
    } else if has("CHERRY_PICK_HEAD") && !has("rebase-merge") && !has("rebase-apply") {
        Some("cherry-pick")
    } else {
        None
    }
}

pub(super) fn unmerged_files() -> CliError {
    CliError::Exit(
        128,
        "error: Committing is not possible because you have unmerged files.\nhint: Fix them up in the work tree, and then use 'git add/rm <file>'\nhint: as appropriate to mark resolution and make a commit.\nfatal: Exiting because of an unresolved conflict."
            .into(),
    )
}

/// Every pathspec must name something in the index or HEAD.
pub(super) fn check_pathspecs_known(specs: &[String]) -> CliResult<()> {
    let repo = open_repo()?;
    let work = work_tree(&repo)?;
    let mut known: Vec<String> = read_index(&repo)?
        .entries
        .iter()
        .map(|e| e.path.clone())
        .collect();
    known.extend(tree_map(&repo, repo.head_oid().ok().as_ref())?.into_keys());
    for s in specs {
        let rel = pathspec_rel(&work, s)?;
        let one = [rel];
        if !known
            .iter()
            .any(|k| crate::cmd::log_format::path_in_specs(k, &one))
        {
            return Err(CliError::Exit(
                1,
                format!("error: pathspec '{s}' did not match any file(s) known to git"),
            ));
        }
    }
    Ok(())
}

/// Without `--include`, paths named to `commit` are taken from the work tree even when they have
/// the assume-unchanged bit, and lose it.
pub(super) fn clear_assume_unchanged(pathspecs: &[String]) -> CliResult<()> {
    let repo = open_repo()?;
    let _lock = crate::index_lock::hold(&repo)?;
    let mut index = read_index(&repo)?;
    if !index.entries.iter().any(|e| e.is_assume_unchanged()) {
        return Ok(());
    }
    let work = work_tree(&repo)?;
    let specs = pathspecs.iter().map(|p| pathspec_rel(&work, p));
    let specs = specs.collect::<CliResult<Vec<_>>>()?;
    let named = |e: &&mut arks_index::IndexEntry| {
        e.is_assume_unchanged() && crate::cmd::log_format::path_in_specs(&e.path, &specs)
    };
    let mut changed = false;
    for e in index.entries.iter_mut().filter(named) {
        e.flags &= !arks_index::CE_VALID;
        changed = true;
    }
    if changed {
        write_index(&repo, &index)?;
    }
    Ok(())
}
