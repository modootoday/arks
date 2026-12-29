//! Which paths `checkout [<tree-ish>] -- <pathspec>...` and `restore` take.
//!
//! Primary: <https://git-scm.com/docs/git-checkout> and <https://git-scm.com/docs/git-restore>
//! (`<pathspec>`).

use super::pathspec::{Everything, Kind};
use super::pathspec_args;
use crate::error::{CliError, CliResult};
use crate::util::{read_index, work_tree};
use arks_index::{CE_INTENT_TO_ADD, Index, IndexEntry};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// What `checkout` and `restore` take.
pub(super) struct Selected {
    pub paths: Vec<String>,
    /// Files of the source tree that go into the index only.
    pub index_only: HashSet<String>,
    /// Those of `paths` that get nothing from the source tree.
    pub not_given: Vec<String>,
}

/// The paths of `known` (with their modes) and of the source `tree` that the arguments select.
/// Each argument has to select one; the message names all that do not.
///
/// From the tree each argument takes every match, and a file that an exclusion takes out counts
/// for none. Among the rest an argument selects as described at [`super::pathspec`]. So of the
/// files `A` and `a`, `checkout HEAD -- ':(icase)a'` writes `A` and records both, and
/// `checkout HEAD -- f ':!f'` is refused (measured, git 2.43.0 and 2.56.1).
pub(super) fn selected<'a>(
    repo: &Repository,
    work: &Path,
    index: &Index,
    mut known: BTreeMap<&'a str, u32>,
    tree: Option<&'a HashMap<String, (Oid, u32)>>,
    left_alone: &HashSet<String>,
    args: &[&String],
) -> CliResult<Selected> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let spec = pathspec_args::read(work, &args, Everything::WorkTree)?;
    let attributes = pathspec_args::attributes(repo, work, index);
    let from_tree: BTreeMap<&str, u32> = tree
        .into_iter()
        .flatten()
        .map(|(path, file)| (path.as_str(), file.1))
        .filter(|(path, mode)| spec.matches(path, kind(*mode), &attributes))
        .collect();
    known.extend(&from_tree);
    known.retain(|path, _| !left_alone.contains(*path));
    // An entry gives way to a file of the tree that stands above or below it. No argument finds
    // it then: one that names the entry goes on to the files that take its place.
    let above = |path: &str| -> Vec<String> {
        let ends = path.match_indices('/').map(|(end, _)| end);
        ends.map(|end| path[..end].to_string()).collect()
    };
    let parents: HashSet<String> = from_tree.keys().flat_map(|path| above(path)).collect();
    let gives_way = |path: &str| {
        parents.contains(path) || above(path).iter().any(|dir| from_tree.contains_key(&**dir))
    };
    let (mut replaced, known): (BTreeMap<&str, u32>, BTreeMap<&str, u32>) =
        known.into_iter().partition(|(path, _)| gives_way(path));
    // With `--overlay` too, where the entries are not known: the file is in the way.
    let entries = index.entries.iter().map(|e| (e.path.as_str(), e.mode));
    replaced.extend(entries.filter(|(path, _)| gives_way(path) && !left_alone.contains(*path)));
    let mut selection = spec.selection();
    let mut paths: Vec<String> = known
        .into_iter()
        .filter(|(path, mode)| selection.take(path, kind(*mode), &attributes))
        .map(|(path, _)| path.to_string())
        .collect();
    let missing: Vec<String> = selection
        .outcomes()
        .filter(|(_, found)| found.is_none())
        .map(|(arg, _)| format!("error: pathspec '{arg}' did not match any file(s) known to git"))
        .collect();
    if !missing.is_empty() {
        return Err(CliError::Exit(1, missing.join("\n")));
    }
    let chosen: HashSet<&str> = paths.iter().map(String::as_str).collect();
    let index_only = from_tree
        .keys()
        .filter(|path| !chosen.contains(*path) && !left_alone.contains(**path))
        .map(|path| path.to_string())
        .collect();
    // A file that gives way goes only when the one that takes its place is written.
    let written: HashSet<String> = paths.iter().flat_map(|path| above(path)).collect();
    let goes = |path: &str| {
        written.contains(path) || above(path).iter().any(|dir| chosen.contains(&**dir))
    };
    let replaced = replaced.into_keys().filter(|path| goes(path));
    let replaced: Vec<String> = replaced.map(str::to_string).collect();
    // With `:(icase)` an exclusion takes one file out of the index, and out of the tree all that
    // match. The others are selected, and the tree has nothing for them.
    let not_given = chosen.iter().filter(|path| !from_tree.contains_key(*path));
    let not_given = not_given
        .filter(|_| tree.is_some())
        .map(|path| path.to_string())
        .collect();
    paths.extend(replaced);
    paths.sort();
    Ok(Selected {
        paths,
        index_only,
        not_given,
    })
}

/// The files marked with `--skip-worktree` that no path argument selects: all of them when the
/// source is the index, else those that `tree` has not, or has as the index has them.
/// `--ignore-skip-worktree-bits` is the option to select them too.
pub(super) fn left_alone(
    index: &Index,
    tree: Option<&HashMap<String, (Oid, u32)>>,
) -> HashSet<String> {
    let marked = index.entries.iter().filter(|e| e.is_skip_worktree());
    marked
        .filter(|e| {
            let there = tree.and_then(|tree| tree.get(&e.path));
            there.is_none_or(|there| *there == (e.oid, e.mode))
        })
        .map(|e| e.path.clone())
        .collect()
}

/// Put `entry` in the place of all versions of its path. A file and a directory of one name
/// cannot both be in the index, so the entries below the path and those of its directories go
/// (measured, git 2.43.0 and 2.56.1).
pub(super) fn put_entry(index: &mut Index, entry: IndexEntry) {
    let path = entry.path.as_str();
    let is_below = |path: &str, dir: &str| {
        path.strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    index
        .entries
        .retain(|e| e.path != path && !is_below(&e.path, path) && !is_below(path, &e.path));
    index.entries.push(entry);
}

/// Whether the index has this version of the path already. Such an entry stays, with its marks.
pub(super) fn has_entry(index: &Index, path: &str, oid: &Oid, mode: u32) -> bool {
    let announced = |flags: Option<u16>| flags.is_some_and(|f| f & CE_INTENT_TO_ADD != 0);
    index.entries.iter().any(|e| {
        e.path == path
            && e.stage() == 0
            && (e.oid, e.mode) == (*oid, mode)
            && !announced(e.flags_extended)
    })
}

/// Whether the argument selects a path of the index. `checkout <name>` asks this before it
/// looks for a remote branch with that name.
pub(super) fn names_tracked(repo: &Repository, arg: &str) -> CliResult<bool> {
    let (work, index) = (work_tree(repo)?, read_index(repo)?);
    let spec = pathspec_args::read(&work, &[arg.to_string()], Everything::WorkTree)?;
    let attributes = pathspec_args::attributes(repo, &work, &index);
    let mut selection = spec.selection();
    let mut entries = index.entries.iter();
    Ok(entries.any(|e| selection.take(&e.path, kind(e.mode), &attributes)))
}

pub(super) fn kind(mode: u32) -> Kind {
    if mode == 0o160000 {
        Kind::Submodule
    } else {
        Kind::File
    }
}
