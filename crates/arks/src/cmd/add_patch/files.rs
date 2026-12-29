//! The files that the interactive selection reads and writes, in the index and the work tree.

use super::Side;
use crate::cmd::converted;
use crate::cmd::file_record::FileRecords;
use crate::cmd::shared::{TrustedModes, effective_file_mode};
use crate::error::CliResult;
use crate::util::{read_index, write_index};
use arks_index::{IndexEntry, sort_entries};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::fs;
use std::path::Path;

/// The file `path` with the content that the index would have. `entry` is what it has now.
pub(super) fn read_worktree(
    repo: &Repository,
    work: &Path,
    path: &str,
    entry: Option<&IndexEntry>,
    existing_mode: Option<u32>,
    trusted: TrustedModes,
) -> Side {
    let abs = work.join(path);
    let meta = fs::symlink_metadata(&abs).ok()?;
    if meta.is_dir() {
        return None;
    }
    let is_link = meta.file_type().is_symlink();
    let mode = if is_link {
        0o120000
    } else {
        effective_file_mode(&meta, existing_mode, trusted, None)
    };
    let bytes = if is_link {
        crate::cmd::shared::read_link_git_bytes(&abs).ok()?
    } else {
        let oid = entry.map(|entry| &entry.oid);
        converted::stored(repo, work, path, oid, &fs::read(&abs).ok()?)
    };
    Some((mode, bytes))
}

/// [`read_worktree`] for a comparison. A file that the index knows as unchanged is not read, as long
/// as its object can be.
pub(super) fn side(
    repo: &Repository,
    work: &Path,
    records: FileRecords,
    path: &str,
    entry: Option<&IndexEntry>,
    existing_mode: Option<u32>,
    trusted: TrustedModes,
) -> Side {
    let is_unchanged = |e: &&IndexEntry| {
        let meta = fs::symlink_metadata(work.join(path));
        meta.is_ok_and(|m| {
            m.is_file()
                && effective_file_mode(&m, existing_mode, trusted, None) == e.mode
                && records.hold(e, &m)
        })
    };
    let known = entry.filter(is_unchanged);
    match known.and_then(|e| Some((e.mode, repo.get_object(&e.oid).ok()?.payload))) {
        Some(side) => Some(side),
        None => read_worktree(repo, work, path, entry, existing_mode, trusted),
    }
}

fn put_blob(repo: &mut Repository, bytes: &[u8]) -> CliResult<Oid> {
    let format = repo.object_format();
    Ok(repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Blob, bytes.to_vec()))?)
}

/// Set (or remove) `path` in the index. The caller holds the lock.
pub(super) fn set_index(
    repo: &mut Repository,
    work: &Path,
    path: &str,
    side: &Side,
) -> CliResult<()> {
    let trusted = TrustedModes::of(repo);
    let mut index = read_index(repo)?;
    let old = index
        .entries
        .iter()
        .find(|e| e.path == path && e.stage() == 0)
        .cloned();
    index
        .entries
        .retain(|e| !(e.path == path && e.stage() == 0));
    if let Some((mode, bytes)) = side {
        let oid = put_blob(repo, bytes)?;
        let meta = fs::symlink_metadata(work.join(path)).ok();
        let mut e = old.unwrap_or(IndexEntry {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode: *mode,
            uid: 0,
            gid: 0,
            size: 0,
            oid,
            flags: (path.len().min(0x0fff)) as u16,
            flags_extended: None,
            path: path.to_string(),
        });
        if let Some(meta) = &meta {
            e = e.recorded(meta);
        }
        e.oid = oid;
        e.mode = *mode;
        let same_as_worktree = read_worktree(repo, work, path, Some(&e), Some(*mode), trusted)
            .is_some_and(|(_, w)| &w == bytes);
        if !same_as_worktree {
            e.mtime_sec = 0;
            e.mtime_nsec = 0;
        }
        if let Some(f) = e.flags_extended.as_mut() {
            *f &= !0x2000;
        }
        index.entries.push(e);
    }
    sort_entries(&mut index.entries);
    // Racy-git (Documentation/technical/racy-git.txt): an entry whose mtime
    // is not older than the index file it was read from may hide a change
    // made in the same second; when its file no longer matches, smudge the
    // size so that readers compare content again.
    let read_at = fs::metadata(repo.index_path())
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    for e in &mut index.entries {
        if u64::from(e.mtime_sec) < read_at || e.mode == 0o160000 || e.path == path {
            continue;
        }
        let matches = read_worktree(repo, work, &e.path, Some(e), Some(e.mode), trusted)
            .is_some_and(|(_, w)| {
                RawObject::new(ObjectKind::Blob, w)
                    .oid(repo.object_format())
                    .ok()
                    == Some(e.oid)
            });
        if !matches {
            e.size = 0;
        }
    }
    write_index(repo, &index)?;
    Ok(())
}

pub(super) fn set_worktree(
    repo: &Repository,
    work: &Path,
    path: &str,
    side: &Side,
) -> CliResult<()> {
    let abs = work.join(path);
    match side {
        None => {
            let _ = fs::remove_file(&abs);
        }
        Some((mode, bytes)) => {
            if let Some(parent) = abs.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&abs, converted::for_file(repo, work, path, *mode, bytes))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let bits = if *mode == 0o100755 { 0o755 } else { 0o644 };
                let _ = fs::set_permissions(&abs, fs::Permissions::from_mode(bits));
            }
            #[cfg(not(unix))]
            let _ = mode;
        }
    }
    Ok(())
}
