//! `reset --merge` and `--keep`, and what aborting a stopped operation shares
//! with them.

use crate::cmd::merge_engine::{
    edited, ignored_in_the_way, in_the_place_of, mode_counts, untracked_in_the_way,
};
use crate::cmd::shared::{CtimeCheck, index_file_mtime};
use crate::cmd::working_tree::stat_entry;
use crate::error::{CliError, CliResult};
use crate::util::{read_index, write_index};
use arks_index::{Index, IndexEntry, sort_entries};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

/// How git ends when `reset` refuses to move to `rev`.
pub(crate) fn reset_failed(rev: &str) -> String {
    format!("Could not reset index file to revision '{rev}'.")
}

/// `reset --keep` / `--merge` refuse (changing nothing) when a path the reset
/// rewrites has local changes: stat-dirty index entries are "not uptodate",
/// staged changes would be overwritten (`--keep`). `--merge` gives up unmerged
/// paths and staged changes, but no edit made after them (git-reset(1)).
///
/// Refusing over changed stat data alone is a precondition of these commands,
/// as in git; it says nothing about content that would be lost.
pub(crate) fn keep_or_merge_check(
    repo: &Repository,
    work: &Path,
    target: &Oid,
    keep: bool,
    fatal: &str,
) -> CliResult<()> {
    let ctime = CtimeCheck::load(repo)?;
    let mode_counts = mode_counts(repo);
    let head = match repo.head_oid() {
        Ok(h) => crate::cmd::switch_tree::commit_files(repo, &h)?,
        Err(_) => HashMap::new(),
    };
    let tgt = crate::cmd::switch_tree::commit_files(repo, target)?;
    let index_time = index_file_mtime(repo);
    let index = read_index(repo)?;
    let idx: HashMap<&str, &IndexEntry> = index
        .entries
        .iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.as_str(), e))
        .collect();
    let known: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let mut paths: Vec<&str> = head.keys().chain(tgt.keys()).map(String::as_str).collect();
    if !keep {
        paths.extend(&known);
    }
    paths.sort_unstable();
    paths.dedup();
    let fail = |p: &str, why: &str| {
        CliError::Exit(
            128,
            format!("error: Entry '{p}' {why}. Cannot merge.\nfatal: {fatal}"),
        )
    };
    let untracked = untracked_in_the_way(repo, work, tgt.keys().map(String::as_str))?;
    for p in paths {
        let side = |f: &crate::cmd::switch_tree::TreeFile| (f.oid, f.mode);
        let (h, t) = (head.get(p).map(side), tgt.get(p).map(side));
        let i = idx.get(p).map(|e| (e.oid, e.mode));
        let rewrites = if keep { h != t } else { i != t };
        if !rewrites {
            continue;
        }
        let meta = fs::symlink_metadata(work.join(p));
        // A file of the user where a directory has to be.
        let above = file_above(work, p);
        if let Some(e) = idx.get(p) {
            let clean = match meta {
                _ if above.is_some() => false,
                // The directory of a submodule stays as it is.
                Ok(m) if !keep && e.mode == 0o160000 => m.is_dir(),
                Ok(m) if e.mode == 0o160000 && t.is_none_or(|t| t.1 == 0o160000) => {
                    m.is_dir() || m.is_file()
                }
                Ok(_) if !keep && never_statted(e) => !edited(repo, work, e)?,
                Ok(m) => {
                    strict_stat_matches(e, &m, ctime, mode_counts)
                        && (!racy(e, index_time) || !edited(repo, work, e)?)
                }
                Err(_) => true,
            };
            if !clean {
                return Err(fail(p, "not uptodate"));
            }
        } else if !known.contains(p) && !(keep && h.is_some()) {
            let in_the_way = match above {
                // `--keep` gives up no staged file either.
                Some(q) => {
                    untracked.contains(q) || keep && known.contains(q) && !head.contains_key(q)
                }
                None => meta.is_ok_and(|m| {
                    if m.is_dir() {
                        !keep && !holds_only(work, p, &known)
                    } else {
                        untracked.contains(p)
                    }
                }),
            };
            if in_the_way {
                let p = above.unwrap_or(p);
                return Err(CliError::Exit(
                    128,
                    format!(
                        "error: Untracked working tree file '{p}' would be overwritten by merge.\nfatal: {fatal}"
                    ),
                ));
            }
        }
        if keep && i != h {
            return Err(fail(p, "would be overwritten by merge"));
        }
    }
    Ok(())
}

/// An entry that a command, such as a merge, put into the index without
/// looking at the file: there are no stat data to compare.
fn never_statted(e: &IndexEntry) -> bool {
    e.ctime_sec == 0 || e.mtime_sec == 0 || (cfg!(unix) && e.ino == 0)
}

/// Was the file written in the same second as the index, or after it? Then an
/// edit can have left the time as it is, and only the content tells. git
/// compares whole seconds here.
/// Cite: <https://git-scm.com/docs/racy-git>
fn racy(e: &IndexEntry, index_time: Option<(u32, u32)>) -> bool {
    index_time.is_none_or(|(sec, _)| e.mtime_sec >= sec)
}

/// The file that stands where `path` needs a directory.
fn file_above<'a>(work: &Path, path: &'a str) -> Option<&'a str> {
    in_the_place_of(work, path).filter(|place| {
        place.len() < path.len()
            && fs::symlink_metadata(work.join(place)).is_ok_and(|m| m.is_file())
    })
}

/// Remove such a file, for a command that gives it up.
pub(crate) fn make_room(work: &Path, path: &str) -> CliResult<()> {
    if let Some(place) = file_above(work, path) {
        fs::remove_file(work.join(place))?;
    }
    Ok(())
}

/// Before `reset --keep` switches to `target`: a file that the user deleted is
/// written again, and an ignored file makes room. A path that cannot be written
/// keeps them all: the switch refuses.
pub(crate) fn prepare_keep(repo: &Repository, work: &Path, target: &Oid) -> CliResult<()> {
    let head = match repo.head_oid() {
        Ok(h) => crate::cmd::switch_tree::commit_files(repo, &h)?,
        Err(_) => HashMap::new(),
    };
    let tgt = crate::cmd::switch_tree::commit_files(repo, target)?;
    let changes = |p: &str| match (head.get(p), tgt.get(p)) {
        (Some(h), Some(t)) => (h.oid, h.mode) != (t.oid, t.mode),
        (h, t) => h.is_some() || t.is_some(),
    };
    let written: Vec<&str> = tgt
        .keys()
        .map(String::as_str)
        .filter(|p| changes(p))
        .collect();
    for p in &written {
        let place = in_the_place_of(work, p).filter(|place| place.len() < p.len());
        if place.is_some() && file_above(work, p).is_none() {
            return Ok(());
        }
    }
    for p in ignored_in_the_way(repo, work, written.into_iter())? {
        fs::remove_file(work.join(p))?;
    }
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    for e in read_index(repo)?.entries {
        let is_file = e.mode != 0o160000 && !e.is_skip_worktree();
        let missing = || {
            fs::symlink_metadata(work.join(&e.path))
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        };
        if is_file && changes(&e.path) && missing() {
            let f = crate::cmd::switch_tree::TreeFile {
                oid: e.oid,
                mode: e.mode,
            };
            write_file(repo, work, &eol_cfg, &e.path, &f)?;
        }
    }
    Ok(())
}

/// Is every file below the directory `dir` one of `known`? Then nothing in it
/// is the user's alone.
fn holds_only(work: &Path, dir: &str, known: &HashSet<&str>) -> bool {
    fs::read_dir(work.join(dir)).is_ok_and(|mut entries| {
        entries.all(|entry| {
            entry.is_ok_and(|entry| {
                let rel = format!("{dir}/{}", entry.file_name().to_string_lossy());
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    holds_only(work, &rel, known)
                } else {
                    known.contains(rel.as_str())
                }
            })
        })
    })
}

/// git's default stat comparison (core.checkStat=default): size, mtime,
/// ctime as `core.trustctime` says, inode, device, owner and file mode.
fn strict_stat_matches(
    e: &IndexEntry,
    meta: &fs::Metadata,
    ctime: CtimeCheck,
    mode_counts: bool,
) -> bool {
    let fresh = stat_entry(&e.path, e.oid, meta);
    ctime.matches(
        (e.ctime_sec, e.ctime_nsec),
        (fresh.ctime_sec, fresh.ctime_nsec),
    ) && (
        fresh.size,
        fresh.mtime_sec,
        fresh.mtime_nsec,
        fresh.ino,
        fresh.dev,
        fresh.uid,
        fresh.gid,
    ) == (
        e.size,
        e.mtime_sec,
        e.mtime_nsec,
        e.ino,
        e.dev,
        e.uid,
        e.gid,
    ) && (fresh.mode == e.mode
        || e.mode == 0o120000
        || !mode_counts
            && matches!(
                (fresh.mode, e.mode),
                (0o100644 | 0o100755, 0o100644 | 0o100755)
            ))
}

/// A stage-0 submodule entry without stat data.
fn gitlink_entry(path: &str, oid: Oid) -> IndexEntry {
    IndexEntry {
        ctime_sec: 0,
        ctime_nsec: 0,
        mtime_sec: 0,
        mtime_nsec: 0,
        dev: 0,
        ino: 0,
        mode: 0o160000,
        uid: 0,
        gid: 0,
        size: 0,
        oid,
        flags: path.len().min(0x0fff) as u16,
        flags_extended: None,
        path: path.to_owned(),
    }
}

/// Write the file of `f` at `p` as a checkout does, and give its index entry.
fn write_file(
    repo: &Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    p: &str,
    f: &crate::cmd::switch_tree::TreeFile,
) -> CliResult<IndexEntry> {
    make_room(work, p)?;
    crate::cmd::switch_tree::ensure_safe_parent_dir(work, p)?;
    let abs = work.join(p);
    if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = fs::remove_file(&abs);
    }
    let payload = repo.get_object(&f.oid)?.payload;
    if f.mode == 0o120000 {
        let _ = fs::remove_file(&abs);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let target = std::ffi::OsStr::from_bytes(&payload);
            std::os::unix::fs::symlink(target, &abs)?;
        }
        #[cfg(not(unix))]
        fs::write(&abs, &payload)?;
    } else {
        let payload = arks_remote::smudge_worktree_blob(repo, work, p, &payload)?;
        let out = eol_cfg.normalize_checkout(work, repo.common_dir(), p, &payload);
        fs::write(&abs, out.as_ref())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perm = if f.mode == 0o100755 { 0o755 } else { 0o644 };
            fs::set_permissions(&abs, fs::Permissions::from_mode(perm))?;
        }
    }
    let meta = fs::symlink_metadata(&abs)?;
    let mut e = stat_entry(p, f.oid, &meta);
    e.mode = f.mode;
    if f.mode == 0o120000 {
        e.size = payload.len().min(u32::MAX as usize) as u32;
    }
    Ok(e)
}

/// The tree half of `reset --merge`: the index becomes `target`; working-tree
/// files are rewritten only where the index and `target` differ.
///
/// Also what aborting or skipping a stopped merge / cherry-pick / revert uses,
/// so uncommitted edits in paths the operation never touched survive (#1002;
/// git-merge(1) `--abort`, git-reset(1) `--merge`). An edit to a path that has
/// to change is not given up: then nothing changes, and the command ends with
/// `fatal`.
pub(crate) fn merge_reset_tree(
    repo: &Repository,
    work: &Path,
    target: &Oid,
    fatal: &str,
) -> CliResult<()> {
    // Before the first file is touched: another command writes the index.
    let lock = arks_index::index_lock_path(&repo.index_path());
    if lock.exists() {
        return Err(CliError::fatal(format!(
            "Unable to create '{}': File exists.",
            lock.display()
        )));
    }
    keep_or_merge_check(repo, work, target, false, fatal)?;
    let tgt = crate::cmd::switch_tree::commit_files(repo, target)?;
    let index = read_index(repo)?;
    // Unmerged paths are known to the index too: one the target does not
    // have (deleted by us, their version left in the tree) is removed.
    let unmerged: Vec<String> = index
        .entries
        .iter()
        .filter(|e| e.stage() != 0)
        .map(|e| e.path.clone())
        .collect();
    let idx: HashMap<String, IndexEntry> = index
        .entries
        .into_iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.clone(), e))
        .collect();
    // Validate untracked symlink ancestors before removing or writing anything.
    for p in tgt.keys() {
        let mut cur = work.to_path_buf();
        let mut parts = p.split('/').peekable();
        let mut prefix = String::new();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            cur.push(part);
            if idx.contains_key(&prefix) && !tgt.contains_key(&prefix) {
                continue;
            }
            if fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(CliError::Msg(format!(
                    "refusing to traverse symlink directory '{part}' for '{p}'"
                )));
            }
        }
    }
    let mut entries = Vec::new();
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    for p in idx.keys().chain(unmerged.iter()) {
        if !tgt.contains_key(p) {
            let abs = work.join(p);
            if fs::symlink_metadata(&abs)
                .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
            {
                fs::remove_file(&abs)?;
                crate::cmd::merge_helpers::remove_empty_parents(work, &abs);
            }
        }
    }
    // Attribute files first: the files after them are converted by them.
    let mut targets: Vec<_> = tgt.iter().collect();
    targets.sort_by_key(|(p, _)| (!p.ends_with(".gitattributes"), *p));
    for (p, f) in targets {
        match idx.get(p) {
            Some(e) if e.oid == f.oid && e.mode == f.mode => entries.push(e.clone()),
            // A submodule: only its index entry goes back, as in a checkout.
            prior if f.mode == 0o160000 => {
                make_room(work, p)?;
                crate::cmd::switch_tree::ensure_safe_parent_dir(work, p)?;
                let abs = work.join(p);
                if prior.is_some_and(|e| e.mode != 0o160000) {
                    let _ = fs::remove_file(&abs);
                }
                if fs::symlink_metadata(&abs).is_err() {
                    fs::create_dir(&abs)?;
                }
                entries.push(gitlink_entry(p, f.oid));
            }
            _ => {
                entries.push(write_file(repo, work, &eol_cfg, p, f)?);
            }
        }
    }
    sort_entries(&mut entries);
    write_index(
        repo,
        &Index {
            version: 2,
            entries,
            extensions: Vec::new(),
        },
    )
}
