//! `git am --abort`, also when `HEAD` moved since the last patch.
//!
//! Cite: <https://git-scm.com/docs/git-am#Documentation/git-am.txt---abort>

use crate::cmd::shared::{ObjKind, peel_to_kind, resolve_rev};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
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
    let orig = way_back(&repo, dir)?;
    let work = work_tree(&repo)?;
    let hex = orig.to_hex();
    let Ok(commit) = peel_to_kind(&repo, &orig, ObjKind::Commit, "ORIG_HEAD") else {
        let text = format!("error: Could not parse object '{hex}'.\nfatal: failed to clean index");
        return Err(CliError::Exit(128, text));
    };
    crate::cmd::merge_reset::merge_reset_tree(&repo, &work, &commit, "failed to clean index")?;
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
    if head != orig {
        match repo.head_target()? {
            RefTarget::Symbolic(branch) => {
                repo.refs_mut().update(&branch, &orig, Some(&head))?;
            }
            RefTarget::Direct(_) => {
                repo.refs_mut().update("HEAD", &orig, None)?;
            }
        }
    }
    Ok(fs::remove_dir_all(dir)?)
}

/// Where `--abort` goes: to `ORIG_HEAD` as in git, which a `reset` in between has
/// set. Without one git leaves the branch with no commit; arks goes to the start
/// that `am` has noted.
fn way_back(repo: &Repository, dir: &Path) -> CliResult<Oid> {
    if let Ok(orig) = resolve_rev(repo, "ORIG_HEAD") {
        return Ok(orig);
    }
    resolve_rev(repo, fs::read_to_string(dir.join("orig-head"))?.trim())
}
