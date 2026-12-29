//! `merge` on a branch without a commit: the branch starts at the commit that is named.
//!
//! Cite: <https://git-scm.com/docs/git-merge>, and the two tree merge of
//! <https://git-scm.com/docs/git-read-tree> for the files that are there already.

use crate::cmd::ignore::Ignore;
use crate::cmd::in_the_way::edited_below;
use crate::cmd::merge_engine::{in_the_place_of, untracked_in_the_way};
use crate::cmd::merge_tree::commit_to_merge;
use crate::error::{CliError, CliResult};
use crate::util::{read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// What the index holds, by path.
type Staged = BTreeMap<String, (Oid, u32)>;

pub(super) fn start_at(
    repo: &Repository,
    names: &[String],
    squash: bool,
    no_ff: bool,
    verify_signatures: bool,
) -> CliResult<()> {
    if squash {
        return Err(CliError::fatal(
            "Squash commit into empty head not supported yet",
        ));
    }
    if no_ff {
        return Err(CliError::fatal(
            "Non-fast-forward commit does not make sense into an empty head",
        ));
    }
    let mut heads = Vec::new();
    for name in names {
        heads.push((name.clone(), commit_to_merge(repo, name, "merge")?));
    }
    let heads = super::merge_many::without_contained(repo, &heads)?;
    let [(_, theirs)] = heads.as_slice() else {
        return Err(CliError::fatal(
            "Can merge only exactly one commit into empty head",
        ));
    };
    if verify_signatures {
        super::merge::refuse_unsigned(repo, theirs)?;
    }
    let _lock = crate::index_lock::keep(repo)?;
    refuse_what_is_there(repo, &work_tree(repo)?, theirs)?;
    // Only here git puts a file in the place of the start directory.
    super::start_directory::give_up();
    super::pull::start_at(repo, theirs)
}

/// Refuse when a file of the user is where one of `theirs` has to be. Ignored files give way, and
/// staged ones below a path that becomes a file, when they are as they were staged. Nothing is
/// taken away here.
fn refuse_what_is_there(repo: &Repository, work: &Path, theirs: &Oid) -> CliResult<()> {
    let fail = |text: String| {
        Err(CliError::Exit(
            128,
            format!("{text}\nfatal: read-tree failed"),
        ))
    };
    let files = super::switch_tree::commit_files(repo, theirs)?;
    let mut paths: Vec<&str> = files.keys().map(String::as_str).collect();
    paths.sort_unstable();
    let index = read_index(repo)?;
    let staged: Staged = index
        .entries
        .iter()
        .map(|e| (e.path.clone(), (e.oid, e.mode)))
        .collect();
    let untracked = untracked_in_the_way(repo, work, paths.iter().copied())?;
    let mut rules = Ignore::new(work);
    let edited = edited_below(repo, work, &index, &paths, |_| false)?;
    for path in paths.iter().copied() {
        let new = &files[path];
        if let Some(entry) = staged.get(path) {
            if *entry != (new.oid, new.mode) {
                return fail(format!(
                    "error: Entry '{path}' would be overwritten by merge. Cannot merge."
                ));
            }
            continue;
        }
        if let Some(place) = in_the_place_of(work, path) {
            if untracked.contains(place) || staged.contains_key(place) {
                return fail(format!(
                    "error: Untracked working tree file '{place}' would be overwritten by merge."
                ));
            }
            continue;
        }
        let is_dir = fs::symlink_metadata(work.join(path)).is_ok_and(|m| m.is_dir());
        if is_dir && new.mode != 0o160000 {
            let below = |file: &&String| Path::new(file).starts_with(path);
            if let Some(file) = edited.iter().find(below) {
                return fail(format!("error: Entry '{file}' not uptodate. Cannot merge."));
            }
            if !gives_way(work, path, &staged, &mut rules) {
                return fail(format!(
                    "error: Updating '{path}' would lose untracked files in it"
                ));
            }
        }
    }
    Ok(())
}

/// Is every file below the directory `dir` staged or ignored?
fn gives_way(work: &Path, dir: &str, staged: &Staged, rules: &mut Ignore) -> bool {
    fs::read_dir(work.join(dir)).is_ok_and(|mut entries| {
        entries.all(|entry| {
            entry.is_ok_and(|entry| {
                let path = format!("{dir}/{}", entry.file_name().to_string_lossy());
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                staged.contains_key(&path)
                    || rules
                        .matching_with_parents(&path, is_dir)
                        .is_some_and(|m| m.excluded)
                    || is_dir && gives_way(work, &path, staged, rules)
            })
        })
    })
}
