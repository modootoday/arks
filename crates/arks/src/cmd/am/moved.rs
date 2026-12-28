//! `git am --abort`, also when `HEAD` moved since the last patch.
//!
//! Cite: <https://git-scm.com/docs/git-am#Documentation/git-am.txt---abort>

use super::clean_index::clean_index;
use crate::cmd::delete_ref::delete_ref_any;
use crate::cmd::shared::{ObjKind, peel_to_kind, resolve_rev};
use crate::error::{CliError, CliResult};
use crate::reflog::append_reflog;
use crate::util::{open_repo, work_tree};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::fs;
use std::path::Path;

/// Record where `am` leaves `HEAD`.
pub(super) fn head_is_ours(dir: &Path, repo: &Repository) -> CliResult<()> {
    if let Ok(head) = repo.head_oid() {
        fs::write(dir.join("abort-safety"), format!("{}\n", head.to_hex()))?;
    }
    Ok(())
}

/// Go back to where `am` began. A `HEAD` that is somewhere else than where `am`
/// left it stays: the way back would take a branch away from other commits.
pub(super) fn abort(dir: &Path) -> CliResult<()> {
    let mut repo = open_repo()?;
    let head = repo.head_oid()?;
    let left_at = fs::read_to_string(dir.join("abort-safety")).unwrap_or_default();
    if left_at.trim() != head.to_hex() {
        eprintln!(
            "warning: You seem to have moved HEAD since the last 'am' failure.\nNot rewinding to ORIG_HEAD"
        );
        return Ok(fs::remove_dir_all(dir)?);
    }
    let work = work_tree(&repo)?;
    let Ok(orig) = resolve_rev(&repo, "ORIG_HEAD") else {
        without_orig_head(&mut repo, &work, &head)?;
        return Ok(fs::remove_dir_all(dir)?);
    };
    let hex = orig.to_hex();
    let Ok(commit) = peel_to_kind(&repo, &orig, ObjKind::Commit, "ORIG_HEAD") else {
        let text = format!("error: Could not parse object '{hex}'.\nfatal: failed to clean index");
        return Err(CliError::Exit(128, text));
    };
    clean_index(&repo, &work, &commit)?;
    if commit != orig {
        // A tag: git has the files of its commit in place when it refuses.
        let branch = match repo.head_target()? {
            RefTarget::Symbolic(branch) => branch,
            RefTarget::Direct(_) => "HEAD".into(),
        };
        return Err(CliError::fatal(format!(
            "update_ref failed for ref 'HEAD': cannot update ref '{branch}': \
             trying to write non-commit object {hex} to branch '{branch}'"
        )));
    }
    let has_moved = head != orig;
    let branch = match repo.head_target()? {
        RefTarget::Symbolic(branch) => Some(branch),
        RefTarget::Direct(_) => None,
    };
    // A line that cannot be written stops nothing: the files are back already.
    let log = |repo: &Repository, name: &str| {
        let _ = append_reflog(repo, name, Some(&head), &orig, "am --abort");
    };
    if has_moved {
        let (name, old) = match &branch {
            Some(branch) => (branch.as_str(), Some(&head)),
            None => ("HEAD", None),
        };
        repo.refs_mut().update(name, &orig, old)?;
        if branch.is_some() {
            log(&repo, name);
        }
    }
    // On a branch git writes the line for `HEAD` in every case.
    if has_moved || branch.is_some() {
        log(&repo, "HEAD");
    }
    Ok(fs::remove_dir_all(dir)?)
}

/// `--abort` when `ORIG_HEAD` is missing or cannot be read: every tracked file is removed,
/// and the branch with its reflog, as in git. A detached `HEAD` is removed itself. The
/// repository is found again when somebody writes that file.
fn without_orig_head(repo: &mut Repository, work: &Path, head: &Oid) -> CliResult<()> {
    let orig = repo.git_dir().join("ORIG_HEAD");
    if fs::read_to_string(orig).is_ok_and(|text| text.starts_with("ref: ")) {
        eprintln!("warning: ignoring dangling symref ORIG_HEAD");
    }
    let format = repo.object_format();
    let no_files = RawObject::new(ObjectKind::Tree, Vec::new());
    let no_files = repo.store_mut().put(format, &no_files)?;
    clean_index(repo, work, &no_files)?;
    let logs = |dir: &Path, name: &str| fs::remove_file(dir.join("logs").join(name));
    match repo.head_target()? {
        RefTarget::Symbolic(branch) => {
            delete_ref_any(repo, &branch)?;
            let _ = logs(repo.common_dir(), &branch);
            let none = Oid::from_hex(&"0".repeat(head.to_hex().len()))
                .map_err(|e| CliError::Msg(e.to_string()))?;
            append_reflog(repo, "HEAD", Some(head), &none, "")
        }
        RefTarget::Direct(_) => {
            let _ = logs(repo.git_dir(), "HEAD");
            Ok(fs::remove_file(repo.git_dir().join("HEAD"))?)
        }
    }
}
