//! What `rebase` starts from, what the start tells, and the ends without an open rebase.

use super::{Opts, autostash};
use crate::cmd::shared::{ObjKind, abbrev_hex, peel_to_kind, resolve_rev};
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// The name in `head-name` when no branch is rebased.
pub(super) const DETACHED: &str = "detached HEAD";

/// The commit and the full name of `<branch>` in `rebase <upstream> <branch>`: only the short
/// name of a branch means the branch, everything else a commit.
pub(super) fn named(repo: &Repository, name: &str) -> CliResult<(Oid, String)> {
    let full = format!("refs/heads/{name}");
    if let Ok(tip) = repo.refs().resolve(&full) {
        crate::cmd::branch::refuse_branch_held_elsewhere(repo, name, &full)?;
        return Ok((tip, full));
    }
    resolve_rev(repo, name)
        .and_then(|oid| peel_to_kind(repo, &oid, ObjKind::Commit, name))
        .map(|oid| (oid, DETACHED.into()))
        .map_err(|_| CliError::fatal(format!("no such branch/commit '{name}'")))
}

/// Give the work tree and the index the files of `to`. The commit that they had is returned.
fn switch_files(repo: &Repository, work: &Path, at: Option<Oid>, to: &Oid) -> CliResult<Oid> {
    let at = at.ok_or_else(|| CliError::Msg("could not determine HEAD revision".into()))?;
    crate::cmd::switch_tree::two_way_switch(repo, work, Some(&at), to)?;
    refuse_moved(repo, &at)?;
    Ok(at)
}

/// Another process gave HEAD another commit while the files were written.
fn refuse_moved(repo: &Repository, head: &Oid) -> CliResult<()> {
    match repo.head_oid() {
        Ok(now) if now != *head => Err(CliError::Msg(format!(
            "update_ref failed for ref 'HEAD': cannot lock ref 'HEAD': is at {} but expected {}",
            now.to_hex(),
            head.to_hex()
        ))),
        _ => Ok(()),
    }
}

/// Check out the new base. The commit that HEAD had is returned.
pub(super) fn detach(
    repo: &mut Repository,
    work: &Path,
    at: Option<Oid>,
    onto: &Oid,
) -> CliResult<Oid> {
    let at = switch_files(repo, work, at, onto)?;
    repo.refs_mut().update("HEAD", onto, None)?;
    Ok(at)
}

/// There is nothing to rebase in `<branch>`: only switch to it.
pub(super) fn go_to(
    repo: &mut Repository,
    at: Option<Oid>,
    (to, full): (&Oid, &str),
    name: &str,
) -> CliResult<()> {
    let work = crate::util::work_tree(repo)?;
    let at = match switch_files(repo, &work, at, to) {
        Ok(at) => at,
        Err(why) => {
            print_error(&why);
            eprintln!("error: could not switch to {name}");
            return Err(CliError::silent(1));
        }
    };
    // As in git, the log of HEAD has a second line when HEAD is on that branch already.
    let is_on_it = matches!(repo.head_target()?, RefTarget::Symbolic(name) if name == full);
    if full == DETACHED {
        repo.refs_mut().update("HEAD", to, None)?;
    } else {
        repo.refs_mut().set_symbolic("HEAD", full)?;
    }
    let what = format!("rebase: checkout {name}");
    for _ in 0..=usize::from(is_on_it) {
        let _ = crate::reflog::append_reflog(repo, "HEAD", Some(&at), to, &what);
    }
    crate::cmd::hooks::run_post_checkout_best_effort(repo, &at, to);
    Ok(())
}

/// The files of the new base could not be checked out: no rebase is left open, and the edits
/// that were set aside come back.
pub(super) fn not_detached(
    repo: &Repository,
    dir: &Path,
    o: &Opts,
    why: &CliError,
) -> CliResult<CliError> {
    print_error(why);
    autostash::bring_back(repo, dir)?;
    fs::remove_dir_all(dir)?;
    let could = if o.apply { "Could" } else { "could" };
    Ok(CliError::Exit(1, format!("error: {could} not detach HEAD")))
}

fn print_error(why: &CliError) {
    let text = why.to_string();
    let text = ["error: ", "fatal: "]
        .iter()
        .find_map(|word| text.strip_prefix(word))
        .unwrap_or(&text);
    eprintln!("error: {text}");
}

pub(super) fn tell_skipped(repo: &Repository, skipped: &[Oid]) {
    for c in skipped {
        eprintln!(
            "warning: skipped previously applied commit {}",
            abbrev_hex(repo, c, 7)
        );
    }
    if !skipped.is_empty() {
        eprintln!(
            "hint: use --reapply-cherry-picks to include skipped commits\nhint: Disable this message with \"git config advice.skippedCherryPicks false\""
        );
    }
}

/// What is up to date. git names a detached HEAD plainly: "HEAD is up to date."
pub(super) fn what_is_current(head_name: &str) -> String {
    match head_name.strip_prefix("refs/") {
        Some(name) => format!(
            "Current branch {}",
            name.strip_prefix("heads/").unwrap_or(head_name)
        ),
        None => "HEAD".into(),
    }
}
