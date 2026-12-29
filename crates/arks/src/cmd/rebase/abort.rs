//! `rebase --abort` and `--quit`: the ends of a rebase without the commits that are left.
//!
//! Cite: <https://git-scm.com/docs/git-rebase#Documentation/git-rebase.txt---abort>.

use super::commit::remove_commit_files;
use super::{autostash, changes, refs};
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use std::fs;
use std::path::Path;

/// Put the files and the branch back, and bring back the edits that were set aside.
pub(super) fn abort(dir: &Path) -> CliResult<()> {
    let mut repo = open_repo()?;
    if let Err(e) = fs::read(dir.join("head-name")) {
        autostash::warn_of_unreadable(&repo, &dir.join("head-name"), &e);
        return Err(CliError::silent(1));
    }
    let head_name = fs::read_to_string(dir.join("head-name"))?
        .trim()
        .to_string();
    let orig = resolve_rev(&repo, fs::read_to_string(dir.join("orig-head"))?.trim())?;
    let work = work_tree(&repo)?;
    let back = format!("could not move back to {}", orig.to_hex());
    changes::go_back(&repo, &work, &orig, &back)?;
    let head = repo.head_oid().ok();
    let is_branch = head_name.starts_with("refs/");
    if is_branch {
        refs::restore_branch(&mut repo, &head_name, &orig)?;
        repo.refs_mut().set_symbolic("HEAD", &head_name)?;
    } else {
        repo.refs_mut().update("HEAD", &orig, None)?;
    }
    // As in git, a detached HEAD that is there already gets no line.
    if is_branch || head != Some(orig) {
        let to = if is_branch { head_name } else { orig.to_hex() };
        let what = format!("rebase (abort): returning to {to}");
        let _ = crate::reflog::append_reflog(&repo, "HEAD", head.as_ref(), &orig, &what);
    }
    autostash::bring_back(&repo, dir)?;
    crate::cmd::merge_autostash::remove_state(dir)?;
    remove_commit_files(&repo);
    let _ = fs::remove_file(repo.git_dir().join("REBASE_HEAD"));
    Ok(())
}

/// Forget the rebase. `HEAD` and the files stay, and the edits that were set aside go into the
/// stash.
pub(super) fn quit(dir: &Path) -> CliResult<()> {
    if autostash::put_into_stash(&open_repo()?, dir)? {
        crate::cmd::merge_autostash::say_kept();
    }
    Ok(fs::remove_dir_all(dir)?)
}
