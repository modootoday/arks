//! The index of a `reset`: the paths that it takes, the entries of `-N`, and what it reports.
//!
//! Primary: <https://git-scm.com/docs/git-reset>.

use crate::cmd::file_record::FileRecords;
use crate::cmd::marked::{keep_marks, new_outside};
use crate::cmd::merge_engine::records::keep_and_refresh;
use crate::cmd::switch_tree::{commit_files, worktree_clean};
use crate::cmd::written_file::entry_without_times;
use crate::error::CliResult;
use crate::util::{read_index, write_index};
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

/// The paths of the index and of the target that the arguments of `reset` select, read from
/// the current directory. One that selects nothing is no error (git-reset(1) names none).
pub(super) fn chosen_paths(
    repo: &Repository,
    work: &Path,
    index: &Index,
    target: &HashMap<String, crate::cmd::switch_tree::TreeFile>,
    args: &[String],
) -> CliResult<HashSet<String>> {
    use crate::cmd::pathspec::{Everything, Kind};
    let spec = crate::cmd::pathspec_args::read(work, args, Everything::WorkTree)?;
    let attributes = crate::cmd::pathspec_args::attributes(repo, work, index);
    let known = index.entries.iter().map(|e| (&e.path, e.mode));
    let known = known.chain(target.iter().map(|(path, file)| (path, file.mode)));
    let selected = known.filter(|(path, mode)| {
        let kind = match mode {
            0o160000 => Kind::Submodule,
            _ => Kind::File,
        };
        spec.matches(path, kind, &attributes)
    });
    Ok(selected.map(|(path, _)| path.clone()).collect())
}

/// `reset -N`: paths dropped from the index by the reset stay as
/// intent-to-add entries (empty blob, extended flag).
pub(super) fn intent_entries(
    repo: &Repository,
    dropped: &[IndexEntry],
    target: &HashMap<String, crate::cmd::switch_tree::TreeFile>,
) -> CliResult<Vec<IndexEntry>> {
    let empty = RawObject::new(ObjectKind::Blob, Vec::new()).oid(repo.object_format())?;
    let mut out: Vec<IndexEntry> = Vec::new();
    for e in dropped.iter().filter(|e| e.stage() == 0) {
        if target.contains_key(&e.path) {
            continue;
        }
        let mut n = entry_without_times(&e.path, empty, e.mode, 0);
        n.flags |= arks_index::CE_EXTENDED;
        n.flags_extended = Some(crate::cmd::core::INTENT_TO_ADD);
        out.push(n);
    }
    Ok(out)
}

/// git-reset (mixed) report: `Unstaged changes after reset:` + `M`/`D` lines.
pub(super) fn print_unstaged(repo: &Repository, work: &Path) -> CliResult<()> {
    let records = FileRecords::load(repo)?;
    let index = read_index(repo)?;
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.git_dir());
    let mut lines = Vec::new();
    for e in index.entries.iter().filter(|e| e.stage() == 0) {
        let abs = work.join(&e.path);
        if e.flags_extended
            .is_some_and(|f| f & crate::cmd::core::INTENT_TO_ADD != 0)
        {
            lines.push(format!("A\t{}", e.path));
            continue;
        }
        if fs::symlink_metadata(&abs).is_err() {
            lines.push(format!("D\t{}", e.path));
        } else if !worktree_clean(repo, work, &eol_cfg, records, &e.path, Some(e))? {
            lines.push(format!("M\t{}", e.path));
        }
    }
    if !lines.is_empty() {
        println!("Unstaged changes after reset:");
        for l in lines {
            println!("{l}");
        }
    }
    Ok(())
}

/// After `reset --keep` from `old` to `to` has written its files: the index is that of `to`, also
/// where something else was staged. An entry that was the same already keeps its record and its
/// marks (git-reset(1), "DISCUSSION"; measured, git 2.43.0 and 2.56.1).
pub(super) fn take_index_of(
    repo: &Repository,
    work: &Path,
    old: Option<&Oid>,
    to: &Oid,
) -> CliResult<()> {
    let files = FileRecords::load(repo)?;
    let index = read_index(repo)?;
    let target = commit_files(repo, to)?;
    let known = index.entries.iter().filter(|e| e.stage() == 0);
    let known: HashMap<&str, &IndexEntry> = known.map(|e| (e.path.as_str(), e)).collect();
    let is_same = |path: &str, file: &crate::cmd::switch_tree::TreeFile| {
        let entry = known.get(path);
        entry.is_some_and(|e| (e.oid, e.mode) == (file.oid, file.mode))
    };
    if index.entries.len() == target.len() && target.iter().all(|(path, file)| is_same(path, file))
    {
        return Ok(());
    }
    // A new path of the commit that is outside of the sparse patterns gets the skip-worktree bit.
    // One that only was not in the index gets none.
    let before = match old {
        Some(old) => commit_files(repo, old)?,
        None => HashMap::new(),
    };
    let mut new = target.clone();
    new.retain(|path, file| !known.contains_key(path.as_str()) && before.get(path) != Some(file));
    let mut left = new_outside(repo, work, std::iter::empty(), &new)?;
    let entry = |(path, file): (&String, &crate::cmd::switch_tree::TreeFile)| {
        let entry = left.remove(path);
        entry.unwrap_or_else(|| entry_without_times(path, file.oid, file.mode, 0))
    };
    let mut entries: Vec<IndexEntry> = target.iter().map(entry).collect();
    keep_marks(&index.entries, &mut entries);
    keep_and_refresh(repo, work, &index.entries, files, false, &mut entries);
    sort_entries(&mut entries);
    let index = Index {
        version: index.version,
        entries,
        extensions: Vec::new(),
    };
    write_index(repo, &index)
}
