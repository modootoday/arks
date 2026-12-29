//! What the index knows of the files that a merge does not write.

use super::WorkOp;
use crate::cmd::attr::EolConfig;
use crate::cmd::file_record::FileRecords;
use crate::cmd::marked::{is_in_place, is_marked};
use crate::cmd::merge_helpers::executable_bit_changed;
use crate::cmd::shared::read_link_git_bytes;
use crate::cmd::written_file::entry_without_times;
use arks_index::{Index, IndexEntry};
use arks_object::{ObjectKind, RawObject};
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

/// The entries of the files that were unedited before the merge, with their records. Asked for
/// before anything is written: the merge can change the attributes, by which contents compare.
pub(super) struct Records(HashMap<String, IndexEntry>);

impl Records {
    /// `files` are the records of `index`, `written` has the paths that the merge writes. The
    /// file of an entry that is not older than the index file can have an edit that shows
    /// neither in the size nor in the time, and beside the new index file it would look old
    /// enough. So its content is compared now, and with an edit the entry is left out.
    /// Cite: <https://git-scm.com/docs/racy-git>
    pub(super) fn new(
        repo: &Repository,
        work: &Path,
        index: &Index,
        files: FileRecords,
        written: &HashSet<String>,
    ) -> Self {
        let eol = EolConfig::load(repo.git_dir());
        let is_plain = |e: &&IndexEntry| {
            let has_mark = e.flags_extended.is_some_and(|marks| marks != 0);
            e.stage() == 0 && !has_mark && e.mode != 0o160_000 && !written.contains(&e.path)
        };
        let known = index.entries.iter().filter(is_plain);
        let known = known.filter_map(|entry| {
            let file = fs::symlink_metadata(work.join(&entry.path)).ok()?;
            if files.hold(entry, &file) {
                return Some(entry.clone());
            }
            // The file was copied or touched, or it is as young as the index. The content is read
            // after its times: an edit from the next second on has other ones. As in git, an
            // edit within this second can have the same.
            let is_unedited = has_content(repo, work, entry, &file, &eol);
            is_unedited.then(|| FileRecords::renew(entry.clone(), &file))
        });
        Self(known.map(|entry| (entry.path.clone(), entry)).collect())
    }

    /// Give each entry that is the same as before its record.
    pub(super) fn keep(&self, entries: &mut [IndexEntry]) {
        for entry in entries.iter_mut().filter(|e| e.stage() == 0) {
            let old = self.0.get(&entry.path);
            let Some(old) = old.filter(|old| (old.oid, old.mode) == (entry.oid, entry.mode)) else {
                continue;
            };
            *entry = IndexEntry {
                flags: entry.flags,
                flags_extended: entry.flags_extended,
                ..old.clone()
            };
        }
    }
}

/// Give the new `entries` of a `reset` that writes no file their records. One that is the same in
/// `prior` keeps its record, also when its file was edited. With `refresh`, a file that holds the
/// content of its entry gives the record. All others have none, and marked ones are passed over
/// (measured, git 2.43.0 and 2.56.1). `files` were asked for before `prior` was read.
pub(in crate::cmd) fn keep_and_refresh(
    repo: &Repository,
    work: &Path,
    prior: &[IndexEntry],
    files: FileRecords,
    refresh: bool,
    entries: &mut [IndexEntry],
) {
    let eol = EolConfig::load(repo.git_dir());
    let prior = prior.iter().filter(|e| e.stage() == 0);
    let prior: HashMap<&str, &IndexEntry> = prior.map(|e| (e.path.as_str(), e)).collect();
    let is_plain = |e: &&mut IndexEntry| {
        e.stage() == 0 && !is_marked(e) && e.flags_extended.is_none_or(|marks| marks == 0)
    };
    for entry in entries.iter_mut().filter(is_plain) {
        let old = prior.get(entry.path.as_str());
        let old = old.filter(|old| (old.oid, old.mode) == (entry.oid, entry.mode));
        let known = match old {
            Some(old) => IndexEntry {
                flags: entry.flags,
                flags_extended: entry.flags_extended,
                ..(*old).clone()
            },
            None => entry_without_times(&entry.path, entry.oid, entry.mode, 0),
        };
        *entry = match fs::symlink_metadata(work.join(&known.path)) {
            Ok(file) if known.mode != 0o160_000 && !files.hold(&known, &file) => {
                let is_unedited = || {
                    is_in_place(work, &known.path)
                        && !executable_bit_changed(repo, &known, &file)
                        && has_content(repo, work, &known, &file, &eol)
                };
                match files.fit(&known, &file) {
                    // Beside the new index file an edit of this second would look unedited.
                    true if !is_unedited() => {
                        entry_without_times(&known.path, known.oid, known.mode, 0)
                    }
                    false if refresh && is_unedited() => FileRecords::renew(known, &file),
                    _ => known,
                }
            }
            _ => known,
        };
    }
}

/// Whether the work-tree file has the content of `entry`, compared as it would be stored.
pub(in crate::cmd) fn has_content(
    repo: &Repository,
    work: &Path,
    entry: &IndexEntry,
    file: &fs::Metadata,
    eol: &EolConfig,
) -> bool {
    let path = work.join(&entry.path);
    let is_link = entry.mode == 0o120_000;
    if is_link && file.is_symlink() {
        let link = read_link_git_bytes(&path).ok();
        let blob =
            link.map(|text| RawObject::new(ObjectKind::Blob, text).oid(repo.object_format()));
        return blob.is_some_and(|oid| oid.is_ok_and(|oid| oid == entry.oid));
    }
    if is_link || !file.is_file() || FileRecords::has_other_size(entry, file) {
        return false;
    }
    fs::read(path).is_ok_and(|content| {
        eol.worktree_blob_oid(repo, work, &entry.path, Some(&entry.oid), &content)
            .is_ok_and(|oid| oid == entry.oid)
    })
}

/// The paths that `ops` writes or removes.
pub(super) fn paths_written(ops: &[WorkOp], keep: bool) -> HashSet<String> {
    let path = |op: &WorkOp| match op {
        WorkOp::Write { ours, .. } if keep && *ours => None,
        // Ours stays, also with an edit in it.
        WorkOp::Conflict {
            ours: Some(ours),
            theirs: None,
            ..
        } if keep && ours.mode != 0o160000 => None,
        WorkOp::Remove(path)
        | WorkOp::Merged { path, .. }
        | WorkOp::ConflictText { path, .. }
        | WorkOp::Conflict { path, .. }
        | WorkOp::Write { path, .. } => Some(path.clone()),
    };
    ops.iter().filter_map(path).collect()
}
