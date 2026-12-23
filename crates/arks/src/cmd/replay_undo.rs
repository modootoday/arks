//! The way back for `pull --rebase` when its replay stops.
//!
//! The branch moves last, so a replay that stops leaves only `HEAD`, the index
//! and the work tree to put back. A file is put back only when it holds what
//! the replay wrote: an edit or an untracked file stays as it is.
//!
//! Cite: <https://git-scm.com/docs/git-rebase> (`--abort`).

use crate::cmd::attr::EolConfig;
use crate::cmd::switch_tree::{TreeFile, commit_files, ensure_safe_parent_dir};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::SystemTime;

/// `HEAD`, the index and the work tree before a replay.
pub(crate) struct Before {
    branch: String,
    head: Oid,
    /// The index file and its time. The time comes back too: entries as young
    /// as the index are recognised by it.
    index: Option<(Vec<u8>, Option<SystemTime>)>,
    /// Paths whose content the replay may change: what `head` has there, and
    /// what the replay may write there.
    paths: BTreeMap<String, (Option<TreeFile>, Vec<TreeFile>)>,
    /// Paths that `head` does not track and that existed before.
    present: BTreeSet<String>,
}

fn index_with_time(path: &Path) -> Option<(Vec<u8>, Option<SystemTime>)> {
    let time = fs::metadata(path).and_then(|m| m.modified()).ok();
    Some((fs::read(path).ok()?, time))
}

impl Before {
    /// `tips`: every commit whose files the replay may write.
    pub(crate) fn new(
        repo: &Repository,
        branch: String,
        head: Oid,
        tips: &[Oid],
    ) -> CliResult<Self> {
        let work = work_tree(repo)?;
        let old = commit_files(repo, &head)?;
        let mut paths: BTreeMap<String, (Option<TreeFile>, Vec<TreeFile>)> = BTreeMap::new();
        for tip in tips {
            let files = commit_files(repo, tip)?;
            for (path, file) in &files {
                let was = old.get(path).copied();
                if was != Some(*file) {
                    let entry = paths.entry(path.clone()).or_insert((was, Vec::new()));
                    if !entry.1.contains(file) {
                        entry.1.push(*file);
                    }
                }
            }
            for (path, file) in &old {
                if !files.contains_key(path) {
                    paths
                        .entry(path.clone())
                        .or_insert((Some(*file), Vec::new()));
                }
            }
        }
        let present = paths
            .iter()
            .filter(|(path, (was, written))| {
                // A directory counts only where a submodule goes: in the way of
                // a file it holds tracked files, which come back.
                was.is_none()
                    && fs::symlink_metadata(work.join(path))
                        .is_ok_and(|m| !m.is_dir() || written.iter().any(is_submodule))
            })
            .map(|(path, _)| path.clone())
            .collect();
        Ok(Self {
            branch,
            head,
            index: index_with_time(&repo.index_path()),
            paths,
            present,
        })
    }

    /// Does the branch still stand where it stood before the replay?
    pub(crate) fn branch_stands(&self, repo: &Repository) -> bool {
        repo.refs().resolve(&self.branch).ok() == Some(self.head)
    }

    /// Put `HEAD` back on the branch, then the files and the index. Goes on
    /// after a failure and returns what is not as it was.
    pub(crate) fn put_back(&self) -> Vec<String> {
        let mut left = Vec::new();
        let mut repo = match open_repo() {
            Ok(repo) => repo,
            Err(e) => return vec![e.to_string()],
        };
        if let Err(e) = self.put_back_head(&mut repo) {
            left.push(format!("HEAD ({e})"));
        }
        match work_tree(&repo) {
            Ok(work) => self.put_back_files(&repo, &work, &mut left),
            Err(e) => left.push(e.to_string()),
        }
        if let Err(e) = self.put_back_index(&repo) {
            left.push(format!("the index ({e})"));
        }
        left
    }

    /// The files and the index go back to `head`. When another process moved
    /// the branch, `HEAD` stays detached there: on the branch the next commit
    /// would undo what the other process committed.
    fn put_back_head(&self, repo: &mut Repository) -> CliResult<()> {
        if !self.branch_stands(repo) {
            let at = repo.head_oid().ok();
            repo.refs_mut().update("HEAD", &self.head, None)?;
            let old = self.head.to_hex();
            let _ = crate::reflog::append_reflog(
                repo,
                "HEAD",
                at.as_ref(),
                &self.head,
                &format!("pull --rebase (abort): checkout {old}"),
            );
            eprintln!(
                "warning: {} was moved by another process; HEAD is detached at {old}, where the branch was",
                self.branch
            );
            return Ok(());
        }
        let RefTarget::Direct(at) = repo.head_target()? else {
            return Ok(());
        };
        repo.refs_mut().set_symbolic("HEAD", &self.branch)?;
        let _ = crate::reflog::append_reflog(
            repo,
            "HEAD",
            Some(&at),
            &self.head,
            &format!("pull --rebase (abort): returning to {}", self.branch),
        );
        Ok(())
    }

    fn put_back_index(&self, repo: &Repository) -> CliResult<()> {
        let path = repo.index_path();
        match &self.index {
            Some((bytes, time)) if fs::read(&path).ok().as_ref() != Some(bytes) => {
                arks_index::write_index_locked(&path, bytes)?;
                if let Some(time) = time {
                    fs::File::options()
                        .write(true)
                        .open(&path)?
                        .set_modified(*time)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn put_back_files(&self, repo: &Repository, work: &Path, left: &mut Vec<String>) {
        // Attribute files first: the files after them are converted by them.
        let mut paths: Vec<_> = self.paths.iter().collect();
        paths.sort_by_key(|(path, _)| (!path.ends_with(".gitattributes"), *path));
        // A file has the form that the attributes gave it when it was written:
        // ask before they are put back, and again after.
        let holds = |path: &str, found: &OnDisk, files: &[TreeFile]| {
            files.iter().any(|f| found.holds(repo, work, path, f))
        };
        let ours: BTreeSet<&String> = paths
            .iter()
            .filter(|(path, (_, written))| holds(path, &OnDisk::read(&work.join(path)), written))
            .map(|(path, _)| *path)
            .collect();
        // What the replay added goes first, it may lie where a directory was.
        for (path, (was, written)) in &paths {
            if was.is_some() || self.present.contains(*path) {
                continue;
            }
            let abs = work.join(path);
            match OnDisk::read(&abs) {
                OnDisk::Missing => {}
                OnDisk::Directory if written.iter().any(is_submodule) => {
                    let _ = fs::remove_dir(&abs);
                }
                found if ours.contains(path) || holds(path, &found, written) => {
                    if fs::remove_file(&abs).is_ok() {
                        crate::cmd::merge_helpers::remove_empty_parents(work, &abs);
                    } else {
                        left.push((*path).clone());
                    }
                }
                _ => left.push((*path).clone()),
            }
        }
        for (path, (was, written)) in &paths {
            let Some(was) = was else { continue };
            let abs = work.join(path);
            let found = OnDisk::read(&abs);
            if found.holds(repo, work, path, was) {
                let other_mode = |f: &TreeFile| f.oid == was.oid && f.mode != was.mode;
                if !written.iter().any(other_mode) {
                    continue;
                }
            }
            let ours = match &found {
                OnDisk::Missing => true,
                // Only an empty one goes away below.
                OnDisk::Directory => !is_submodule(was),
                _ => ours.contains(path) || holds(path, &found, written),
            };
            if !ours || write_file(repo, work, path, was).is_err() {
                left.push((*path).clone());
            }
        }
    }
}

fn is_submodule(file: &TreeFile) -> bool {
    file.mode == 0o160000
}

enum OnDisk {
    Missing,
    Directory,
    File(Vec<u8>),
    Link(Vec<u8>),
    Unreadable,
}

impl OnDisk {
    fn read(abs: &Path) -> Self {
        let Ok(meta) = fs::symlink_metadata(abs) else {
            return Self::Missing;
        };
        if meta.is_dir() {
            return Self::Directory;
        }
        if meta.file_type().is_symlink() {
            return crate::cmd::shared::read_link_git_bytes(abs)
                .map_or(Self::Unreadable, Self::Link);
        }
        fs::read(abs).map_or(Self::Unreadable, Self::File)
    }

    /// Is this the content of `file`, as it is stored or as checked out?
    fn holds(&self, repo: &Repository, work: &Path, path: &str, file: &TreeFile) -> bool {
        if is_submodule(file) {
            return matches!(self, Self::Directory);
        }
        let Ok(blob) = repo.store().get_shared(&file.oid) else {
            return false;
        };
        match self {
            // A link is a plain file where links are off.
            Self::Link(target) => file.mode == 0o120000 && *target == blob.payload,
            Self::File(bytes) => {
                *bytes == blob.payload
                    || (file.mode != 0o120000
                        && checked_out(repo, work, path, &blob.payload)
                            .is_ok_and(|form| form == *bytes))
            }
            _ => false,
        }
    }
}

/// `blob` as a checkout writes it.
fn checked_out(repo: &Repository, work: &Path, path: &str, blob: &[u8]) -> CliResult<Vec<u8>> {
    let bytes = arks_remote::smudge_worktree_blob(repo, work, path, blob)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let eol = EolConfig::load(repo.common_dir());
    Ok(eol
        .normalize_checkout(work, repo.common_dir(), path, &bytes)
        .into_owned())
}

fn write_file(repo: &Repository, work: &Path, path: &str, file: &TreeFile) -> CliResult<()> {
    let abs = work.join(path);
    if is_submodule(file) {
        ensure_safe_parent_dir(work, path)?;
        return Ok(fs::create_dir(&abs)?);
    }
    let blob = repo.get_object(&file.oid)?.payload;
    let bytes = if file.mode == 0o120000 {
        blob
    } else {
        checked_out(repo, work, path, &blob)?
    };
    ensure_safe_parent_dir(work, path)?;
    match fs::symlink_metadata(&abs) {
        Ok(meta) if meta.is_dir() => fs::remove_dir(&abs)?,
        Ok(_) => fs::remove_file(&abs)?,
        Err(_) => {}
    }
    #[cfg(unix)]
    if file.mode == 0o120000 {
        use std::os::unix::ffi::OsStrExt;
        return Ok(std::os::unix::fs::symlink(
            std::ffi::OsStr::from_bytes(&bytes),
            &abs,
        )?);
    }
    fs::write(&abs, &bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perm = if file.mode == 0o100755 { 0o755 } else { 0o644 };
        fs::set_permissions(&abs, fs::Permissions::from_mode(perm))?;
    }
    Ok(())
}
