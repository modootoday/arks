//! A workspace whose files are in a directory: its commit, and what `sandbox promote` keeps.

use super::ws::{ensure_within_workspace_root, refuse_existing, refuse_non_empty_target_dir};
use super::{colocated, ws_changes};
use crate::cmd::ignore::Ignore;
use crate::cmd::shared::is_ancestor;
use crate::error::{CliError, CliResult};
use crate::util::work_tree;
use arks_index::{CE_SKIP_WORKTREE, IndexEntry};
use arks_kinetic::{InMemoryWorkspace, OverlayEdit, SparseProfile, WorkspaceRecord};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The name of a new sandbox, and its directory when it has one.
type Place = (String, Option<PathBuf>);

/// The places of new sandboxes, `count` of them with names that begin with `prefix`. Refuses, before
/// one is made, when a workspace of such a name exists or a directory is not empty. The names are
/// locked as long as the second value lives.
pub(super) fn reserve(
    repo: &Repository,
    (prefix, count): (&str, usize),
    use_cow: bool,
    dir: Option<&Path>,
) -> CliResult<(Vec<Place>, Vec<arks_kinetic::LaneLockGuard>)> {
    let mut places = Vec::with_capacity(count);
    let mut locks = Vec::with_capacity(count);
    for n in 0..count {
        let id = format!("{prefix}-{n:02}");
        colocated::validate_workspace_id(&id)?;
        let lock = arks_kinetic::acquire_workspace_lock(repo.common_dir(), &id, "sandbox fork");
        locks.push(lock.map_err(|e| CliError::Msg(e.to_string()))?);
        refuse_existing(repo, &id)?;
        let place = use_cow.then(|| match dir {
            Some(dir) => dir.to_path_buf(),
            None => colocated::default_external_workspace_root(repo, &format!("{id}-wt")),
        });
        if let Some(place) = &place {
            colocated::validate_external_workspace_dir(repo, place)?;
            refuse_non_empty_target_dir(place)?;
        }
        places.push((id, place));
    }
    Ok((places, locks))
}

/// The commit that the directory is at.
pub(super) fn head(repo: &Repository, id: &str) -> Option<Oid> {
    let info = colocated::linked_worktree_info_for_workspace(repo, id)?;
    Oid::from_hex(&info.head_oid?).ok()
}

/// Before an edit goes into the overlay and the directory: from here on they are the same when
/// the overlay is empty and begins at the commit of the directory.
pub(crate) fn note(repo: &Repository, rec: &WorkspaceRecord, mem: &mut InMemoryWorkspace) {
    if !mem.on_disk && mem.overlay.is_empty() && rec.directory().is_some() {
        let head = head(repo, &rec.workspace_id);
        mem.on_disk = head.is_some_and(|head| head.to_hex() == mem.base_commit_oid);
    }
}

/// What the directory has at `path`; an error when that is not a plain file.
fn content(root: &Path, path: &str) -> CliResult<Option<Vec<u8>>> {
    let place = ensure_within_workspace_root(root, path)?;
    match fs::symlink_metadata(&place) {
        Ok(meta) if meta.is_file() => Ok(Some(fs::read(&place)?)),
        Ok(_) => Err(CliError::Msg(format!("'{path}' is not a regular file"))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The edits that an older version left in the overlay alone.
fn unsaved<'a>(mem: &'a InMemoryWorkspace, root: &Path) -> Vec<(&'a String, Option<&'a [u8]>)> {
    if mem.on_disk {
        return Vec::new();
    }
    let edits = mem.overlay.iter().map(|(path, edit)| match edit {
        OverlayEdit::Put { bytes, .. } => (path, Some(&bytes[..])),
        OverlayEdit::Delete => (path, None),
    });
    let is_there = |path: &str, new| content(root, path).is_ok_and(|now| now.as_deref() == new);
    edits.filter(|(path, new)| !is_there(path, *new)).collect()
}

/// Make the directory ready for its commit: what is in the overlay `mem` alone is written there
/// first. Gives the parent of the commit and the paths of the parent that stay in it although
/// they are not in the directory.
pub(super) fn prepare(
    repo: &Repository,
    rec: &WorkspaceRecord,
    root: &Path,
    mem: Option<&InMemoryWorkspace>,
) -> CliResult<(Oid, BTreeSet<String>)> {
    let id = &rec.workspace_id;
    let recorded = Oid::from_hex(&rec.current_commit_oid)?;
    // A commit made in the directory itself stays below the new one.
    let parent = head(repo, id).unwrap_or(recorded);
    let mut outside = outside(repo, id)?;
    let Some(mem) = mem else {
        return Ok((parent, outside));
    };
    if !mem.on_disk && parent != recorded && !is_ancestor(repo, &recorded, &parent)? {
        let (commit, root) = (recorded.to_hex(), root.display());
        return Err(CliError::Msg(format!(
            "the last commit of workspace `{id}` is not in its directory\n\
             merge it there first: arks -C '{root}' merge {commit}"
        )));
    }
    let base = InMemoryWorkspace {
        overlay: BTreeMap::new(),
        ..mem.clone()
    };
    let edits = unsaved(mem, root);
    let mut changed = Vec::new();
    for (path, _) in &edits {
        let old = base.read_file(repo, path);
        let old = old.map_err(|e| CliError::Msg(e.to_string()))?;
        let is_old = |now: Option<_>| now == old || now.is_none() && outside.contains(*path);
        if !content(root, path).is_ok_and(is_old) {
            changed.push(path.as_str());
        }
    }
    if !changed.is_empty() {
        return Err(CliError::Msg(format!(
            "workspace `{id}` holds other contents than its directory for files that were changed \
             there too:\n  {}\nsee them with `arks ws exec {id} --read <path>`, and give each file \
             the content to commit with `arks sandbox write {id} <path> --content <text>`",
            changed.join("\n  ")
        )));
    }
    for (path, new) in edits {
        let place = ensure_within_workspace_root(root, path)?;
        match new {
            Some(bytes) => {
                if let Some(above) = place.parent() {
                    fs::create_dir_all(above)?;
                }
                fs::write(&place, bytes)?;
            }
            None if place.exists() => fs::remove_file(&place)?,
            None => {}
        }
    }
    outside.retain(|path| mem.overlay.get(path) != Some(&OverlayEdit::Delete));
    Ok((parent, outside))
}

/// Refuse when the overlay of a workspace has edits that are in no commit and in no directory.
/// `way` is what the user can do.
fn refuse_overlay(rec: &WorkspaceRecord, way: &str) -> CliResult<()> {
    let edits: Vec<_> = match (&rec.in_memory, rec.directory()) {
        (Some(mem), Some(root)) => unsaved(mem, root).into_iter().map(|e| e.0).collect(),
        (Some(mem), None) => mem.overlay.keys().collect(),
        (None, _) => Vec::new(),
    };
    refuse_edits(rec, edits, way)
}

/// Refuse when the directory has a file that `ws exec` or `sandbox write` was given by name, that
/// `.gitignore` names, and that is not in the commit of the directory. `status` does not show it.
fn refuse_ignored(repo: &Repository, rec: &WorkspaceRecord, way: &str) -> CliResult<()> {
    let root = rec.directory().filter(|root| root.exists());
    let (Some(mem), Some(root)) = (&rec.in_memory, root) else {
        return Ok(());
    };
    let recorded = Oid::from_hex(&rec.current_commit_oid)?;
    let commit = head(repo, &rec.workspace_id).unwrap_or(recorded);
    let commit = InMemoryWorkspace::spawn(repo, &rec.workspace_id, commit);
    let commit = commit.map_err(|e| CliError::Msg(e.to_string()))?;
    let mut ignore = Ignore::new(root);
    let mut edits = Vec::new();
    for path in mem.overlay.keys() {
        let rule = ignore.matching_with_parents(path, false);
        if !rule.is_some_and(|rule| rule.excluded) {
            continue;
        }
        let old = commit.read_file(repo, path);
        let old = old.map_err(|e| CliError::Msg(e.to_string()))?;
        if !content(root, path).is_ok_and(|now| now.is_none() || now == old) {
            edits.push(path);
        }
    }
    ignore.check()?;
    refuse_edits(rec, edits, way)
}

fn refuse_edits(rec: &WorkspaceRecord, edits: Vec<&String>, way: &str) -> CliResult<()> {
    if edits.is_empty() {
        return Ok(());
    }
    let edits: Vec<&str> = edits.into_iter().take(10).map(String::as_str).collect();
    Err(CliError::Msg(format!(
        "workspace `{}` has edits that are not committed, {way}:\n  {}",
        rec.workspace_id,
        edits.join("\n  ")
    )))
}

/// Refuse to remove a workspace whose record names edits that would be deleted with it.
pub(super) fn refuse_remove(
    repo: &Repository,
    rec: &WorkspaceRecord,
    keep_files: bool,
) -> CliResult<()> {
    let commit = format!(
        "run `arks sandbox commit {} -m <message>` first",
        rec.workspace_id
    );
    let way = format!("{commit}, or use --force to delete them");
    refuse_overlay(rec, &way)?;
    match keep_files {
        true => Ok(()),
        false => refuse_ignored(repo, rec, &way),
    }
}

/// Refuse to promote a workspace that has something that the promoted commit does not have, in its
/// directory or in its overlay: it would be deleted with the workspace.
pub(crate) fn refuse_promote(
    repo: &Repository,
    rec: &WorkspaceRecord,
    can_force: bool,
) -> CliResult<()> {
    let id = &rec.workspace_id;
    let or_force = |what: &str| match can_force {
        true => format!(", or use --force to {what}"),
        false => String::new(),
    };
    let commit = format!("run `arks sandbox commit {id} -m <message>` first");
    let way = ws_changes::Way {
        changed: format!("{commit}{}", or_force("delete them")),
        unknown: format!("look at its directory first{}", or_force("delete it")),
    };
    ws_changes::refuse(repo, id, rec.root_path.as_deref().map(Path::new), &way)?;
    let changed = &way.changed;
    // The promotion over MCP commits the overlay of a workspace without a directory itself.
    if can_force || rec.directory().is_some() {
        refuse_overlay(rec, changed)?;
        refuse_ignored(repo, rec, changed)?;
    }
    let promoted = Oid::from_hex(&rec.current_commit_oid)?;
    if let Some(head) = head(repo, id)
        && head != promoted
        && !is_ancestor(repo, &head, &promoted)?
    {
        let head = head.to_hex();
        return Err(CliError::Msg(format!(
            "the commit {head} in the directory of workspace `{id}` would not be promoted, {changed}"
        )));
    }
    Ok(())
}

/// The paths that the index marks as not in the directory: outside of a sparse profile or
/// checkout. A commit of the directory does not delete them.
fn outside(repo: &Repository, id: &str) -> CliResult<BTreeSet<String>> {
    let is_marked = |flags: Option<u16>| flags.is_some_and(|f| f & CE_SKIP_WORKTREE != 0);
    let marked = entries(repo, id)?.into_iter().flatten();
    let marked = marked.filter(|entry| is_marked(entry.flags_extended));
    Ok(marked.map(|entry| entry.path).collect())
}

/// The entries of the index of the workspace, `None` when it has no index.
pub(super) fn entries(repo: &Repository, id: &str) -> CliResult<Option<Vec<IndexEntry>>> {
    let index = colocated::linked_worktree_admin_dir(repo, id).join("index");
    let index = match index.exists() {
        true => arks_kinetic::lock_and_read_index(&index, repo.oid_kind())?.1,
        false => None,
    };
    Ok(index.map(|index| index.entries))
}

/// Move the branch or the `HEAD` of the workspace from the commit `from` to `to`, and its index
/// with it. The caller holds the index.
pub(super) fn advance(
    repo: &mut Repository,
    rec: &WorkspaceRecord,
    root: &Path,
    [from, to]: [&Oid; 2],
) -> CliResult<()> {
    let id = &rec.workspace_id;
    let admin = colocated::linked_worktree_admin_dir(repo, id);
    if !admin.is_dir() {
        return Ok(());
    }
    let profile = rec.profile.as_deref().and_then(|name| {
        SparseProfile::load_resolved_from_tree(repo, to, name)
            .or_else(|_| SparseProfile::load_resolved_from_dir(root, name))
            .or_else(|_| {
                work_tree(repo)
                    .map_err(|e| arks_kinetic::KineticError::InvalidFormat(e.to_string()))
                    .and_then(|wt| SparseProfile::load_resolved_from_dir(&wt, name))
            })
            .ok()
    });
    let branch = colocated::linked_worktree_info_for_workspace(repo, id).and_then(|i| i.branch);
    if let Some(branch) = branch {
        repo.refs_mut().update(&branch, to, Some(from))?;
    } else if let Some(mut linked) = super::ws::ws_commit_hook_repo(repo, id) {
        linked.refs_mut().update("HEAD", to, Some(from))?;
    } else {
        let line = format!("{}\n", to.to_hex());
        arks_refs::write_ref_locked(&admin.join("HEAD"), line.as_bytes())?;
    }
    let index = admin.join("index");
    colocated::sync_index_to_tree_at(repo, Some(root), &index, to, profile.as_ref())
}
