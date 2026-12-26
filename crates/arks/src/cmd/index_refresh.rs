//! Writing newer stat data of unchanged files back into the index, so that the next command need
//! not read them again. Nobody asked for it: a held lock, a repository that cannot be written or
//! an index that another command has replaced ends it without a word. A command that has the lock
//! itself does it with [`renew_index`].
//!
//! Cite: <https://git-scm.com/docs/git-status> (BACKGROUND REFRESH),
//! <https://git-scm.com/docs/git-config> (`diff.autoRefreshIndex`).

use crate::cmd::attr::EolConfig;
use crate::cmd::file_record::FileRecords;
use crate::cmd::shared::file_times;
use crate::cmd::switch_tree::worktree_clean;
use crate::util::{read_index as read_index_raw, work_tree, write_index_back};
use arks_index::{Index, IndexEntry, IndexStamp};
use arks_repo::Repository;
use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// An edit in this many seconds after the time of a file may not show in its stat data, and the
/// clock may have been set back in between.
const YOUNG_SECONDS: u64 = 10;

/// Entries that turned out unchanged when their file was read.
#[derive(Debug)]
pub(crate) struct IndexRefresh {
    /// The index file they come from; `None` if nothing is to be written.
    read_from: Option<IndexStamp>,
    verified: Mutex<HashMap<String, IndexEntry>>,
}

impl IndexRefresh {
    /// Create it before the index is read. The agent profile writes nothing that was not asked
    /// for.
    pub(crate) fn new(repo: &Repository, wanted: bool) -> Self {
        let is_agent = std::env::var("ARKS_PROFILE").is_ok_and(|v| v.eq_ignore_ascii_case("agent"));
        Self {
            read_from: (wanted && !is_agent)
                .then(|| IndexStamp::of(&repo.index_path()))
                .flatten(),
            verified: Mutex::new(HashMap::new()),
        }
    }

    /// For `diff`, unless `diff.autoRefreshIndex` is off.
    pub(crate) fn for_diff(repo: &Repository) -> Arc<Self> {
        let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
        let wanted = config.get_bool("diff.autoRefreshIndex").unwrap_or(true);
        Arc::new(Self::new(repo, wanted))
    }

    /// The file of `e` has its content and mode. `meta` was taken before it was read.
    pub(crate) fn note(&self, e: &IndexEntry, meta: &Metadata) {
        let has_no_content = e
            .flags_extended
            .is_some_and(|f| f & crate::cmd::core::INTENT_TO_ADD != 0);
        // Other line ends are an edit too, and a new record would hide them.
        let is_edited = FileRecords::has_other_size(e, meta);
        if self.read_from.is_none() || has_no_content || is_edited || is_young(meta) {
            return;
        }
        let fresh = FileRecords::renew(e.clone(), meta);
        let mut verified = self.verified.lock().unwrap_or_else(PoisonError::into_inner);
        verified.insert(e.path.clone(), fresh);
    }

    pub(crate) fn write(&self, repo: &Repository) {
        let verified = self.verified.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(read_from) = self.read_from.as_ref().filter(|_| !verified.is_empty()) else {
            return;
        };
        let Ok(mut index) = read_index_raw(repo) else {
            return;
        };
        for e in index.entries.iter_mut().filter(|e| e.stage() == 0) {
            let same = |fresh: &&IndexEntry| (fresh.oid, fresh.mode) == (e.oid, e.mode);
            if let Some(fresh) = verified.get(&e.path).filter(same) {
                *e = fresh.clone();
            }
        }
        write_index_back(repo, &index, read_from);
    }
}

/// Look at all files of the index, and write it when a record is not the one of its file. Under
/// the lock of the command, or with one of its own. Gives the index as it is then, so that the
/// command need not read it again; `None` when there is none or it cannot be read.
pub(crate) fn renew_index(repo: &Repository) -> Option<Index> {
    let read_from = IndexStamp::of(&repo.index_path())?;
    let files = FileRecords::load(repo).ok()?;
    // What is wrong with the index is said by the command.
    let mut index = read_index_raw(repo).ok()?;
    if renew(repo, files, &mut index.entries) {
        write_index_back(repo, &index, &read_from);
    }
    Some(index)
}

/// Give the entries of unchanged files the records of these files, and say whether one had
/// another. `files` is of the index that the entries come from.
fn renew(repo: &Repository, files: FileRecords, entries: &mut [IndexEntry]) -> bool {
    let Ok(work) = work_tree(repo) else {
        return false;
    };
    let eol_cfg = EolConfig::load(repo.git_dir());
    // A short name is found faster than one from the root.
    let top = match crate::util::cwd() {
        Ok(here) if here == work => Path::new(""),
        _ => work.as_path(),
    };
    let renew_part = |part: &mut [IndexEntry]| {
        let mut any = false;
        for e in part {
            if let Some(fresh) = renewed(repo, (&work, top), &eol_cfg, files, e) {
                *e = fresh;
                any = true;
            }
        }
        any
    };
    if entries.len() < 256 {
        return renew_part(entries);
    }
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8));
    let len = entries.len().div_ceil(workers);
    std::thread::scope(|s| {
        let parts = entries.chunks_mut(len);
        let parts: Vec<_> = parts.map(|part| s.spawn(|| renew_part(part))).collect();
        let done = parts.into_iter().map(|p| p.join().expect("index worker"));
        done.fold(false, |any, one| any | one)
    })
}

/// `e` with the record of its file, when the file is unchanged and `e` has another one. `top` is
/// `work` too, seen from the current directory.
fn renewed(
    repo: &Repository,
    (work, top): (&Path, &Path),
    eol_cfg: &EolConfig,
    files: FileRecords,
    e: &IndexEntry,
) -> Option<IndexEntry> {
    let has_mark = e.is_assume_unchanged() || e.flags_extended.is_some_and(|marks| marks != 0);
    let is_blob = matches!(e.mode, 0o100_644 | 0o100_755 | 0o120_000);
    if e.stage() != 0 || has_mark || !is_blob {
        return None;
    }
    // Before the file is read: an edit after that has a later time.
    let meta = fs::symlink_metadata(top.join(&e.path)).ok()?;
    if FileRecords::has_other_size(e, &meta) || files.fit(e, &meta) || is_young(&meta) {
        return None;
    }
    let is_same = worktree_clean(repo, work, eol_cfg, files, &e.path, Some(e)).unwrap_or(false);
    is_same.then(|| FileRecords::renew(e.clone(), &meta))
}

/// Whether the file could be edited again without a trace. It keeps its old record then, and the
/// next command reads it once more.
fn is_young(meta: &Metadata) -> bool {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |d| d.as_secs());
    let (_, _, written, _) = file_times(meta);
    (now..=now + YOUNG_SECONDS).contains(&u64::from(written))
}
