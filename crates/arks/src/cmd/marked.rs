//! Files that Git does not look at: entries with the skip-worktree or the assume-unchanged bit.
//!
//! Primary: <https://git-scm.com/docs/git-update-index> ("Using assume-unchanged bit",
//! "Skip-worktree bit") and <https://git-scm.com/docs/git-config> (`core.sparseCheckout`,
//! `sparse.expectFilesOutsideOfPatterns`). What `reset --hard` refuses is measured with git
//! 2.43.0 and 2.56.1.

use crate::cmd::diffcore::sources::is_as_recorded;
use crate::cmd::file_record::FileRecords;
use crate::cmd::merge_reset::never_statted;
use crate::cmd::sparse_rules::{SparseRules, is_directory};
use crate::cmd::switch_tree::TreeFile;
use crate::error::{CliError, CliResult};
use crate::util::{read_index, write_index};
use arks_index::{CE_VALID, IndexEntry};
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::path::Path;

/// Whether the file of `e` is not looked at.
pub(crate) fn is_marked(e: &IndexEntry) -> bool {
    e.is_skip_worktree() || e.is_assume_unchanged()
}

/// Give the entries that a merge makes the marks that the entries `before` have: both marks when
/// the merge does not change the file, else skip-worktree outside of a sparse checkout, where the
/// patterns decide. Returns the version of an index with these entries.
pub(crate) fn keep(repo: &Repository, before: Vec<IndexEntry>, entries: &mut [IndexEntry]) -> u32 {
    let marked = before
        .into_iter()
        .filter(|e| e.stage() == 0 && is_marked(e));
    let mut marked: HashMap<String, IndexEntry> = marked.map(|e| (e.path.clone(), e)).collect();
    if marked.is_empty() {
        return 2;
    }
    let sparse = crate::cmd::sparse_checkout::is_sparse(repo);
    for e in entries.iter_mut().filter(|e| e.stage() == 0) {
        match marked.remove(&e.path) {
            Some(old) if (old.oid, old.mode) == (e.oid, e.mode) => *e = old,
            Some(old) if old.is_skip_worktree() && !sparse => {
                crate::cmd::sparse_checkout::set_skip_worktree(e, true);
            }
            _ => {}
        }
    }
    let is_extended = entries.iter().any(|e| e.flags_extended.is_some());
    if is_extended { 3 } else { 2 }
}

/// In a sparse checkout a file that is there, although its entry has the skip-worktree bit, is
/// a file like any other: the bit is taken away, unless `sparse.expectFilesOutsideOfPatterns`
/// is set.
pub(crate) fn look_at_present_files(repo: &Repository, work: &Path, entries: &mut [IndexEntry]) {
    if !are_present_files_looked_at(repo) {
        return;
    }
    for e in entries.iter_mut().filter(|e| e.is_skip_worktree()) {
        if own_file(work, &e.path).is_some_and(|file| file.in_place && !file.meta.is_dir()) {
            crate::cmd::sparse_checkout::set_skip_worktree(e, false);
        }
    }
}

/// Whether the commands that compare the work tree pass `e` over: the file counts as it is in the
/// index, also when it is gone. `present` is what [`are_present_files_looked_at`] says.
pub(crate) fn is_passed_over(e: &IndexEntry, present: bool) -> bool {
    e.is_assume_unchanged() || e.is_skip_worktree() && !present
}

/// The entries that `commit <path>` does not take, whatever is staged for them: those with the
/// skip-worktree bit, unless the file is there and [`are_present_files_looked_at`].
pub(crate) fn not_taken<'a>(
    repo: &Repository,
    work: &Path,
    entries: &'a [IndexEntry],
) -> HashSet<&'a str> {
    let present = are_present_files_looked_at(repo);
    let is_there = |e: &IndexEntry| present && work.join(&e.path).symlink_metadata().is_ok();
    let marked = entries.iter().filter(|e| e.is_skip_worktree());
    let marked = marked.filter(|e| !is_there(e));
    marked.map(|e| e.path.as_str()).collect()
}

/// Whether a file that is there counts although its entry has the skip-worktree bit.
pub(crate) fn are_present_files_looked_at(repo: &Repository) -> bool {
    let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
    crate::cmd::sparse_checkout::is_sparse(repo)
        && config.get_bool("sparse.expectFilesOutsideOfPatterns") != Some(true)
}

/// The file of an entry.
struct OwnFile {
    meta: Metadata,
    /// Every directory above it is a directory of this work tree.
    in_place: bool,
}

fn own_file(work: &Path, path: &str) -> Option<OwnFile> {
    let meta = work.join(path).symlink_metadata().ok()?;
    let mut above = path.match_indices('/').map(|(end, _)| &path[..end]);
    let in_place = above.all(|dir| work.join(dir).symlink_metadata().is_ok_and(|m| m.is_dir()));
    Some(OwnFile { meta, in_place })
}

/// Whether a file is there, and every directory above it is a directory of this work tree.
pub(crate) fn is_in_place(work: &Path, path: &str) -> bool {
    own_file(work, path).is_some_and(|file| file.in_place)
}

/// `reset` without a work tree part: an entry of the new index keeps its skip-worktree bit, and
/// its assume-unchanged bit when nothing else of it changes (measured, git 2.43.0 and 2.56.1).
pub(crate) fn keep_marks(prior: &[IndexEntry], entries: &mut [IndexEntry]) {
    let marked = prior.iter().filter(|e| e.stage() == 0 && is_marked(e));
    let marked: HashMap<&str, &IndexEntry> = marked.map(|e| (e.path.as_str(), e)).collect();
    for e in entries.iter_mut().filter(|e| e.stage() == 0) {
        let Some(old) = marked.get(e.path.as_str()) else {
            continue;
        };
        if (old.oid, old.mode) == (e.oid, e.mode) {
            *e = (*old).clone();
        } else if old.is_skip_worktree() {
            crate::cmd::sparse_checkout::set_skip_worktree(e, true);
        }
    }
}

/// The entries of `HEAD` that the patterns of a sparse checkout leave out and that have no file:
/// what an index that has to be made anew starts with.
pub(crate) fn left_out(repo: &Repository) -> CliResult<Vec<IndexEntry>> {
    let mut out = Vec::new();
    let (Some(rules), Ok(head), Ok(work)) = (
        SparseRules::of(repo),
        repo.head_oid(),
        crate::util::work_tree(repo),
    ) else {
        return Ok(out);
    };
    for (path, f) in crate::cmd::switch_tree::commit_files(repo, &head)? {
        let is_missing = || work.join(&path).symlink_metadata().is_err();
        if f.mode != 0o160000 && !rules.includes(&path) && is_missing() {
            let mut e = crate::cmd::working_tree::index_entry_for(repo, &path, f.oid, f.mode)?;
            crate::cmd::sparse_checkout::set_skip_worktree(&mut e, true);
            out.push(e);
        }
    }
    arks_index::sort_entries(&mut out);
    Ok(out)
}

/// What is at the path of an entry.
pub(crate) enum Presence {
    Present,
    Absent,
    /// Not in the directories of this work tree.
    OutOfPlace,
    /// It cannot be looked at.
    Unknown,
}

pub(crate) fn presence(work: &Path, path: &str) -> Presence {
    match own_file(work, path) {
        Some(file) if file.in_place => Presence::Present,
        Some(_) => Presence::OutOfPlace,
        None if is_absent(work.join(path).symlink_metadata()) => Presence::Absent,
        None => Presence::Unknown,
    }
}

/// Whether there is no file, and not only no answer.
pub(crate) fn is_absent(found: std::io::Result<Metadata>) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    found.is_err_and(|e| matches!(e.kind(), NotFound | NotADirectory))
}

/// No entry is made of a file that is not in the place its path names. Nothing is stored yet.
/// A marked entry counts when it `is_staged`.
pub(crate) fn refuse_out_of_place<'a>(
    repo: &Repository,
    work: &Path,
    entries: impl Iterator<Item = &'a IndexEntry>,
    is_staged: impl Fn(&IndexEntry) -> bool,
) -> CliResult<()> {
    let mut seen: HashMap<&str, bool> = HashMap::new();
    let present = are_present_files_looked_at(repo);
    let counts = |e: &&IndexEntry| !is_marked(e) || is_staged(e) || e.is_skip_worktree() && present;
    for e in entries.filter(counts) {
        let mut above = e.path.match_indices('/').map(|(end, _)| &e.path[..end]);
        let is_out = above.any(|dir| {
            *seen.entry(dir).or_insert_with(|| {
                let there = work.join(dir).symlink_metadata();
                there.is_ok_and(|m| m.is_symlink())
            })
        });
        if is_out && (!e.is_skip_worktree() || own_file(work, &e.path).is_some()) {
            let path = &e.path;
            return Err(CliError::Exit(
                128,
                format!(
                    "error: '{path}' is beyond a symbolic link\nfatal: Unable to process path {path}"
                ),
            ));
        }
    }
    Ok(())
}

/// Whether `reset` and `stash push -- <path>` find the file of a marked entry changed. What the
/// index records of the file decides, so one that was only touched counts as changed; one that is
/// gone does not. One outside of the sparse patterns that the index has no record of was not
/// written by a command: it counts as changed as well when it has the assume-unchanged bit.
/// The content is read when the time cannot tell
/// ([racy-git](https://git-scm.com/docs/racy-git)).
pub(crate) fn is_touched(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    records: FileRecords,
) -> bool {
    let Some(file) = own_file(work, &e.path) else {
        return false;
    };
    let mut plain = e.clone();
    plain.flags &= !CE_VALID;
    crate::cmd::sparse_checkout::set_skip_worktree(&mut plain, false);
    let same =
        file.in_place && is_as_recorded(repo, work, &plain, &file.meta, records).unwrap_or(false);
    let is_unknown = e.is_assume_unchanged() && never_statted(e);
    !same || is_unknown && !names_outside(repo, work, std::iter::once(e.path.as_str())).is_empty()
}

/// Whether a file with the assume-unchanged bit is in the way of a command that writes or removes
/// it: also when only its time is not the recorded one (measured, git 2.43.0 and 2.56.1).
pub(crate) fn is_assumed_and_touched(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    records: FileRecords,
) -> bool {
    e.is_assume_unchanged() && e.mode != 0o160000 && is_touched(repo, work, e, records)
}

/// The files and submodules of `target` outside the sparse patterns that the index does not
/// have. Git enters them with the skip-worktree bit and leaves alone what stands there, which
/// is not tracked (measured, git 2.43.0 and 2.56.1).
pub(crate) fn new_outside<'a>(
    repo: &Repository,
    work: &Path,
    prior: impl Iterator<Item = &'a str>,
    target: &HashMap<String, TreeFile>,
) -> CliResult<HashMap<String, IndexEntry>> {
    let known: HashSet<&str> = prior.collect();
    outside(repo, work, target, |path| !known.contains(path))
}

/// The same for a hard reset, which also leaves a directory in the place of a file that the
/// index has, and what stands in the place of a submodule.
pub(crate) fn left_outside(
    repo: &Repository,
    work: &Path,
    prior: &[IndexEntry],
    target: &HashMap<String, TreeFile>,
) -> CliResult<HashMap<String, IndexEntry>> {
    let known = prior.iter().map(|e| {
        (
            e.path.as_str(),
            e.is_assume_unchanged() && e.mode != 0o160000,
        )
    });
    let known: HashMap<&str, bool> = known.collect();
    outside(repo, work, target, |path| match known.get(path) {
        None => true,
        Some(is_assumed) => {
            !is_assumed && (target[path].mode == 0o160000 || is_directory(work, path))
        }
    })
}

fn outside(
    repo: &Repository,
    work: &Path,
    target: &HashMap<String, TreeFile>,
    is_left: impl Fn(&str) -> bool,
) -> CliResult<HashMap<String, IndexEntry>> {
    let mut found = HashMap::new();
    let left = target.iter().filter(|(path, _)| is_left(path));
    for path in names_outside(repo, work, left.map(|(path, _)| path.as_str())) {
        let f = &target[path];
        let mut e = crate::cmd::working_tree::index_entry_for(repo, path, f.oid, f.mode)?;
        crate::cmd::sparse_checkout::set_skip_worktree(&mut e, true);
        found.insert(path.to_owned(), e);
    }
    Ok(found)
}

/// Those of `paths` that the sparse patterns leave out; none without a sparse checkout.
pub(crate) fn names_outside<'a>(
    repo: &Repository,
    work: &Path,
    paths: impl Iterator<Item = &'a str>,
) -> HashSet<&'a str> {
    match SparseRules::of(repo) {
        Some(rules) => paths.filter(|p| !rules.includes_at(work, p)).collect(),
        None => HashSet::new(),
    }
}

/// How a command words its refusal.
#[derive(Clone, Copy)]
pub(crate) enum Refusal<'a> {
    /// It names the first file.
    First,
    /// The same, and `reset` adds the revision.
    Reset(&'a str),
    /// It lists the files and ends with this line.
    All(&'a str),
    /// The autostash of another command, which lists them too. Unlike `reset --hard` it leaves
    /// the file of an assume-unchanged entry that stays the same (measured, git 2.43.0 and
    /// 2.56.1).
    Autostash,
    /// `pull --rebase` goes to upstream, which git does with this command. It leaves what the
    /// autostash leaves.
    Pull(&'static str),
}

impl Refusal<'_> {
    fn of(self, touched: &[&str]) -> CliResult<()> {
        let Some(first) = touched.first() else {
            return Ok(());
        };
        let first = format!("error: Entry '{first}' not uptodate. Cannot merge.");
        let list = |last| {
            format!(
                "error: Your local changes to the following files would be overwritten by reset:\n\t{}\n\
                 Please commit your changes or stash them before you reset.\nAborting\nfatal: {last}",
                touched.join("\n\t")
            )
        };
        let text = match self {
            Self::Pull(command) => {
                let before = match command {
                    "merge" => "merge",
                    _ => "switch branches",
                };
                let text = format!(
                    "error: Your local changes to the following files would be overwritten by {command}:\n\t{}\n\
                     Please commit your changes or stash them before you {before}.\nAborting",
                    touched.join("\n\t")
                );
                return Err(CliError::Exit(1, text));
            }
            Self::First => first,
            Self::Reset(rev) => {
                format!("{first}\nfatal: Could not reset index file to revision '{rev}'.")
            }
            Self::All(last) => list(last),
            Self::Autostash => list("could not reset --hard"),
        };
        Err(CliError::Exit(128, text))
    }
}

/// The marked entries under `reset --hard`. Git leaves the file of such an entry to the user
/// (#1013, #1553).
pub(crate) struct Marks {
    /// The new entries outside a sparse checkout ([`left_outside`]), and of the marked entries
    /// that the target has as well those with the skip-worktree bit, those whose file is
    /// as recorded, and for the autostash all: neither the entry nor the file is touched, whatever
    /// stands in its place.
    pub leave: HashMap<String, IndexEntry>,
    /// Entries that get their bit back: whether that is skip-worktree or assume-unchanged.
    bits: HashMap<String, bool>,
}

impl Marks {
    /// Refused when an entry changes and its file was changed too. `records` were asked for
    /// before `prior` was read, or under the lock.
    pub(crate) fn before_reset(
        repo: &Repository,
        work: &Path,
        prior: &[IndexEntry],
        target: &HashMap<String, TreeFile>,
        records: FileRecords,
        refusal: Refusal,
    ) -> CliResult<Self> {
        let mut marks = Self {
            leave: left_outside(repo, work, prior, target)?,
            bits: HashMap::new(),
        };
        let mut touched = Vec::new();
        // A sparse checkout puts the bits of the changed entries back itself.
        let sparse = crate::cmd::sparse_checkout::is_sparse(repo);
        for e in prior.iter().filter(|e| e.stage() == 0 && is_marked(e)) {
            let to = target.get(&e.path);
            let same = to.is_some_and(|f| f.oid == e.oid && f.mode == e.mode);
            let is_touched = is_touched(repo, work, e, records);
            // What stands in the place of a submodule is no change of it.
            let is_file = e.mode != 0o160000;
            if !same && is_touched && is_file && !marks.leave.contains_key(&e.path) {
                touched.push(e.path.as_str());
            }
            // A file that is as the index records it is not written again.
            let is_recorded = !is_touched && own_file(work, &e.path).is_some();
            let is_left = matches!(refusal, Refusal::Autostash | Refusal::Pull(_));
            let stays = e.is_skip_worktree() || is_left || is_recorded;
            match (same, stays) {
                (true, true) => drop(marks.leave.insert(e.path.clone(), e.clone())),
                (true, false) => drop(marks.bits.insert(e.path.clone(), false)),
                (false, _) if e.is_skip_worktree() && !sparse => {
                    marks.bits.insert(e.path.clone(), true);
                }
                _ => {}
            }
        }
        refusal.of(&touched)?;
        Ok(marks)
    }

    /// Give the entries of the new index the bits back.
    pub(crate) fn put_back(&self, repo: &Repository) -> CliResult<()> {
        if self.bits.is_empty() {
            return Ok(());
        }
        let mut index = read_index(repo)?;
        for e in &mut index.entries {
            match self.bits.get(&e.path) {
                Some(true) => crate::cmd::sparse_checkout::set_skip_worktree(e, true),
                Some(false) => e.flags |= CE_VALID,
                None => {}
            }
        }
        if index.entries.iter().any(|e| e.flags_extended.is_some()) {
            index.version = index.version.max(3);
        }
        write_index(repo, &index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::working_tree::stat_entry;
    use arks_index::Index;
    use arks_object::{ObjectKind, RawObject};
    use arks_store::ObjectStore;
    use std::fs;
    use std::time::{Duration, UNIX_EPOCH};

    /// The index was written in the second of the record, and again before it is asked for its
    /// time: an edit from that second is found with the records from before the reading.
    #[test]
    fn an_edit_is_found_with_the_time_before_the_reading() {
        let tmp = tempfile::tempdir().unwrap();
        let git = tmp.path().join(".git");
        for dir in ["objects", "refs/heads"] {
            fs::create_dir_all(git.join(dir)).unwrap();
        }
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let mut repo = Repository::open(&git).unwrap();
        let file = tmp.path().join("x");
        let set_time = |path: &Path, seconds: u64| {
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
                .unwrap();
        };
        let format = repo.object_format();
        let blob = |text: &str| RawObject::new(ObjectKind::Blob, text.as_bytes().to_vec());
        let [old, new] = ["one\n", "new\n"].map(|s| repo.store_mut().put(format, &blob(s)));
        fs::write(&file, "ONE\n").unwrap();
        set_time(&file, 1000);
        let mut entry = stat_entry("x", old.unwrap(), &file.symlink_metadata().unwrap());
        entry.flags |= CE_VALID;
        let index = Index {
            version: 2,
            entries: vec![entry],
            extensions: Vec::new(),
        };
        write_index(&repo, &index).unwrap();
        let (oid, mode) = (new.unwrap(), 0o100644);
        let target = HashMap::from([("x".to_string(), TreeFile { oid, mode })]);

        set_time(&repo.index_path(), 1000);
        let records = FileRecords::load(&repo).unwrap();
        let prior = read_index(&repo).unwrap().entries;
        set_time(&repo.index_path(), 2000);
        let refused = |records| {
            Marks::before_reset(&repo, tmp.path(), &prior, &target, records, Refusal::First)
                .is_err()
        };
        assert!(refused(records));
        assert!(!refused(FileRecords::load(&repo).unwrap()), "the state");
    }
}
