//! What `git submodule deinit` would lose with the work tree of a submodule.
//!
//! Cite: https://git-scm.com/docs/git-submodule

use super::context::{Entry, Super, open_populated};
use crate::cmd::status_report::{Untracked, collect_inner};
use crate::cmd::submodule_state::IgnoreSubmodules;
use crate::error::{CliError, CliResult};
use crate::util::{find_repo_at, read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Why the directory of the submodule `e` is not to be cleared, in the words for its path:
/// the commit in the index is not the one in `HEAD`, or the directory holds something that is
/// recorded nowhere. `head` has the object of each path in `HEAD`.
pub(super) fn why_kept(
    sp: &Super,
    e: &Entry,
    head: &HashMap<String, Oid>,
) -> CliResult<Option<&'static str>> {
    let dir = sp.work.join(&e.path);
    let changed = match open_populated(sp, &e.path)? {
        Some(sub) => is_changed(&sub, &e.oid)?,
        None => dir.is_dir() && fs::read_dir(&dir)?.next().is_some(),
    };
    let staged = head.get(&e.path) != Some(&e.oid);
    Ok(match (staged, changed) {
        (true, true) => Some("staged content different from both the\nfile and the HEAD"),
        (true, false) => Some("changes staged in the index"),
        (false, true) => Some("local modifications"),
        (false, false) => None,
    })
}

/// Whether `status` has something to say in the submodule or in one below it, whatever the
/// settings leave out, or whether another commit than `recorded` is checked out.
fn is_changed(sub: &Repository, recorded: &Oid) -> CliResult<bool> {
    let state = collect_inner(
        sub,
        Untracked::Normal,
        Some(IgnoreSubmodules::All),
        0,
        false,
        crate::cmd::status_report::RenameChoice::default(),
        None,
    )?;
    let is_clean = state.staged.is_empty()
        && state.unstaged.is_empty()
        && state.unmerged.is_empty()
        && state.untracked.is_empty();
    let head = sub.head_oid()?;
    if !is_clean || head != *recorded {
        return Ok(true);
    }
    // `status` can take its answer from the index alone. A commit that cannot be read keeps
    // the files.
    crate::cmd::switch_tree::commit_files(sub, &head)?;
    let work = work_tree(sub)?;
    for e in read_index(sub)?
        .entries
        .iter()
        .filter(|e| e.mode == 0o160000)
    {
        let dir = work.join(&e.path);
        if dir.join(".git").is_dir() {
            let path = dir.display();
            return Err(CliError::fatal(format!(
                "'{path}' contains a .git directory"
            )));
        }
        if !leads_nowhere(&dir)
            && let Some(below) = find_repo_at(&dir)?
            && is_changed(&below, &e.oid)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The `.git` file in `dir` names a directory that does not exist. git takes such a submodule
/// for one that is not checked out.
fn leads_nowhere(dir: &Path) -> bool {
    let named = fs::read_to_string(dir.join(".git"));
    named.is_ok_and(|text| {
        let named = text.strip_prefix("gitdir:").map(str::trim);
        named.is_some_and(|named| !dir.join(named).exists())
    })
}
