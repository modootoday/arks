//! Changes of the user that a rebase must not write over.

use crate::cmd::merge_engine::{edited, untracked_in_the_way, would_be_overwritten};
use crate::cmd::merge_reset::make_room;
use crate::cmd::status_report::{Untracked, collect};
use crate::error::{CliError, CliResult};
use crate::util::{read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;
use std::path::Path;

/// `--abort` and `--skip` give up edits to tracked files, but no untracked file
/// at a path that `target` has. A file that stands for a tracked directory is
/// such an edit; it is removed, as is an ignored one.
pub(super) fn refuse_or_make_room(
    repo: &Repository,
    work: &Path,
    target: &Oid,
    fatal: &str,
) -> CliResult<()> {
    let files = crate::cmd::switch_tree::commit_files(repo, target)?;
    let index = read_index(repo)?;
    let tracked: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let paths = files.keys().map(String::as_str);
    let new = paths.clone().filter(|p| !tracked.contains(p));
    let in_the_way = untracked_in_the_way(repo, work, new)?;
    if in_the_way.is_empty() {
        for path in paths {
            make_room(work, path)?;
        }
        return Ok(());
    }
    let text = would_be_overwritten(&in_the_way, "reset");
    Err(CliError::Exit(128, format!("{text}\nfatal: {fatal}")))
}

pub(super) const UNSTAGED: &str =
    "You must edit all merge conflicts and then\nmark them as resolved using git add";

/// Unstaged changes to tracked files (an unmerged path counts), and staged ones.
pub(super) fn local_changes(repo: &Repository) -> CliResult<(bool, bool)> {
    let d = collect(repo, Untracked::No)?;
    let mut unstaged = !d.unmerged.is_empty();
    if !unstaged && !d.unstaged.is_empty() {
        let index = read_index(repo)?;
        let work = work_tree(repo)?;
        for (path, code) in &d.unstaged {
            let entry = index.entries.iter().find(|e| &e.path == path);
            // `status` compares without the clean filter.
            if *code != 'M' || entry.is_none_or(|e| edited(repo, &work, e).unwrap_or(true)) {
                unstaged = true;
                break;
            }
        }
    }
    Ok((unstaged, !d.staged.is_empty()))
}
